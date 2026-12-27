// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use super::gpu_boost_policy::GpuBoostPolicy;
#[path = "power_profile_monitor.rs"]
mod profile;
use crate::ipc::local_dispatch::{LocalEndpoint, LocalProxy};
use lawn_toolkit::base::{event_loop::EventLoop, signal::Signal, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    io,
    rc::{Rc, Weak},
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
struct WorkerState {
    peak_until: Option<Instant>,
    // Desired and attempted states are distinct from a driver's accepted state.
    attempted_peak: bool,
    accepted_peak: Option<bool>,
    applying: bool,
    retry_release: bool,
    sleep_awaiting: bool,
    quit: bool,
}
impl Default for WorkerState {
    fn default() -> Self {
        Self {
            peak_until: None,
            attempted_peak: false,
            accepted_peak: Some(false),
            applying: false,
            retry_release: false,
            sleep_awaiting: false,
            quit: false,
        }
    }
}
#[derive(Default)]
struct Worker {
    state: Mutex<WorkerState>,
    changed: Condvar,
}
pub struct AmdgpuBoost {
    policy: RefCell<GpuBoostPolicy>,
    performance: Cell<bool>,
    active: Cell<bool>,
    sleeping: Cell<bool>,
    blocked: Cell<bool>,
    wanted: Cell<Option<Instant>>,
    profile_monitor: RefCell<Option<profile::ProfileMonitor>>,
    release: Rc<Timer>,
    worker: Arc<Worker>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    thread: RefCell<Option<JoinHandle<()>>>,
    /// Main-loop readiness notification during sleep preparation. Consumers
    /// must query current worker state, not trust an old completion.
    pub sleep_release_changed: Signal<()>,
}
impl AmdgpuBoost {
    /// Native context lifetime belongs to the setter capture, as in the source.
    /// Keep blocking pstate operations off the compositor event loop.
    pub fn new(
        ev: &Rc<EventLoop>,
        set_peak: impl FnMut(bool) -> bool + Send + 'static,
    ) -> io::Result<Rc<Self>> {
        let worker = Arc::new(Worker::default());
        let thread_worker = worker.clone();
        let boost = Rc::new_cyclic(|weak: &Weak<Self>| {
            let release = Timer::new(ev);
            release.set_single_shot(true);
            let weak = weak.clone();
            release.on_timeout(move |_| {
                if let Some(boost) = weak.upgrade() {
                    boost.on_release_timeout();
                }
            });
            Self {
                policy: RefCell::default(),
                performance: false.into(),
                active: false.into(),
                sleeping: false.into(),
                blocked: false.into(),
                wanted: None.into(),
                profile_monitor: Default::default(),
                release,
                worker,
                endpoint: Default::default(),
                thread: Default::default(),
                sleep_release_changed: Signal::default(),
            }
        });
        let endpoint = LocalEndpoint::register(&boost, ev);
        let completion = endpoint.proxy();
        boost.endpoint.replace(Some(endpoint));
        let thread = thread::Builder::new()
            .name("lawn-amdgpu-boost".into())
            .spawn(move || Self::run(thread_worker, set_peak, completion))?;
        boost.thread.replace(Some(thread));
        Ok(boost)
    }
    pub fn observe_deadline_pressure(&self, output: u64, pressured: bool) {
        let now = Instant::now();
        self.policy.borrow_mut().observe(output, now, pressured);
        self.update(now);
    }
    pub fn clear_pressure(&self) {
        self.policy.borrow_mut().reset();
        self.release.stop();
        self.want(None);
    }
    pub fn set_blocked(&self, blocked: bool) {
        self.blocked.set(blocked);
        self.update_active();
    }
    pub fn set_active(&self, active: bool) {
        self.active.set(active);
        self.update_active();
    }
    pub fn set_sleeping(&self, sleeping: bool) {
        let new_sleep = sleeping && !self.sleeping.get();
        self.sleeping.set(sleeping);
        let retry = {
            let mut state = self.worker.state.lock().unwrap();
            state.sleep_awaiting = sleeping;
            // A failed prior NONE (e.g. on locking) may have left the
            // context forcing clocks. Retry once for this new sleep, not
            // on each notification or in a worker retry loop.
            let retry = new_sleep
                && state.peak_until.is_none()
                && !state.attempted_peak
                && !state.applying
                && state.accepted_peak != Some(false)
                && !state.retry_release;
            if retry {
                state.retry_release = true;
            }
            if !sleeping {
                state.retry_release = false;
            }
            retry
        };
        self.update_active();
        if retry {
            self.worker.changed.notify_one();
        }
    }
    pub fn sleep_release_confirmed(&self) -> bool {
        let state = self.worker.state.lock().unwrap();
        state.peak_until.is_none()
            && !state.applying
            && !state.retry_release
            && state.accepted_peak == Some(false)
    }
    pub fn set_performance_profile(&self, performance: bool) {
        if performance != self.performance.replace(performance) {
            self.update_active();
        }
    }
    fn update_active(&self) {
        let eligible = self.active.get()
            && !self.sleeping.get()
            && !self.blocked.get()
            && self.performance.get();
        self.policy.borrow_mut().set_active(eligible);
        if !eligible {
            self.release.stop();
            self.want(None);
        }
    }
    fn update(&self, now: Instant) {
        let until = {
            let mut policy = self.policy.borrow_mut();
            policy.expire(now);
            policy.holds(now).then(|| policy.release_time()).flatten()
        };
        let Some(until) = until else {
            self.release.stop();
            self.want(None);
            return;
        };
        // Never assert PEAK unless a release timer is independently armed.
        // If the timer fails, the optional hint stays disabled.
        if !self.release.is_active()
            && self
                .release
                .start_with(until.saturating_duration_since(now))
                .is_err()
        {
            self.clear_pressure();
            return;
        }
        self.want(Some(until));
    }
    fn on_release_timeout(&self) {
        self.release.stop();
        self.update(Instant::now());
    }
    fn want(&self, until: Option<Instant>) {
        if self.wanted.replace(until) == until {
            return;
        }
        let mut state = self.worker.state.lock().unwrap();
        state.peak_until = until;
        if until.is_some() {
            state.retry_release = false;
        }
        drop(state);
        self.worker.changed.notify_one();
    }
    fn run(
        worker: Arc<Worker>,
        mut set_peak: impl FnMut(bool) -> bool,
        completion: LocalProxy<Self>,
    ) {
        let mut state = worker.state.lock().unwrap();
        loop {
            if state.quit {
                let needs_release = state.accepted_peak != Some(false);
                drop(state);
                if needs_release {
                    set_peak(false);
                }
                return;
            }
            let now = Instant::now();
            if state.peak_until.is_some_and(|until| now >= until) {
                state.peak_until = None;
            }
            let peak = state.peak_until.is_some();
            if peak != state.attempted_peak || state.retry_release {
                state.retry_release = false;
                state.applying = true;
                drop(state);
                let accepted = set_peak(peak);
                state = worker.state.lock().unwrap();
                state.applying = false;
                state.attempted_peak = peak;
                state.accepted_peak = accepted.then_some(peak);
                let notify = state.sleep_awaiting;
                drop(state);
                if notify {
                    completion.post(|boost| boost.sleep_release_changed.emit(()));
                }
                state = worker.state.lock().unwrap();
            } else if let Some(until) = state.peak_until {
                // Independent watchdog: a busy/stalled compositor event loop
                // cannot prolong a forcing request beyond its last deadline.
                state = worker
                    .changed
                    .wait_timeout(state, until.saturating_duration_since(now))
                    .unwrap()
                    .0;
            } else {
                state = worker.changed.wait(state).unwrap();
            }
        }
    }
}
impl Drop for AmdgpuBoost {
    fn drop(&mut self) {
        self.profile_monitor.get_mut().take();
        self.endpoint.get_mut().take();
        self.release.stop();
        self.worker.state.lock().unwrap().quit = true;
        self.worker.changed.notify_one();
        if let Some(thread) = self.thread.get_mut().take() {
            let _ = thread.join();
        }
        // The setter's owned native context is freed on worker exit, restoring
        // the stable pstate even if a peak request had already been applied.
    }
}

impl AmdgpuBoost {
    /// The native source rejects unsupported/fan-forcing GPUs or context
    /// allocation failure. The caller keeps ownership of its device; a
    /// duplicate fd safely extends that same open file description for the worker.
    pub fn create(ev: &Rc<EventLoop>, fd: std::os::fd::BorrowedFd<'_>) -> Option<Rc<Self>> {
        let mut context = Some(native::Context::create(fd)?);
        let boost = Self::new(ev, move |peak| {
            // A failed release must not leave a live forcing context. Also
            // stop attempting PEAK after a rejected native request.
            let accepted = context
                .as_ref()
                .is_some_and(|context| context.set_peak(peak));
            if !accepted {
                context.take();
            }
            accepted
        })
        .ok()?;
        // Asynchronous read-only profile observation only for a real AMDGPU
        // context. Failure leaves the default false gate closed.
        if let Ok(watch) = profile::ProfileMonitor::start(&boost, ev) {
            boost.profile_monitor.replace(Some(watch));
        }
        Some(boost)
    }
}
#[allow(unsafe_code)]
mod native {
    use std::{
        ffi::{c_int, c_ulong, c_void},
        os::fd::{AsRawFd, BorrowedFd, OwnedFd},
    };
    // libdrm's native drmCommandWrite/Read API, same Linux UAPI as the
    // original. drm-rs lacks AMDGPU_CTX and AMDGPU_INFO_DEV_INFO wrappers.
    const CTX: c_ulong = 0x02;
    const INFO: c_ulong = 0x05;
    const ALLOC: u32 = 1;
    const FREE: u32 = 2;
    const SET_STABLE_PSTATE: u32 = 6;
    const NONE: u32 = 0;
    const PEAK: u32 = 4;
    const DEV_INFO: u32 = 0x16;
    const FAMILY_AI: u32 = 141;
    type Command = unsafe extern "C" fn(c_int, c_ulong, *mut c_void, c_ulong) -> c_int;
    // UAPI drm_amdgpu_ctx is a 16-byte union, input words op/flags/ctx/priority.
    // Its alloc output starts at the first word.
    #[repr(C, align(8))]
    struct ContextArgs {
        words: [u32; 4],
    }
    #[repr(C)]
    struct InfoArgs {
        return_pointer: u64,
        return_size: u32,
        query: u32,
        unused: [u32; 4],
    }
    const _: () =
        assert!(std::mem::size_of::<ContextArgs>() == 16 && std::mem::size_of::<InfoArgs>() == 32);
    struct Api {
        _library: libloading::Library,
        write: Command,
        write_read: Command,
    }
    impl Api {
        fn load() -> Option<Self> {
            // Both signatures are the system libdrm xf86drm.h declarations.
            let library = unsafe { libloading::Library::new("libdrm.so.2") }.ok()?;
            let write = *unsafe { library.get::<Command>(b"drmCommandWrite\0") }.ok()?;
            let write_read = *unsafe { library.get::<Command>(b"drmCommandWriteRead\0") }.ok()?;
            Some(Self {
                _library: library,
                write,
                write_read,
            })
        }
        fn family(&self, fd: BorrowedFd<'_>) -> Option<u32> {
            // AMDGPU_INFO_DEV_INFO's first five u32 fields are device_id,
            // chip_rev, external_rev, pci_rev, family. The documented return_size
            // bounds the kernel's copy to this prefix; no other fields are used.
            let mut prefix = [0u32; 5];
            let mut args = InfoArgs {
                return_pointer: prefix.as_mut_ptr() as usize as u64,
                return_size: std::mem::size_of_val(&prefix) as u32,
                query: DEV_INFO,
                unused: [0; 4],
            };
            let ret = unsafe {
                (self.write)(
                    fd.as_raw_fd(),
                    INFO,
                    (&mut args as *mut InfoArgs).cast(),
                    std::mem::size_of::<InfoArgs>() as c_ulong,
                )
            };
            (ret == 0).then_some(prefix[4])
        }
        fn context_op(&self, fd: BorrowedFd<'_>, op: u32, context: u32, flags: u32) -> Option<u32> {
            let mut args = ContextArgs {
                words: [op, flags, context, 0],
            };
            let ret = unsafe {
                (self.write_read)(
                    fd.as_raw_fd(),
                    CTX,
                    (&mut args as *mut ContextArgs).cast(),
                    std::mem::size_of::<ContextArgs>() as c_ulong,
                )
            };
            (ret == 0).then_some(args.words[0])
        }
    }
    pub(super) struct Context {
        api: Api,
        fd: OwnedFd,
        id: u32,
    }
    impl Context {
        pub(super) fn create(fd: BorrowedFd<'_>) -> Option<Self> {
            let api = Api::load()?;
            if api.family(fd)? <= FAMILY_AI {
                return None;
            }
            let fd = fd.try_clone_to_owned().ok()?;
            let id = api.context_op(std::os::fd::AsFd::as_fd(&fd), ALLOC, 0, 0)?;
            Some(Self { api, fd, id })
        }
        pub(super) fn set_peak(&self, peak: bool) -> bool {
            // Another native context may hold a pstate: a rejected optional
            // hint is not retried for the lifetime of this context.
            self.api
                .context_op(
                    std::os::fd::AsFd::as_fd(&self.fd),
                    SET_STABLE_PSTATE,
                    self.id,
                    if peak { PEAK } else { NONE },
                )
                .is_some()
        }
    }
    impl Drop for Context {
        fn drop(&mut self) {
            let _ = self
                .api
                .context_op(std::os::fd::AsFd::as_fd(&self.fd), FREE, self.id, 0);
        }
    }
}
