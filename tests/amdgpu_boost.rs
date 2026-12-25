// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{backend::drm::amdgpu_boost::AmdgpuBoost, core::main_loop::MainLoop};
use std::{
    os::fd::AsFd,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};
struct Fixture {
    boost: Rc<AmdgpuBoost>,
    main: MainLoop,
    calls: Arc<AtomicUsize>,
    held: Arc<AtomicBool>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let held = Arc::new(AtomicBool::new(false));
        let (c, h) = (calls.clone(), held.clone());
        let boost = AmdgpuBoost::new(main.event_loop(), move |peak| {
            c.fetch_add(1, SeqCst);
            thread::sleep(Duration::from_millis(50));
            h.store(peak, SeqCst);
        })
        .unwrap();
        boost.set_active(true);
        boost.set_performance_profile(true);
        Self {
            boost,
            main,
            calls,
            held,
        }
    }
    fn pressure(&self) {
        use lawn_compositor::backend::drm::gpu_boost_policy::GpuBoostPolicy;
        for _ in 0..GpuBoostPolicy::MIN_PRESSURE_SAMPLES {
            self.boost.observe_deadline_pressure(0, true);
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn wait(&self, condition: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(3);
        while !condition() {
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn run_for(&self, duration: Duration) {
        let end = Instant::now() + duration;
        while Instant::now() < end {
            self.main.event_loop().dispatch().unwrap();
            thread::sleep(Duration::from_millis(1));
        }
    }
}
#[test]
fn sleep_waits_for_release() {
    let f = Fixture::new();
    f.pressure();
    f.wait(|| f.held.load(SeqCst));
    f.boost.set_sleeping(true);
    assert!(!f.held.load(SeqCst));
}
#[test]
fn sleep_waits_for_raise_underway() {
    let f = Fixture::new();
    f.pressure();
    f.wait(|| f.calls.load(SeqCst) == 1);
    f.boost.set_sleeping(true);
    assert!(!f.held.load(SeqCst));
    assert_eq!(f.calls.load(SeqCst), 2);
}
#[test]
fn no_raise_while_sleeping() {
    let f = Fixture::new();
    f.boost.set_sleeping(true);
    f.boost.set_active(true);
    f.pressure();
    f.boost.observe_deadline_pressure(0, true);
    f.boost.observe_deadline_pressure(0, true);
    f.run_for(Duration::from_millis(100));
    assert_eq!(f.calls.load(SeqCst), 0);
    f.boost.set_sleeping(false);
    f.pressure();
    f.wait(|| f.held.load(SeqCst));
    f.boost.set_sleeping(true);
}
#[test]
fn waking_leaves_inactive_seat_released() {
    let f = Fixture::new();
    f.boost.set_active(false);
    f.boost.set_sleeping(true);
    f.boost.set_sleeping(false);
    f.pressure();
    f.run_for(Duration::from_millis(100));
    assert_eq!(f.calls.load(SeqCst), 0);
}
#[test]
fn fresh_performance_pressure_is_required_across_sleep() {
    let f = Fixture::new();
    f.boost.set_performance_profile(false);
    f.pressure();
    f.run_for(Duration::from_millis(100));
    assert_eq!(f.calls.load(SeqCst), 0);
    f.boost.set_sleeping(true);
    f.boost.set_performance_profile(true);
    f.pressure();
    f.boost.observe_deadline_pressure(0, true);
    f.run_for(Duration::from_millis(100));
    assert_eq!(f.calls.load(SeqCst), 0);
    f.boost.set_sleeping(false);
    f.pressure();
    f.wait(|| f.held.load(SeqCst));
    f.boost.set_performance_profile(false);
    f.wait(|| !f.held.load(SeqCst));
    assert_eq!(f.calls.load(SeqCst), 2);
}
#[test]
fn real_release_timer_drops_peak_without_another_frame() {
    let f = Fixture::new();
    f.pressure();
    f.wait(|| f.held.load(SeqCst));
    f.wait(|| !f.held.load(SeqCst));
    assert_eq!(f.calls.load(SeqCst), 2);
}
#[test]
fn non_drm_fd_is_refused_without_context_or_peak() {
    let main = MainLoop::new().unwrap();
    let fd = std::fs::File::open("/dev/null").unwrap();
    assert!(AmdgpuBoost::create(main.event_loop(), fd.as_fd()).is_none());
}

#[test]
fn source_session_sleep_observer_releases_peak_before_returning() {
    use lawn_compositor::{
        core::session_policies::GpuSleepPolicy,
        session::{session_controller::SessionController, session_state::SessionState},
    };
    let f = Fixture::new();
    let session = SessionController::new(None, None, SessionState::Active);
    let observer = GpuSleepPolicy::new(&session);
    observer.set_boost(Some(&f.boost));
    f.pressure();
    f.wait(|| f.held.load(SeqCst));
    session.set_sleeping(true);
    assert!(!f.held.load(SeqCst));
    f.pressure();
    f.run_for(Duration::from_millis(100));
    assert!(!f.held.load(SeqCst));
    session.set_sleeping(false);
    f.pressure();
    f.wait(|| f.held.load(SeqCst));
    session.set_sleeping(true);
    assert!(!f.held.load(SeqCst));
}

#[test]
fn locking_and_unknown_profile_revoke_and_forget_pressure() {
    let f = Fixture::new();
    f.pressure();
    f.wait(|| f.held.load(SeqCst));
    f.boost.set_blocked(true);
    f.wait(|| !f.held.load(SeqCst));
    f.pressure();
    f.run_for(Duration::from_millis(30));
    assert_eq!(f.calls.load(SeqCst), 2);
    f.boost.set_blocked(false);
    f.boost.observe_deadline_pressure(0, true);
    f.boost.set_performance_profile(false);
    f.boost.set_performance_profile(true);
    f.boost.observe_deadline_pressure(0, true);
    thread::sleep(Duration::from_millis(1));
    f.boost.observe_deadline_pressure(0, true);
    f.run_for(Duration::from_millis(30));
    assert_eq!(
        f.calls.load(SeqCst),
        2,
        "old pressure must not carry across eligibility"
    );
    f.pressure();
    f.wait(|| f.held.load(SeqCst));
    f.boost.set_performance_profile(false);
    f.wait(|| !f.held.load(SeqCst));
}

#[test]
fn worker_independently_releases_when_the_event_loop_stalls() {
    use lawn_compositor::backend::drm::gpu_boost_policy::GpuBoostPolicy;
    let f = Fixture::new();
    f.pressure();
    f.wait(|| f.held.load(SeqCst));
    // Do not dispatch the compositor's timer or other events.
    thread::sleep(GpuBoostPolicy::LINGER + Duration::from_millis(100));
    assert!(!f.held.load(SeqCst));
    assert_eq!(f.calls.load(SeqCst), 2);
}
