// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use super::gpu_boost_policy::GpuBoostPolicy;
use crate::core::logging::{LogLevel, cf_drm};
use lawn_toolkit::base::{event_loop::EventLoop, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    io,
    rc::{Rc, Weak},
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
const RELEASE_TIMEOUT: Duration = Duration::from_secs(1);
#[derive(Default)]
struct WorkerState {
    peak: bool,
    applied: bool,
    applying: bool,
    quit: bool,
}
#[derive(Default)]
struct Worker {
    state: Mutex<WorkerState>,
    changed: Condvar,
    settled: Condvar,
}
pub struct AmdgpuBoost {
    policy: RefCell<GpuBoostPolicy>,
    performance: Cell<bool>,
    active: Cell<bool>,
    sleeping: Cell<bool>,
    wanted: Cell<bool>,
    release: Rc<Timer>,
    worker: Arc<Worker>,
    thread: Option<JoinHandle<()>>,
}
impl AmdgpuBoost {
    /// Native context lifetime belongs to the setter capture, as in the source.
    /// Keep blocking pstate operations off the compositor event loop.
    pub fn new(
        ev: &Rc<EventLoop>,
        set_peak: impl FnMut(bool) + Send + 'static,
    ) -> io::Result<Rc<Self>> {
        let worker = Arc::new(Worker::default());
        let thread_worker = worker.clone();
        let thread = thread::Builder::new()
            .name("lawn-amdgpu-boost".into())
            .spawn(move || Self::run(thread_worker, set_peak))?;
        Ok(Rc::new_cyclic(|weak: &Weak<Self>| {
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
                active: true.into(),
                sleeping: false.into(),
                wanted: false.into(),
                release,
                worker,
                thread: Some(thread),
            }
        }))
    }
    pub fn compositor_frame(&self) {
        let now = Instant::now();
        self.policy.borrow_mut().compositor_frame(now);
        self.update(now);
    }
    pub fn expect_animation(&self) {
        let now = Instant::now();
        self.policy.borrow_mut().expect_animation(now);
        self.update(now);
    }
    pub fn set_active(&self, active: bool) {
        self.active.set(active);
        self.update_active();
    }
    pub fn set_sleeping(&self, sleeping: bool) {
        self.sleeping.set(sleeping);
        self.update_active();
        if !sleeping {
            return;
        }
        let state = self.worker.state.lock().unwrap();
        let (_state, timeout) = self
            .worker
            .settled
            .wait_timeout_while(state, RELEASE_TIMEOUT, |s| s.applying || s.applied)
            .unwrap();
        if timeout.timed_out() {
            cf_drm().log(LogLevel::Warning, |log| {
                log.append("The GPU still holds its peak clock while going to sleep");
            });
        }
    }
    pub fn set_performance_profile(&self, performance: bool) {
        if performance == self.performance.replace(performance) {
            return;
        }
        if performance {
            self.update(Instant::now());
        } else {
            self.release.stop();
            self.want(false);
        }
    }
    fn update_active(&self) {
        let active = self.active.get() && !self.sleeping.get();
        self.policy.borrow_mut().set_active(active);
        if !active {
            self.release.stop();
            self.want(false);
        }
    }
    fn update(&self, now: Instant) {
        let policy = self.policy.borrow();
        if !self.performance.get() || !policy.holds(now) {
            return;
        }
        self.want(true);
        if !self.release.is_active() {
            if let Some(until) = policy.release_time() {
                let _ = self
                    .release
                    .start_with(until.saturating_duration_since(now));
            }
        }
    }
    fn on_release_timeout(&self) {
        let now = Instant::now();
        let policy = self.policy.borrow();
        if self.performance.get() && policy.holds(now) {
            if let Some(until) = policy.release_time() {
                let _ = self
                    .release
                    .start_with(until.saturating_duration_since(now));
            }
        } else {
            self.want(false);
        }
    }
    fn want(&self, peak: bool) {
        if self.wanted.replace(peak) == peak {
            return;
        }
        self.worker.state.lock().unwrap().peak = peak;
        self.worker.changed.notify_one();
    }
    fn run(worker: Arc<Worker>, mut set_peak: impl FnMut(bool)) {
        let mut state = worker.state.lock().unwrap();
        loop {
            state = worker
                .changed
                .wait_while(state, |s| !s.quit && s.peak == s.applied)
                .unwrap();
            if state.quit {
                return;
            }
            let peak = state.peak;
            state.applying = true;
            drop(state);
            set_peak(peak);
            state = worker.state.lock().unwrap();
            state.applying = false;
            state.applied = peak;
            worker.settled.notify_all();
        }
    }
}
impl Drop for AmdgpuBoost {
    fn drop(&mut self) {
        self.release.stop();
        self.worker.state.lock().unwrap().quit = true;
        self.worker.changed.notify_one();
        if let Some(thread) = self.thread.take() {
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
        let context = native::Context::create(fd)?;
        Self::new(ev, move |peak| context.set_peak(peak)).ok()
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
        pub(super) fn set_peak(&self, peak: bool) {
            // Another native context may hold a pstate: EBUSY is non-fatal,
            // preserving the source's best-effort behavior.
            let _ = self.api.context_op(
                std::os::fd::AsFd::as_fd(&self.fd),
                SET_STABLE_PSTATE,
                self.id,
                if peak { PEAK } else { NONE },
            );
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
