// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::backend::drm::gpu_boost_policy::GpuBoostPolicy as Policy;
use std::time::{Duration, Instant};
fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}
fn enabled() -> Policy {
    let mut p = Policy::default();
    p.set_active(true);
    p
}
fn streak(p: &mut Policy, now: Instant, output: u64) -> Instant {
    for i in 0..Policy::MIN_PRESSURE_SAMPLES {
        p.observe(output, now + ms(u64::from(i) * 10), true);
    }
    now + ms(10 * u64::from(Policy::MIN_PRESSURE_SAMPLES - 1))
}
#[test]
fn default_is_closed_even_with_pressure() {
    let mut p = Policy::default();
    let now = streak(&mut p, Instant::now(), 0);
    assert!(!p.holds(now));
    assert_eq!(p.release_time(), None);
}
#[test]
fn cheap_repaints_and_isolated_misses_do_not_boost() {
    let mut p = enabled();
    let start = Instant::now();
    for i in 0..500 {
        let now = start + ms(i * 8);
        p.observe(0, now, i % 10 == 0);
        assert!(!p.holds(now));
    }
    assert_eq!(p.release_time(), None);
}
#[test]
fn only_three_consecutive_misses_on_one_output_start_hold() {
    let mut p = enabled();
    let now = Instant::now();
    for i in 0..=1 {
        p.observe(i, now, true);
        p.observe(i, now + ms(10), true);
        assert!(!p.holds(now + ms(10)));
    }
    let end = now + ms(20);
    p.observe(0, end, true);
    assert!(p.holds(end));
    assert_eq!(p.release_time(), Some(end + Policy::LINGER));
}
#[test]
fn long_gap_and_duplicate_timestamps_are_not_a_streak() {
    let mut p = enabled();
    let start = Instant::now();
    p.observe(0, start, true);
    p.observe(0, start, true);
    p.observe(0, start + Policy::STREAK_GAP + ms(1), true);
    p.observe(0, start + Policy::STREAK_GAP + ms(2), true);
    assert!(!p.holds(start + Policy::STREAK_GAP + ms(2)));
}
#[test]
fn quiet_frame_does_not_extend_short_hold() {
    let mut p = enabled();
    let end = streak(&mut p, Instant::now(), 0);
    let until = end + Policy::LINGER;
    p.observe(0, end + ms(8), false);
    assert_eq!(p.release_time(), Some(until));
    p.expire(until);
    assert!(!p.holds(until));
}
#[test]
fn continuous_pressure_is_capped_and_requires_cooldown_and_fresh_misses() {
    let mut p = enabled();
    let end = streak(&mut p, Instant::now(), 0);
    for i in 1..50 {
        let time = end + ms(i * 10);
        p.observe(0, time, true);
        assert!(p.holds(time));
        assert!(p.release_time().unwrap() <= end + Policy::MAX_HOLD);
    }
    let cap = end + Policy::MAX_HOLD;
    p.observe(0, cap, true);
    assert!(!p.holds(cap));
    p.observe(0, cap + Policy::COOLDOWN - ms(1), true);
    assert!(!p.holds(cap + Policy::COOLDOWN - ms(1)));
    let resumed = cap + Policy::COOLDOWN;
    p.observe(0, resumed, true);
    p.observe(0, resumed + ms(10), true);
    assert!(!p.holds(resumed + ms(10)));
    p.observe(0, resumed + ms(20), true);
    assert!(p.holds(resumed + ms(20)));
}
#[test]
fn inactivity_and_topology_change_revoke_current_and_old_pressure() {
    let mut p = enabled();
    let end = streak(&mut p, Instant::now(), 0);
    assert!(p.holds(end));
    p.set_active(false);
    assert!(!p.holds(end));
    p.observe(0, end + ms(10), true);
    p.set_active(true);
    p.observe(0, end + ms(20), true);
    p.observe(0, end + ms(30), true);
    assert!(!p.holds(end + ms(30)));
    p.observe(0, end + ms(40), true);
    assert!(p.holds(end + ms(40)));
    p.reset();
    assert!(!p.holds(end + ms(40)));
}
