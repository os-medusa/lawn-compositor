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
        boost.set_performance_profile(true);
        Self {
            boost,
            main,
            calls,
            held,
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
    f.boost.expect_animation();
    f.wait(|| f.held.load(SeqCst));
    f.boost.set_sleeping(true);
    assert!(!f.held.load(SeqCst));
}
#[test]
fn sleep_waits_for_raise_underway() {
    let f = Fixture::new();
    f.boost.expect_animation();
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
    f.boost.expect_animation();
    f.boost.compositor_frame();
    f.boost.compositor_frame();
    f.run_for(Duration::from_millis(100));
    assert_eq!(f.calls.load(SeqCst), 0);
    f.boost.set_sleeping(false);
    f.boost.expect_animation();
    f.wait(|| f.held.load(SeqCst));
    f.boost.set_sleeping(true);
}
#[test]
fn waking_leaves_inactive_seat_released() {
    let f = Fixture::new();
    f.boost.set_active(false);
    f.boost.set_sleeping(true);
    f.boost.set_sleeping(false);
    f.boost.expect_animation();
    f.run_for(Duration::from_millis(100));
    assert_eq!(f.calls.load(SeqCst), 0);
}
#[test]
fn performance_is_required_across_sleep() {
    let f = Fixture::new();
    f.boost.set_performance_profile(false);
    f.boost.expect_animation();
    f.run_for(Duration::from_millis(100));
    assert_eq!(f.calls.load(SeqCst), 0);
    f.boost.set_sleeping(true);
    f.boost.set_performance_profile(true);
    f.boost.expect_animation();
    f.boost.compositor_frame();
    f.run_for(Duration::from_millis(100));
    assert_eq!(f.calls.load(SeqCst), 0);
    f.boost.set_sleeping(false);
    f.boost.expect_animation();
    f.wait(|| f.held.load(SeqCst));
    f.boost.set_performance_profile(false);
    f.wait(|| !f.held.load(SeqCst));
    assert_eq!(f.calls.load(SeqCst), 2);
}
#[test]
fn real_release_timer_drops_peak_without_another_frame() {
    let f = Fixture::new();
    f.boost.expect_animation();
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
    f.boost.expect_animation();
    f.wait(|| f.held.load(SeqCst));
    session.set_sleeping(true);
    assert!(!f.held.load(SeqCst));
    f.boost.expect_animation();
    f.run_for(Duration::from_millis(100));
    assert!(!f.held.load(SeqCst));
    session.set_sleeping(false);
    f.boost.expect_animation();
    f.wait(|| f.held.load(SeqCst));
    session.set_sleeping(true);
    assert!(!f.held.load(SeqCst));
}
