// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use super::session::{DeviceId, OpenedDevice, Session};
use crate::core::logging::{LogLevel, cf_session};
use lawn_toolkit::base::{event_loop::EventLoop, signal::Signal};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
    path::Path,
    rc::Rc,
};

struct Device {
    native: libseat::Device,
    // libseat never closes this fd. Keep the provider token until we call
    // close_device; then Rust's OwnedFd drops the descriptor exactly once.
    fd: Option<OwnedFd>,
    raw_fd: std::os::fd::RawFd,
}
pub struct LibseatSession {
    event_loop: Rc<EventLoop>,
    seat: RefCell<libseat::Seat>,
    events: Rc<RefCell<VecDeque<libseat::SeatEvent>>>,
    watch: Cell<u64>,
    name: String,
    active: Cell<bool>,
    active_changed: Signal<bool>,
    devices: RefCell<BTreeMap<DeviceId, Device>>,
    next_id: Cell<u64>,
}
fn log(level: LogLevel, text: impl AsRef<str>) {
    cf_session().log(level, |stream| {
        stream.append(text.as_ref());
    });
}
fn apply_event(
    active: &Cell<bool>,
    signal: &Signal<bool>,
    event: libseat::SeatEvent,
    ack: impl FnOnce(),
) {
    match event {
        libseat::SeatEvent::Enable => {
            if !active.replace(true) {
                log(LogLevel::Info, "Seat enabled");
                signal.emit(true);
            }
        }
        libseat::SeatEvent::Disable => {
            if active.replace(false) {
                log(LogLevel::Info, "Seat disabled");
                signal.emit(false);
            }
            // Source signal is synchronous and MUST precede the provider
            // acknowledgement. In Smithay's notifier these are reversed.
            ack();
        }
    }
}
impl LibseatSession {
    pub fn create(ev: &Rc<EventLoop>) -> Option<Rc<Self>> {
        libseat::set_log_level(libseat::LogLevel::Info);
        let events = Rc::new(RefCell::new(VecDeque::new()));
        let pending = events.clone();
        // Use Smithay's underlying safe crate instead of its notifier:
        // it acknowledges Disable before reporting PauseSession. Queue
        // libseat callbacks here so observers can close devices without
        // reentering a borrowed Seat, then notify before acknowledging.
        let Ok(mut seat) =
            libseat::Seat::open(move |_, event| pending.borrow_mut().push_back(event))
        else {
            log(
                LogLevel::Critical,
                "Failed to open a seat; is seatd running or is this a logind session?",
            );
            return None;
        };
        let active = Cell::new(false);
        let active_changed = Signal::default();
        let drain = |seat: &mut libseat::Seat| {
            loop {
                let event = events.borrow_mut().pop_front();
                let Some(event) = event else {
                    break;
                };
                apply_event(&active, &active_changed, event, || {
                    let _ = seat.disable();
                });
            }
        };
        drain(&mut seat);
        while !active.get() {
            if native::stop_pending() {
                log(LogLevel::Info, "Stopped while waiting for the seat");
                return None;
            }
            if seat.dispatch(100).is_err() {
                log(
                    LogLevel::Critical,
                    "Failed to dispatch libseat while waiting for the seat",
                );
                return None;
            }
            drain(&mut seat);
        }
        let name = seat.name().to_owned();
        let result = Rc::new(Self {
            event_loop: ev.clone(),
            seat: RefCell::new(seat),
            events,
            watch: 0.into(),
            name,
            active,
            active_changed,
            devices: RefCell::default(),
            next_id: 1.into(),
        });
        let weak = Rc::downgrade(&result);
        let watch = {
            let mut seat = result.seat.borrow_mut();
            let fd = seat.get_fd().ok()?;
            ev.watch(fd, libc::EPOLLIN as u32, move |_, _| {
                if let Some(session) = weak.upgrade() {
                    session.dispatch();
                }
            })
            .ok()?
        };
        result.watch.set(watch);
        log(LogLevel::Info, format!("Seat: {}", result.name));
        Some(result)
    }
    fn drain_events(&self) {
        loop {
            let event = self.events.borrow_mut().pop_front();
            let Some(event) = event else {
                break;
            };
            apply_event(&self.active, &self.active_changed, event, || {
                let _ = self.seat.borrow_mut().disable();
            });
        }
    }
    fn dispatch(&self) {
        let result = self.seat.borrow_mut().dispatch(0);
        self.drain_events();
        if let Err(error) = result {
            let code: i32 = error.into();
            if code != libc::EINTR && code != libc::EAGAIN {
                log(
                    LogLevel::Critical,
                    format!(
                        "Lost the seat connection: {}",
                        std::io::Error::from_raw_os_error(code)
                    ),
                );
                self.event_loop.unwatch(self.watch.replace(0));
            }
        }
    }
}
impl LibseatSession {
    fn acquire(&self, path: &Path) -> Result<(DeviceId, libseat::Device, OwnedFd), i32> {
        let text = path.to_str().ok_or(libc::EINVAL)?;
        if text.contains('\0') {
            return Err(libc::EINVAL);
        }
        let next = self.next_id.get().checked_add(1).ok_or(libc::EMFILE)?;
        let native = match self.seat.borrow_mut().open_device(&path) {
            Ok(native) => native,
            Err(error) => {
                log(
                    LogLevel::Warning,
                    format!("Failed to open device {} through the seat", path.display()),
                );
                return Err(error.into());
            }
        };
        let fd = native::own_fd(&native);
        let id = DeviceId(self.next_id.replace(next));
        Ok((id, native, fd))
    }
    fn retire(&self, device: Device) {
        if self.seat.borrow_mut().close_device(device.native).is_err() {
            log(LogLevel::Warning, "Failed to close device through libseat");
        }
        drop(device.fd);
    }
}

impl Session for LibseatSession {
    fn seat_name(&self) -> String {
        self.name.clone()
    }
    fn is_active(&self) -> bool {
        self.active.get()
    }
    fn open_device(&self, path: &Path) -> Option<OpenedDevice> {
        let (id, native, fd) = self.acquire(path).ok()?;
        let raw = fd.as_raw_fd();
        self.devices.borrow_mut().insert(
            id,
            Device {
                native,
                fd: Some(fd),
                raw_fd: raw,
            },
        );
        Some(OpenedDevice { id, fd: raw })
    }
    fn close_device(&self, id: DeviceId) {
        // A loan is closed by its restricted-close callback, which returns
        // the owning fd. Never close the loan out from under libinput.
        if self
            .devices
            .borrow()
            .get(&id)
            .is_some_and(|d| d.fd.is_some())
        {
            if let Some(device) = self.devices.borrow_mut().remove(&id) {
                self.retire(device);
            }
        }
    }
    fn open_device_owned(&self, path: &Path) -> Result<(DeviceId, OwnedFd), i32> {
        let (id, native, fd) = self.acquire(path)?;
        let raw_fd = fd.as_raw_fd();
        self.devices.borrow_mut().insert(
            id,
            Device {
                native,
                fd: None,
                raw_fd,
            },
        );
        Ok((id, fd))
    }
    fn close_device_owned(&self, id: DeviceId, fd: OwnedFd) {
        let matches = self
            .devices
            .borrow()
            .get(&id)
            .is_some_and(|d| d.fd.is_none() && d.raw_fd == fd.as_raw_fd());
        if matches {
            let device = self.devices.borrow_mut().remove(&id);
            if let Some(mut device) = device {
                device.fd = Some(fd);
                self.retire(device);
            }
        }
    }
    fn with_device_fd(&self, id: DeviceId, action: &mut dyn FnMut(BorrowedFd<'_>)) -> bool {
        let devices = self.devices.borrow();
        let Some(device) = devices.get(&id) else {
            return false;
        };
        let Some(fd) = &device.fd else {
            return false;
        };
        action(fd.as_fd());
        true
    }
    fn switch_session(&self, vt: i32) {
        if let Err(error) = self.seat.borrow_mut().switch_session(vt) {
            log(
                LogLevel::Warning,
                format!("Failed to switch to session {vt}: {error}"),
            );
        }
    }
    fn active_changed(&self) -> &Signal<bool> {
        &self.active_changed
    }
}
impl Drop for LibseatSession {
    fn drop(&mut self) {
        if self.watch.get() != 0 {
            self.event_loop.unwatch(self.watch.get());
        }
        let devices = std::mem::take(self.devices.get_mut());
        for (_, device) in devices {
            self.retire(device);
        }
        // A loaned descriptor always belongs to a libinput context holding
        // Rc<Session>; that context returns it before this destructor runs.
        // The safe libseat crate closes its seat last.
    }
}
#[allow(unsafe_code)]
mod native {
    use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
    pub(super) fn own_fd(device: &libseat::Device) -> OwnedFd {
        // SAFETY: libseat returned this unique descriptor; Device does not
        // close it (the contract also used by Smithay). Session closes the
        // libseat token before dropping this owner.
        unsafe { OwnedFd::from_raw_fd(device.as_fd().as_raw_fd()) }
    }
    pub(super) fn stop_pending() -> bool {
        let mut pending = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
        // SAFETY: sigpending initializes pending on success; sigismember
        // only reads that initialized set and constant signal numbers.
        unsafe {
            if libc::sigpending(pending.as_mut_ptr()) != 0 {
                return false;
            }
            let pending = pending.assume_init();
            [libc::SIGTERM, libc::SIGINT, libc::SIGHUP]
                .into_iter()
                .any(|signal| libc::sigismember(&pending, signal) == 1)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_pause_notifies_before_ack_and_duplicate_events_are_idempotent() {
        let active = Cell::new(false);
        let signal = Signal::default();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let copy = seen.clone();
        let _subscription = signal.connect(move |active| {
            copy.borrow_mut()
                .push(if active { "enabled" } else { "disabled" })
        });
        let ack = || seen.borrow_mut().push("ack");
        apply_event(&active, &signal, libseat::SeatEvent::Enable, || {
            panic!("enable does not ack")
        });
        apply_event(&active, &signal, libseat::SeatEvent::Enable, || {
            panic!("enable does not ack")
        });
        assert!(active.get());
        apply_event(&active, &signal, libseat::SeatEvent::Disable, || {
            assert!(!active.get());
            assert_eq!(*seen.borrow(), vec!["enabled", "disabled"]);
            ack();
        });
        apply_event(&active, &signal, libseat::SeatEvent::Disable, ack);
        assert_eq!(*seen.borrow(), vec!["enabled", "disabled", "ack", "ack"]);
    }
}
