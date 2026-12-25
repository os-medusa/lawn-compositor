// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Native context/restricted-device portion of source libinput_backend.cpp.
//! Event policy and device-specific settings are separate source integration.
use super::touchpad_contacts::TouchpadContacts;
use crate::{
    backend::session::session::{DeviceId, Session},
    core::logging::{LogLevel, cf_input},
    input::types::Timestamp,
    render::output_scheduler::monotonic_now,
};
use lawn_toolkit::base::event_loop::EventLoop;
use libinput::{AsRaw, Event, Libinput, LibinputInterface};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    os::fd::{AsFd, AsRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
    rc::Rc,
};

struct Lease {
    id: DeviceId,
    anchor: Rc<OwnedFd>,
}
struct RestrictedState {
    session: Rc<dyn Session>,
    ids: RefCell<BTreeMap<RawFd, Lease>>,
    paths: RefCell<BTreeMap<PathBuf, RawFd>>,
    contacts: RefCell<BTreeMap<DeviceId, TouchpadContacts>>,
}
#[derive(Clone)]
pub struct RestrictedDevices(Rc<RestrictedState>);
impl RestrictedDevices {
    pub fn new(session: Rc<dyn Session>) -> Self {
        Self(Rc::new(RestrictedState {
            session,
            ids: RefCell::default(),
            paths: RefCell::default(),
            contacts: RefCell::default(),
        }))
    }
    pub fn fd_for_path(&self, path: &Path) -> Option<RawFd> {
        self.0.paths.borrow().get(path).copied()
    }
    pub fn track_touchpad(&self, path: &Path) -> Option<DeviceId> {
        let fd = self.fd_for_path(path)?;
        // The registry keeps a safe duplicate of the very same open file
        // description. A tracker shares that owner, never borrows a possibly
        // stale raw fd. CloseRestricted drops both before returning the loan.
        let (id, anchor) = self
            .0
            .ids
            .borrow()
            .get(&fd)
            .map(|lease| (lease.id, lease.anchor.clone()))?;
        let contacts = TouchpadContacts::create_shared(anchor, fd)?;
        self.0.contacts.borrow_mut().insert(id, contacts);
        Some(id)
    }
    // Use the opaque lease id, not a reused integer fd. A late removal of
    // an old libinput device cannot remove a new device's contact tracker.
    pub fn untrack_touchpad(&self, id: DeviceId) {
        self.0.contacts.borrow_mut().remove(&id);
    }
    pub fn with_touchpad<R>(
        &self,
        id: DeviceId,
        action: impl FnOnce(&TouchpadContacts) -> R,
    ) -> Option<R> {
        self.0.contacts.borrow().get(&id).map(action)
    }
    pub fn update_contacts(&self, now: Timestamp) {
        for contacts in self.0.contacts.borrow_mut().values_mut() {
            contacts.update(now);
        }
    }
}
impl LibinputInterface for RestrictedDevices {
    fn open_restricted(&mut self, path: &Path, flags: i32) -> Result<OwnedFd, i32> {
        let (id, fd) = self.0.session.open_device_owned(path)?;
        // Match source: the seat opens the descriptor; libinput then
        // supplies access and nonblocking flags on the same descriptor.
        if let Ok(current) = fcntl_getfl(&fd) {
            let flags = OFlags::from_bits_retain(flags as _);
            let _ = fcntl_setfl(
                &fd,
                (current & !OFlags::ACCMODE)
                    | (flags & OFlags::ACCMODE)
                    | (flags & OFlags::NONBLOCK),
            );
        }
        let raw = fd.as_raw_fd();
        let anchor = match fd.try_clone() {
            Ok(anchor) => Rc::new(anchor),
            Err(error) => {
                self.0.session.close_device_owned(id, fd);
                return Err(error.raw_os_error().unwrap_or(libc::EMFILE));
            }
        };
        self.0.ids.borrow_mut().insert(raw, Lease { id, anchor });
        self.0.paths.borrow_mut().insert(path.to_owned(), raw);
        Ok(fd)
    }
    fn close_restricted(&mut self, fd: OwnedFd) {
        let raw = fd.as_raw_fd();
        self.0.paths.borrow_mut().retain(|_, value| *value != raw);
        // During suspend, libinput closes devices before reporting removal.
        let lease = self.0.ids.borrow_mut().remove(&raw);
        if let Some(Lease { id, anchor }) = lease {
            self.0.contacts.borrow_mut().remove(&id);
            drop(anchor);
            self.0.session.close_device_owned(id, fd);
        }
        // Unknown descriptors still close by OwnedFd drop.
    }
}
type EventHandler = Rc<dyn Fn(Event)>;
pub struct LibinputContext {
    event_loop: Rc<EventLoop>,
    context: RefCell<Libinput>,
    restricted: RestrictedDevices,
    watch: Cell<u64>,
    active: Cell<bool>,
    on_event: RefCell<Option<EventHandler>>,
}
impl LibinputContext {
    pub fn create(
        session: Rc<dyn Session>,
        ev: &Rc<EventLoop>,
        handler: EventHandler,
    ) -> Option<Rc<Self>> {
        let result = Self::create_deferred(session, ev, handler)?;
        result.dispatch();
        Some(result)
    }
    // The source backend needs to install its own context handle before
    // processing the initial DeviceAdded events (touchpad fd association).
    pub(super) fn create_deferred(
        session: Rc<dyn Session>,
        ev: &Rc<EventLoop>,
        handler: EventHandler,
    ) -> Option<Rc<Self>> {
        let name = session.seat_name();
        if name.contains('\0') {
            return None;
        }
        let restricted = RestrictedDevices::new(session);
        let mut context = Libinput::new_with_udev(restricted.clone());
        if context.as_raw().is_null() {
            warn("Failed to create a libinput context");
            return None;
        }
        if context.udev_assign_seat(&name).is_err() {
            warn("Failed to assign libinput to seat");
            return None;
        }
        Self::with_context(context, restricted, ev, handler)
    }
    pub(super) fn with_context(
        context: Libinput,
        restricted: RestrictedDevices,
        ev: &Rc<EventLoop>,
        handler: EventHandler,
    ) -> Option<Rc<Self>> {
        if context.as_raw().is_null() || context.as_raw_fd() < 0 {
            return None;
        }
        let result = Rc::new(Self {
            event_loop: ev.clone(),
            context: RefCell::new(context),
            restricted,
            watch: 0.into(),
            active: true.into(),
            on_event: RefCell::new(Some(handler)),
        });
        let weak = Rc::downgrade(&result);
        let watch = ev
            .watch(
                result.context.borrow().as_fd(),
                libc::EPOLLIN as u32,
                move |_, _| {
                    if let Some(context) = weak.upgrade() {
                        context.dispatch();
                    }
                },
            )
            .ok()?;
        result.watch.set(watch);
        Some(result)
    }
    pub fn restricted(&self) -> RestrictedDevices {
        self.restricted.clone()
    }
    pub fn set_event_handler(&self, handler: Option<EventHandler>) {
        self.on_event.replace(handler);
    }
    pub fn is_active(&self) -> bool {
        self.active.get()
    }
    pub fn set_active(&self, active: bool) {
        if self.active.replace(active) == active {
            return;
        }
        if active {
            let _ = self.context.borrow_mut().resume();
        } else {
            self.context.borrow_mut().suspend();
        }
        // In particular drain releases queued by suspend immediately,
        // rather than leaving held keys repeating until activation.
        self.dispatch();
    }
    pub fn dispatch(&self) {
        if self.context.borrow_mut().dispatch().is_err() {
            warn("libinput_dispatch failed");
            return;
        }
        self.restricted.update_contacts(monotonic_now());
        loop {
            let event = self.context.borrow_mut().next();
            let Some(event) = event else {
                break;
            };
            let callback = self.on_event.borrow().clone();
            if let Some(callback) = callback {
                callback(event);
            }
        }
    }
}
impl Drop for LibinputContext {
    fn drop(&mut self) {
        if self.watch.get() != 0 {
            self.event_loop.unwatch(self.watch.get());
        }
        self.on_event.get_mut().take();
        // The context is dropped before the restricted session handle,
        // returning each native fd through close_restricted.
    }
}
fn warn(text: &str) {
    cf_input().log(LogLevel::Warning, |log| {
        log.append(text);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{backend::session::session::OpenedDevice, core::main_loop::MainLoop};
    use lawn_toolkit::base::signal::Signal;
    use std::os::fd::BorrowedFd;
    #[derive(Default)]
    struct EmptySeat {
        changed: Signal<bool>,
    }
    impl Session for EmptySeat {
        fn seat_name(&self) -> String {
            "seat0".into()
        }
        fn is_active(&self) -> bool {
            true
        }
        fn open_device(&self, _: &Path) -> Option<OpenedDevice> {
            None
        }
        fn close_device(&self, _: DeviceId) {}
        fn open_device_owned(&self, _: &Path) -> Result<(DeviceId, OwnedFd), i32> {
            Err(libc::ENODEV)
        }
        fn close_device_owned(&self, _: DeviceId, _: OwnedFd) {}
        fn with_device_fd(&self, _: DeviceId, _: &mut dyn FnMut(BorrowedFd<'_>)) -> bool {
            false
        }
        fn switch_session(&self, _: i32) {}
        fn active_changed(&self) -> &Signal<bool> {
            &self.changed
        }
    }
    #[test]
    fn native_libinput_path_context_dispatch_suspend_resume_and_drop() {
        let main = MainLoop::new().unwrap();
        let session = Rc::new(EmptySeat::default());
        let restricted = RestrictedDevices::new(session);
        // Path backend has no devices, cannot inspect or grab actual input.
        let libinput = Libinput::new_from_path(restricted.clone());
        let events = Rc::new(Cell::new(0));
        let c = events.clone();
        let context = LibinputContext::with_context(
            libinput,
            restricted,
            main.event_loop(),
            Rc::new(move |_| c.set(c.get() + 1)),
        )
        .unwrap();
        assert!(context.is_active());
        context.dispatch();
        context.set_active(false);
        assert!(!context.is_active());
        context.set_active(false);
        context.set_active(true);
        assert!(context.is_active());
        main.event_loop().dispatch().unwrap();
        assert_eq!(events.get(), 0);
        drop(context);
        main.event_loop().dispatch().unwrap();
    }
}
