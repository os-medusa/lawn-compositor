// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::backend::drm::gpu_boost_policy::GpuBoostPolicy as Policy;
use std::time::{Duration, Instant};
fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}
#[test]
fn nothing_is_held_before_frame() {
    let p = Policy::default();
    assert!(!p.holds(Instant::now()));
    assert_eq!(p.release_time(), None);
}
#[test]
fn one_off_redraws_hold_nothing() {
    let mut p = Policy::default();
    let mut now = Instant::now();
    for _ in 0..10 {
        p.compositor_frame(now);
        assert!(!p.holds(now));
        now += ms(500);
    }
    now += ms(60000);
    p.compositor_frame(now);
    assert!(!p.holds(now));
    assert_eq!(p.release_time(), None);
}
#[test]
fn second_frame_on_inclusive_gap_starts_hold() {
    let mut p = Policy::default();
    let start = Instant::now();
    p.compositor_frame(start);
    assert!(!p.holds(start));
    let second = start + Policy::STREAK_GAP;
    p.compositor_frame(second);
    assert!(p.holds(second));
    assert_eq!(p.release_time(), Some(second + Policy::LINGER));
}
#[test]
fn frames_hold_until_linger_ends() {
    let mut p = Policy::default();
    let mut now = Instant::now();
    p.compositor_frame(now);
    for _ in 0..40 {
        now += ms(50);
        p.compositor_frame(now);
        assert!(p.holds(now));
    }
    assert_eq!(p.release_time(), Some(now + Policy::LINGER));
    assert!(p.holds(now + Policy::LINGER - ms(1)));
    assert!(!p.holds(now + Policy::LINGER));
}
#[test]
fn single_caret_redraw_does_not_extend_hold() {
    let mut p = Policy::default();
    let start = Instant::now();
    p.compositor_frame(start);
    p.compositor_frame(start + ms(20));
    let release = start + ms(20) + Policy::LINGER;
    p.compositor_frame(start + ms(495));
    assert!(p.holds(start + ms(495)));
    assert_eq!(p.release_time(), Some(release));
    p.compositor_frame(start + ms(970));
    assert!(!p.holds(start + ms(970)));
}
#[test]
fn another_animation_during_linger_extends_hold() {
    let mut p = Policy::default();
    let start = Instant::now();
    for offset in [0, 20, 300, 316] {
        p.compositor_frame(start + ms(offset));
    }
    assert_eq!(p.release_time(), Some(start + ms(316) + Policy::LINGER));
}
#[test]
fn inactive_session_discards_streak_and_hold() {
    let mut p = Policy::default();
    let start = Instant::now();
    p.compositor_frame(start);
    p.compositor_frame(start + ms(10));
    assert!(p.holds(start + ms(10)));
    p.set_active(false);
    assert!(!p.holds(start + ms(10)));
    assert_eq!(p.release_time(), None);
    p.compositor_frame(start + ms(20));
    p.compositor_frame(start + ms(30));
    assert!(!p.holds(start + ms(30)));
    p.set_active(true);
    p.compositor_frame(start + ms(40));
    assert!(!p.holds(start + ms(40)));
    p.compositor_frame(start + ms(50));
    assert!(p.holds(start + ms(50)));
}
#[test]
fn expected_animation_holds_before_first_frame() {
    let mut p = Policy::default();
    let start = Instant::now();
    p.expect_animation(start);
    assert!(p.holds(start));
    assert_eq!(p.release_time(), Some(start + Policy::LINGER));
    p.compositor_frame(start + ms(300));
    p.compositor_frame(start + ms(316));
    assert!(p.holds(start + Policy::LINGER));
    p.set_active(false);
    p.expect_animation(start + ms(400));
    assert!(!p.holds(start + ms(400)));
}
