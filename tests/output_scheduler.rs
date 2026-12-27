// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! All original SchedulerTest timing cases, using an injected deterministic
//! Linux steady-clock nanosecond timeline. Scene/WM integration cases follow.
use lawn_compositor::render::output_scheduler::*;
use std::{cell::Cell, rc::Rc};
const MS: i64 = MILLISECOND;
const PERIOD: i64 = 10 * MS;
const BUDGET: i64 = PERIOD / 3;
struct Fixture {
    now: Rc<Cell<Time>>,
    s: OutputScheduler,
    pending: u64,
    renders: u32,
    commits: u32,
}
impl Fixture {
    fn new() -> Self {
        let now = Rc::new(Cell::new(0));
        let s = OutputScheduler::new(PERIOD, {
            let now = now.clone();
            move || now.get()
        })
        .unwrap();
        Self {
            now,
            s,
            pending: 0,
            renders: 0,
            commits: 0,
        }
    }
    fn at(&self, ns: Time) {
        self.now.set(ns);
    }
    fn advance(&self, ns: Duration) {
        self.at(self.now.get() + ns);
    }
    fn deadline(&self) -> Time {
        self.s.deadline().unwrap()
    }
    fn due(&self) {
        self.at(self.deadline());
    }
    fn request(&mut self) {
        self.s.request(Reason::Scene, false);
    }
    fn full(&mut self) {
        self.s.request(Reason::Scene, true);
    }
    fn submit(&mut self) {
        assert_eq!(self.pending, 0);
        self.pending = self.s.begin();
        assert_ne!(self.pending, 0);
        self.renders += 1;
        assert!(self.s.submitted(self.pending));
        self.commits += 1;
    }
    fn flip(&mut self) {
        assert!(self.s.complete(self.pending, None));
        self.pending = 0;
    }
    fn stamp(&mut self) {
        assert!(self.s.complete(self.pending, Some(self.now.get())));
        self.pending = 0;
    }
    fn start(&mut self) {
        self.s.resume();
        self.submit();
        self.flip();
    }
    fn stamp_at(&mut self, t: Time) {
        self.at(t);
        self.stamp();
    }
    fn stamp_aimed(&mut self) {
        self.stamp_at(self.s.frame_time() + PERIOD);
    }
    fn establish_vblank(&mut self) {
        self.start();
        self.request();
        self.due();
        self.submit();
        self.stamp_at(10 * MS);
    }
    fn draw_frame(&mut self, gpu: Duration, full: bool) {
        self.s.request(Reason::Scene, full);
        self.due();
        let began = self.now.get();
        self.submit();
        self.s.drawn(self.pending, began + gpu);
        self.stamp_aimed();
    }
}
#[test]
fn controlled_idle_has_no_wakeups_or_submissions() {
    let mut f = Fixture::new();
    f.start();
    f.advance(10 * SECOND);
    assert_eq!(f.s.deadline(), None);
    assert_eq!(f.s.begin(), 0);
    assert_eq!(f.renders, 1);
    assert_eq!(f.commits, 1);
}
#[test]
fn burst_coalesces_and_never_postpones_deadline() {
    let mut f = Fixture::new();
    f.start();
    f.request();
    let deadline = f.s.deadline();
    for _ in 0..100 {
        f.advance(50_000);
        f.request();
        assert_eq!(deadline, f.s.deadline());
    }
    f.due();
    f.submit();
    f.flip();
    assert_eq!(f.commits, 2);
    assert_eq!(f.s.deadline(), None);
}
#[test]
fn rendering_and_flip_requests_survive_snapshot() {
    let mut f = Fixture::new();
    f.s.resume();
    let id = f.s.begin();
    f.request();
    assert!(f.s.submitted(id));
    f.request();
    assert_eq!(f.s.deadline(), None);
    assert!(f.s.complete(id, None));
    f.due();
    f.submit();
    f.flip();
    assert_eq!(f.s.deadline(), None);
}
#[test]
fn immediate_completions_cannot_drive_unlimited_frames() {
    let mut f = Fixture::new();
    f.start();
    for _ in 0..1000 {
        f.s.request(Reason::Surface, false);
        assert_eq!(f.s.begin(), 0);
    }
    assert_eq!(f.commits, 1);
    f.advance(PERIOD);
    f.submit();
    f.flip();
    assert_eq!(f.commits, 2);
}
#[test]
fn paced_completions_do_not_halve_throughput() {
    let mut f = Fixture::new();
    f.s.resume();
    for _ in 0..100 {
        f.submit();
        f.s.request(Reason::Surface, false);
        f.advance(PERIOD);
        f.flip();
        assert_eq!(f.deadline(), f.now.get());
    }
    assert_eq!(f.commits, 100);
}
#[test]
fn late_wakeup_skips_missed_slots_without_burst() {
    let mut f = Fixture::new();
    f.start();
    f.request();
    f.advance(105 * MS);
    f.submit();
    f.request();
    f.flip();
    assert_eq!(f.deadline(), 110 * MS);
    assert_eq!(f.s.begin(), 0);
}
#[test]
fn frame_time_nominal_slot_not_wakeup() {
    let mut f = Fixture::new();
    f.start();
    f.request();
    f.at(f.deadline() + 3 * MS);
    f.submit();
    assert_eq!(f.s.frame_time(), 10 * MS);
    f.advance(6 * MS);
    f.flip();
    f.request();
    f.at(f.deadline() + MS);
    f.submit();
    assert_eq!(f.s.frame_time(), 20 * MS);
    f.advance(10 * SECOND);
    f.flip();
    f.request();
    f.submit();
    assert_eq!(f.s.frame_time(), f.now.get());
    f.flip();
    f.request();
    let deadline = f.deadline();
    f.at(deadline + 35 * MS);
    f.submit();
    assert_eq!(f.s.frame_time(), deadline + 30 * MS);
}
#[test]
fn two_pending_frames_render_next_slot_before_flip() {
    let mut f = Fixture::new();
    f.s.set_max_pending_frames(2);
    f.start();
    f.request();
    f.due();
    f.submit();
    let first = std::mem::take(&mut f.pending);
    f.request();
    assert_eq!(f.deadline(), f.now.get() + PERIOD);
    assert_eq!(f.s.state(), State::Scheduled);
    f.due();
    f.submit();
    let second = std::mem::take(&mut f.pending);
    assert_eq!(f.s.pending_frames(), 2);
    f.request();
    assert_eq!(f.s.state(), State::FlipPending);
    assert_eq!(f.s.deadline(), None);
    assert!(!f.s.complete(second, None));
    f.advance(4 * MS);
    assert!(f.s.complete(first, None));
    assert_eq!(f.s.pending_frames(), 1);
    assert_eq!(f.deadline(), 30 * MS);
    f.due();
    f.submit();
    f.pending = 0;
    assert!(f.s.complete(second, None));
    assert_eq!(f.s.stats().missed, 0);
}
#[test]
fn refused_pending_frame_leaves_queue_and_backs_off() {
    let mut f = Fixture::new();
    f.s.set_max_pending_frames(2);
    f.start();
    f.request();
    f.due();
    f.submit();
    let first = std::mem::take(&mut f.pending);
    f.request();
    f.due();
    f.submit();
    let second = std::mem::take(&mut f.pending);
    assert!(f.s.complete(first, None));
    f.s.failed(second);
    assert_eq!(f.s.pending_frames(), 0);
    assert_eq!(f.s.stats().failures, 1);
    assert!(!f.s.complete(second, None));
    f.request();
    assert!(f.deadline() >= f.now.get() + 50 * MS);
}
#[test]
fn lowering_limit_throttles_until_queue_drains() {
    let mut f = Fixture::new();
    f.s.set_max_pending_frames(2);
    f.start();
    f.request();
    f.due();
    f.submit();
    let first = std::mem::take(&mut f.pending);
    f.request();
    f.due();
    f.submit();
    let second = std::mem::take(&mut f.pending);
    f.s.set_max_pending_frames(1);
    f.request();
    assert_eq!(f.s.state(), State::FlipPending);
    assert!(f.s.complete(first, None));
    assert_eq!(f.s.state(), State::FlipPending);
    assert!(f.s.complete(second, None));
    assert_eq!(f.s.state(), State::Scheduled);
}
#[test]
fn shrinking_limit_cancels_already_scheduled_extra_wake_without_losing_demand() {
    let mut f = Fixture::new();
    f.s.set_max_pending_frames(2);
    f.start();
    f.request();
    f.due();
    f.submit();
    let first = std::mem::take(&mut f.pending);
    f.request();
    assert_eq!(f.s.state(), State::Scheduled);
    let previously_armed = f.deadline();
    f.s.set_max_pending_frames(1);
    assert_eq!(f.s.max_pending_frames(), 1);
    assert_eq!(f.s.pending_frames(), 1);
    assert_eq!(f.s.state(), State::FlipPending);
    assert_eq!(f.s.deadline(), None);
    f.at(previously_armed);
    assert_eq!(f.s.begin(), 0, "old wake cannot issue beyond the new limit");
    assert!(f.s.complete(first, None));
    assert_eq!(f.s.state(), State::Scheduled, "unconsumed request survives");
    f.due();
    f.submit();
    assert_eq!(f.s.pending_frames(), 1);
    assert_eq!(f.s.stats().pending_high_water, 1);
    f.flip();
    assert_eq!(f.s.state(), State::Idle);
}
#[test]
fn accepted_variable_refresh_retires_exact_frames_and_wakes_only_on_demand() {
    use lawn_compositor::render::refresh_mode::RefreshMode;
    let mut f = Fixture::new();
    f.s.set_max_pending_frames(2);
    f.s.set_adaptive_queue_depth(true);
    f.start();
    assert_eq!(f.s.refresh_mode(), RefreshMode::Fixed);
    // An acknowledged mode change cannot revoke already accepted storage.
    f.request();
    f.due();
    f.submit();
    let first = std::mem::take(&mut f.pending);
    f.request();
    f.due();
    f.submit();
    let second = std::mem::take(&mut f.pending);
    f.request();
    assert_eq!(f.s.pending_frames(), 2);
    assert!(f.s.set_refresh_mode(RefreshMode::Variable));
    assert!(!f.s.set_refresh_mode(RefreshMode::Variable));
    assert_eq!(f.s.max_pending_frames(), 1);
    assert!(!f.s.adaptive_queue_enabled());
    assert_eq!(f.s.deadline(), None);
    let before = f.s.stats().clone();
    // Old clock-generation observations retire, but cannot qualify a
    // replacement phase, draw sample or deadline/adaptive pressure.
    f.advance(37 * MS);
    f.s.drawn(first, f.now.get());
    assert!(f.s.complete(first, Some(f.now.get())));
    assert_eq!(f.s.pending_frames(), 1);
    assert_eq!(f.s.deadline(), None);
    f.advance(53 * MS);
    assert!(f.s.complete(second, Some(f.now.get())));
    assert_eq!(f.s.pending_frames(), 0);
    assert_eq!(f.s.stats().timed_draws, before.timed_draws);
    assert_eq!(f.s.deadline(), Some(f.now.get()));

    let began = f.now.get();
    f.pending = f.s.begin();
    assert_ne!(f.pending, 0);
    assert!(f.s.submitted_with_compositor_work(f.pending, true));
    assert_eq!(f.s.frame_time(), began);
    assert_eq!(f.s.sample_time(), began);
    assert_eq!(f.s.aimed_presentation_time(), None);
    f.s.drawn(f.pending, began + 9 * MS);
    f.request();
    f.request();
    assert_eq!(f.s.state(), State::FlipPending);
    assert_eq!(f.s.deadline(), None);
    f.at(began + 137 * MS);
    let stamp = began + 123 * MS;
    assert!(!f.s.compositor_deadline_pressure(f.pending, Some(stamp)));
    assert!(f.s.complete(f.pending, Some(stamp)));
    f.pending = 0;
    assert_eq!(
        f.s.deadline(),
        Some(f.now.get()),
        "demand resumes on actual retirement, not nominal slot"
    );
    assert_eq!(f.s.stats().missed, before.missed);
    assert_eq!(f.s.stats().late_demand, before.late_demand);
    assert_eq!(
        f.s.stats().adaptive_healthy_samples,
        before.adaptive_healthy_samples
    );

    // A regressive timestamp retires its own matching frame without
    // predicting another vblank or arming any idle repeat.
    f.submit();
    f.advance(51 * MS);
    assert!(f.s.complete(f.pending, Some(stamp)));
    f.pending = 0;
    f.advance(2 * SECOND);
    assert_eq!(f.s.deadline(), None);
    assert_eq!(f.s.begin(), 0);
    assert_eq!(f.s.stats().missed, before.missed);
    f.request();
    assert_eq!(f.s.deadline(), Some(f.now.get()));
    let failed = f.s.begin();
    assert_ne!(failed, 0);
    f.s.failed(failed);
    assert!(
        f.deadline() >= f.now.get() + 50 * MS,
        "source retry backoff survives variable pacing"
    );
    f.due();
    f.submit();

    // Return to the source's configured fixed depth and fresh adaptive
    // proof, but preserve the accepted old Variable frame until its flip.
    let old = std::mem::take(&mut f.pending);
    let samples = f.s.stats().timed_draws;
    f.request();
    assert!(f.s.set_refresh_mode(RefreshMode::Fixed));
    assert_eq!(f.s.refresh_mode(), RefreshMode::Fixed);
    assert_eq!(f.s.max_pending_frames(), 2);
    assert!(f.s.adaptive_queue_enabled());
    assert_eq!(f.s.pending_frames(), 1);
    f.advance(20 * MS);
    f.s.drawn(old, f.now.get());
    assert!(f.s.complete(old, Some(f.now.get())));
    assert_eq!(f.s.pending_frames(), 0);
    assert_eq!(f.s.stats().timed_draws, samples);
    assert_eq!(
        f.s.stats().adaptive_healthy_samples,
        before.adaptive_healthy_samples
    );
    // The fixed demand was armed before old storage retired. Never
    // rewind the controlled monotonic clock merely to meet that deadline.
    f.at(f.now.get().max(f.deadline()));
    f.submit();
    assert_eq!(
        f.s.aimed_presentation_time(),
        Some(f.s.frame_time() + PERIOD)
    );
    f.stamp_aimed();
    assert_eq!(f.s.deadline(), None);
}
#[test]
fn variable_callback_only_clock_is_bounded_and_visual_demand_can_preempt() {
    use lawn_compositor::render::refresh_mode::RefreshMode;
    let mut f = Fixture::new();
    f.start();
    assert!(f.s.set_refresh_mode(RefreshMode::Variable));
    f.s.request_callbacks_only(Reason::Surface);
    let callback = f.s.begin();
    assert_ne!(callback, 0);
    assert!(f.s.callbacks_only_ready(callback));
    f.s.callbacks_only_completed(callback);
    assert_eq!(f.s.deadline(), None);
    assert_eq!(f.s.pending_frames(), 0);

    // Positive callback-only look-ahead avoids even starting a new frame
    // tick until the logical refresh period, despite repeated requests.
    f.s.request_callbacks_only(Reason::Surface);
    let deadline = f.deadline();
    assert_eq!(deadline, PERIOD + K_WAKEUP_SLACK);
    for _ in 0..100 {
        f.s.request_callbacks_only(Reason::Surface);
        assert_eq!(f.deadline(), deadline);
        assert_eq!(f.s.begin(), 0);
    }
    f.at(PERIOD - 1);
    assert_eq!(f.s.begin(), 0);
    f.due();
    let callback = f.s.begin();
    assert_ne!(callback, 0);
    assert!(f.s.callbacks_only_ready(callback));
    f.s.callbacks_only_completed(callback);
    assert_eq!(f.s.deadline(), None);
    assert_eq!(f.s.pending_frames(), 0);
    assert_eq!(f.s.stats().timed_draws, 0);

    // Unknown or newly visual work can wake immediately. If the actual
    // plan is still only callbacks, retain it instead of issuing a flip
    // or acknowledging a second callback before the logical deadline.
    f.s.request_callbacks_only(Reason::Surface);
    let delayed = f.deadline();
    f.request();
    assert_eq!(f.deadline(), f.now.get());
    let callback = f.s.begin();
    assert_ne!(callback, 0);
    assert!(!f.s.callbacks_only_ready(callback));
    assert_eq!(f.deadline(), delayed);
    assert_eq!(f.s.pending_frames(), 0);

    // A true visual change can preempt that deferred callback plan now.
    f.request();
    assert_eq!(f.deadline(), f.now.get());
    let visual = f.s.begin();
    assert_ne!(visual, 0);
    assert!(f.s.submitted(visual));
    assert_eq!(f.s.pending_frames(), 1);
    assert_eq!(f.s.aimed_presentation_time(), None);
    assert!(f.s.complete(visual, None));
    assert_eq!(f.s.deadline(), None);
}

#[test]
fn adaptive_queue_requires_measured_local_presents_and_preserves_demand_on_pressure() {
    let mut f = Fixture::new();
    f.s.set_max_pending_frames(2);
    f.s.set_adaptive_queue_depth(true);
    f.establish_vblank();
    // A sibling's default/source capacity is independent of this head.
    let mut other = Fixture::new();
    other.s.set_max_pending_frames(2);
    other.s.set_adaptive_queue_depth(true);
    other.establish_vblank();
    for _ in 0..K_ADAPTIVE_QUEUE_WINDOW - 1 {
        f.draw_frame(MS, false);
        // Submitted/presented but untimed frames cannot reduce capacity.
        other.request();
        other.due();
        other.submit();
        other.stamp_aimed();
    }
    assert_eq!(f.s.max_pending_frames(), 2);
    assert_eq!(
        f.s.stats().adaptive_healthy_samples,
        (K_ADAPTIVE_QUEUE_WINDOW - 1) as u64
    );
    f.draw_frame(MS, false);
    assert_eq!(f.s.max_pending_frames(), 1);
    assert_eq!(f.s.stats().adaptive_downshifts, 1);
    assert_eq!(other.s.max_pending_frames(), 2);
    assert_eq!(other.s.stats().adaptive_healthy_samples, 0);

    f.request();
    f.due();
    let began = f.now.get();
    f.submit();
    f.request();
    assert_eq!(f.s.pending_frames(), 1);
    assert_eq!(f.s.state(), State::FlipPending);
    assert_eq!(f.s.deadline(), None);
    assert!(!f.s.complete(f.pending + 1, Some(f.now.get())));
    assert_eq!(f.s.max_pending_frames(), 1, "a stale token is not evidence");
    // Real draw overrun + later vblank: expand on this actual accepted
    // frame, preserve the queued request and never manufacture another flip.
    f.s.drawn(f.pending, began + 6 * MS);
    f.stamp_at(f.s.frame_time() + 2 * PERIOD);
    assert_eq!(f.s.max_pending_frames(), 2);
    assert_eq!(f.s.stats().adaptive_upshifts, 1);
    assert_eq!(f.s.stats().missed, 1);
    assert_eq!(f.s.pending_frames(), 0);
    assert_eq!(f.s.state(), State::Scheduled);
    f.due();
    f.submit();
    f.stamp_aimed();
    assert_eq!(
        f.s.stats().adaptive_downshifts,
        1,
        "no immediate oscillation"
    );
}

#[test]
fn adaptive_queue_expires_timing_proof_without_a_new_timer() {
    let mut f = Fixture::new();
    // No caller-established spare capacity: the experiment cannot raise it.
    f.s.set_adaptive_queue_depth(true);
    assert!(!f.s.adaptive_queue_enabled());
    assert_eq!(f.s.max_pending_frames(), 1);
    f.s.set_max_pending_frames(2);
    f.s.set_adaptive_queue_depth(true);
    f.establish_vblank();
    for _ in 0..K_ADAPTIVE_QUEUE_WINDOW {
        f.draw_frame(MS, false);
    }
    assert_eq!(f.s.max_pending_frames(), 1);
    f.advance(K_FULL_REPAINT_MEMORY + MS);
    assert_eq!(f.s.deadline(), None, "no idle policy wake");
    f.request();
    assert_eq!(f.s.max_pending_frames(), 2);
    assert_eq!(f.s.stats().adaptive_upshifts, 1);
    f.due();
    f.submit();
    f.flip(); // an unstamped completion cannot start a fresh proof window
    assert_eq!(f.s.max_pending_frames(), 2);
    f.s.suspend();
    f.s.resume();
    assert_eq!(f.s.max_pending_frames(), 2);
    f.s.set_max_pending_frames(1);
    assert!(!f.s.adaptive_queue_enabled());
}
#[test]
fn completions_past_aimed_slot_count_as_missed() {
    let mut f = Fixture::new();
    f.start();
    f.request();
    f.due();
    f.submit();
    f.advance(14 * MS);
    f.flip();
    assert_eq!(f.s.stats().missed, 0);
    f.request();
    f.due();
    f.submit();
    f.advance(16 * MS);
    f.flip();
    assert_eq!(f.s.stats().missed, 1);
}
#[test]
fn stamped_flips_lay_slots_on_vblank() {
    let mut f = Fixture::new();
    f.start();
    f.request();
    f.due();
    f.submit();
    f.stamp_at(13 * MS);
    f.at(14 * MS);
    f.request();
    let budget = f.s.draw_budget();
    assert_eq!(budget, BUDGET);
    assert_eq!(f.deadline(), 33 * MS - budget);
    f.due();
    f.submit();
    assert_eq!(f.s.frame_time(), 23 * MS);
    f.stamp_at(33 * MS);
    assert_eq!(f.s.stats().missed, 0);
    f.at(42 * MS);
    f.request();
    assert_eq!(f.deadline(), f.now.get());
    f.submit();
    assert_eq!(f.s.frame_time(), 33 * MS);
    f.stamp_at(43 * MS);
    assert_eq!(f.s.stats().missed, 0);
}
#[test]
fn wakeup_short_of_deadline_draws_in_slot() {
    let mut f = Fixture::new();
    f.establish_vblank();
    f.request();
    let deadline = f.deadline();
    f.at(deadline - K_WAKEUP_SLACK);
    assert_eq!(f.s.begin(), 0);
    f.at(deadline - K_WAKEUP_SLACK / 2);
    f.submit();
    assert_eq!(f.s.frame_time(), 20 * MS);
}
#[test]
fn early_wakeup_at_vblank_draw_point_draws_in_new_slot() {
    let mut f = Fixture::new();
    f.start();
    f.full();
    f.due();
    f.submit();
    f.s.drawn(f.pending, f.now.get() + PERIOD);
    f.stamp_aimed();
    f.full();
    let deadline = f.deadline();
    assert_eq!(deadline, f.s.frame_time() + PERIOD);
    f.at(deadline - K_WAKEUP_SLACK / 2);
    f.submit();
    assert_eq!(f.s.frame_time(), deadline);
}
#[test]
fn frames_show_draw_point() {
    let mut f = Fixture::new();
    f.establish_vblank();
    let budget = f.s.draw_budget();
    for late in [0, 3 * MS, 0] {
        f.request();
        let deadline = f.deadline();
        f.at(deadline + late);
        f.submit();
        assert_eq!(f.s.sample_time(), deadline);
        assert_eq!(f.s.sample_time(), f.s.frame_time() + PERIOD - budget);
        f.stamp_aimed();
    }
    f.request();
    f.at(f.deadline() - K_WAKEUP_SLACK / 2);
    f.submit();
    assert_eq!(f.s.sample_time(), f.s.frame_time() + PERIOD - budget);
    f.stamp_aimed();
    f.advance(SECOND + MS);
    f.request();
    f.submit();
    assert_eq!(f.s.sample_time(), f.now.get());
}
#[test]
fn late_frame_does_not_queue_frames_after_it() {
    let mut f = Fixture::new();
    f.s.set_max_pending_frames(2);
    f.establish_vblank();
    let budget = f.s.draw_budget();
    f.request();
    f.due();
    f.submit();
    f.stamp_at(30 * MS);
    assert_eq!(f.s.stats().missed, 0);
    f.at(39 * MS);
    f.request();
    f.submit();
    let late = std::mem::take(&mut f.pending);
    f.request();
    f.due();
    assert_eq!(f.s.begin(), 0);
    assert_eq!(f.s.state(), State::FlipPending);
    f.at(50 * MS);
    assert!(f.s.complete(late, Some(50 * MS)));
    assert_eq!(f.s.stats().missed, 0);
    assert_eq!(f.s.stats().late_demand, 1);
    assert_eq!(f.s.draw_budget(), budget);
    assert_eq!(f.deadline(), 60 * MS - budget);
    f.due();
    f.submit();
    f.stamp_at(60 * MS);
    assert_eq!(f.s.stats().missed, 0);
    assert_eq!(f.s.stats().late_demand, 1);
}
#[test]
fn full_repaint_from_idle_past_draw_point_begins_at_next_one() {
    let mut f = Fixture::new();
    f.start();
    f.full();
    f.due();
    f.submit();
    f.s.drawn(f.pending, f.now.get() + 6 * MS);
    f.stamp_aimed();
    let slot = f.now.get() + SECOND;
    let budget = 6 * MS + K_LATCH_MARGIN;
    f.at(slot + 5 * MS);
    f.full();
    assert_eq!(f.deadline(), slot + 20 * MS - budget);
    f.due();
    f.submit();
    assert_eq!(f.s.frame_time(), slot + 10 * MS);
    assert_eq!(f.s.sample_time(), slot + 20 * MS - budget);
    f.stamp_aimed();
    f.advance(SECOND + 5 * MS);
    f.request();
    assert_eq!(f.deadline(), f.now.get());
    f.full();
    assert_eq!(f.deadline(), f.now.get() + 15 * MS - budget);
}
#[test]
fn full_repaint_after_cheap_frames_remembers_last_expensive_frame() {
    let mut f = Fixture::new();
    f.start();
    f.draw_frame(MS, false);
    f.draw_frame(6 * MS, true);
    let full = 6 * MS + K_LATCH_MARGIN;
    assert_eq!(f.s.full_repaint_draw_time(), 6 * MS);
    for _ in 0..K_DRAW_TIME_WINDOW + 200 {
        f.draw_frame(MS, false);
    }
    assert_eq!(f.s.draw_budget(), BUDGET);
    f.request();
    assert_eq!(f.deadline(), f.s.frame_time() + 20 * MS - BUDGET);
    f.draw_frame(MS, false);
    f.full();
    assert_eq!(f.deadline(), f.s.frame_time() + 20 * MS - full);
    f.due();
    f.submit();
    f.s.drawn(f.pending, f.now.get() + 6 * MS);
    f.stamp_aimed();
    assert_eq!(f.s.stats().missed, 0);
    assert_eq!(f.s.draw_budget(), full);
    f.advance(K_FULL_REPAINT_MEMORY + SECOND);
    assert_eq!(f.s.full_repaint_draw_time(), 0);
}
#[test]
fn frames_slower_than_third_refresh_begin_in_time_then_budget_ages_out() {
    let mut f = Fixture::new();
    f.start();
    f.draw_frame(MS, false);
    assert_eq!(f.s.draw_budget(), BUDGET);
    f.draw_frame(5 * MS, false);
    let budget = 5 * MS + K_LATCH_MARGIN;
    assert_eq!(f.s.draw_budget(), budget);
    f.request();
    assert_eq!(f.deadline(), f.s.frame_time() + 20 * MS - budget);
    for _ in 0..K_DRAW_TIME_WINDOW - 1 {
        f.draw_frame(MS, false);
    }
    assert_eq!(f.s.draw_budget(), budget);
    f.draw_frame(MS, false);
    assert_eq!(f.s.draw_budget(), BUDGET);
    assert_eq!(f.s.stats().missed, 0);
}
#[test]
fn late_stamped_flips_move_draw_earlier_then_win_time_back() {
    let mut f = Fixture::new();
    f.establish_vblank();
    for _ in 0..2 {
        f.request();
        f.due();
        f.submit();
        f.stamp_at(f.s.frame_time() + 20 * MS);
    }
    assert_eq!(f.s.stats().missed, 2);
    assert_eq!(f.s.draw_budget(), PERIOD);
    f.request();
    assert_eq!(f.deadline(), f.now.get());
    f.submit();
    f.stamp_aimed();
    f.request();
    assert_eq!(f.deadline(), f.now.get() + PERIOD / 30);
    for _ in 0..20 {
        f.due();
        f.submit();
        f.stamp_aimed();
        f.request();
    }
    assert_eq!(f.s.stats().missed, 2);
    assert_eq!(f.s.draw_budget(), BUDGET);
    f.s.suspend();
    f.s.resume();
    assert_eq!(f.deadline(), f.now.get());
}
#[test]
fn overrun_draw_time_does_not_double_budget() {
    let mut f = Fixture::new();
    f.start();
    f.request();
    f.due();
    f.submit();
    f.stamp_aimed();
    f.request();
    f.due();
    let began = f.now.get();
    f.submit();
    f.s.drawn(f.pending, began + 5 * MS);
    f.stamp_at(f.s.frame_time() + 20 * MS);
    assert_eq!(f.s.stats().missed, 1);
    assert_eq!(f.s.draw_budget(), 5 * MS + K_LATCH_MARGIN);
    f.request();
    f.due();
    let began = f.now.get();
    f.submit();
    f.s.drawn(f.pending, began + MS);
    f.stamp_at(f.s.frame_time() + 20 * MS);
    assert_eq!(f.s.stats().missed, 2);
    assert_eq!(f.s.draw_budget(), PERIOD);
}
#[test]
fn frames_after_late_flip_land_on_own_vblanks() {
    let mut f = Fixture::new();
    f.s.set_max_pending_frames(2);
    f.establish_vblank();
    for _ in 0..2 {
        f.request();
        f.due();
        f.submit();
        f.stamp_at(f.s.frame_time() + 20 * MS);
    }
    assert_eq!(f.s.stats().missed, 2);
    assert_eq!(f.s.draw_budget(), PERIOD);
    f.request();
    f.due();
    let late = f.s.begin();
    assert!(f.s.submitted(late));
    let mut vblank = f.s.frame_time() + 20 * MS;
    f.request();
    f.at(f.deadline() + MS);
    assert_eq!(f.s.begin(), 0);
    f.at(vblank);
    assert!(f.s.complete(late, Some(vblank)));
    for _ in 0..50 {
        f.due();
        assert!(f.now.get() < vblank + PERIOD);
        f.submit();
        vblank = f.s.frame_time() + PERIOD;
        f.stamp_at(vblank);
        f.request();
    }
    assert_eq!(f.s.stats().missed, 3);
    assert!(f.s.draw_budget() < PERIOD);
}
#[test]
fn failure_retains_work_and_exponential_backoff() {
    let mut f = Fixture::new();
    f.s.resume();
    let id = f.s.begin();
    f.s.failed(id);
    assert!(f.deadline() >= f.now.get() + 50 * MS);
    for _ in 0..100 {
        f.request();
    }
    assert!(f.deadline() >= f.now.get() + 50 * MS);
    f.due();
    let id = f.s.begin();
    f.s.failed(id);
    assert!(f.deadline() >= f.now.get() + 100 * MS);
    f.due();
    f.submit();
    f.flip();
    assert_eq!(f.s.deadline(), None);
}
#[test]
fn skipped_frame_answers_demand_keeps_cadence() {
    let mut f = Fixture::new();
    f.start();
    f.request();
    f.due();
    let frame = f.s.begin();
    assert_ne!(frame, 0);
    f.s.skipped(frame);
    assert_eq!(f.s.state(), State::Idle);
    assert_eq!(f.s.deadline(), None);
    assert_eq!(f.s.pending_frames(), 0);
    assert_eq!(f.s.stats().skips, 1);
    assert_eq!(f.s.stats().failures, 0);
    f.request();
    f.due();
    let frame = f.s.begin();
    f.request();
    f.s.skipped(frame);
    assert_eq!(f.deadline(), f.now.get() + PERIOD);
    f.due();
    f.submit();
    f.flip();
    assert_eq!(f.s.deadline(), None);
}
#[test]
fn suspend_cancels_wakeup_old_completion_cannot_complete_new() {
    let mut f = Fixture::new();
    f.s.resume();
    f.submit();
    let old = std::mem::take(&mut f.pending);
    f.s.suspend();
    f.request();
    assert_eq!(f.s.deadline(), None);
    assert!(!f.s.complete(old, None));
    f.advance(SECOND);
    f.s.resume();
    f.submit();
    assert!(!f.s.complete(old, None));
    assert_eq!(f.s.state(), State::FlipPending);
    f.flip();
    assert!(!f.s.complete(old, None));
}
#[test]
fn suspension_during_render_does_not_consume_resume_work() {
    let mut f = Fixture::new();
    f.s.resume();
    let old = f.s.begin();
    f.request();
    f.s.suspend();
    assert!(!f.s.submitted(old));
    f.s.failed(old);
    assert_eq!(f.s.state(), State::Suspended);
    f.s.resume();
    f.submit();
    f.flip();
    assert_eq!(f.s.deadline(), None);
}
#[test]
fn actual_native_clock_matches_monotonic_and_invalid_period_rejected() {
    assert!(OutputScheduler::new(0, || 0).is_err());
    let first = monotonic_now();
    let next = monotonic_now();
    assert!(next >= first);
    let mut s = OutputScheduler::with_native_clock(PERIOD).unwrap();
    s.resume();
    assert!(s.deadline().unwrap() >= first);
    assert!(!s.set_period(0));
    assert_eq!(s.period(), PERIOD);
}

#[test]
fn boost_pressure_requires_measured_punctual_compositor_deadline_miss() {
    fn proposed(compositor: bool, measured: bool, late: bool, actual_miss: bool) -> bool {
        let mut f = Fixture::new();
        f.establish_vblank();
        f.request();
        f.due();
        if late {
            f.advance(2 * MS);
        }
        let frame = f.s.begin();
        assert_ne!(frame, 0);
        assert!(f.s.submitted_with_compositor_work(frame, compositor));
        let aimed = f.s.frame_time() + PERIOD;
        f.at(if actual_miss { aimed + PERIOD } else { aimed });
        if measured {
            let end = if actual_miss {
                aimed + PERIOD / 4
            } else {
                aimed - MS
            };
            f.s.drawn(frame, end);
        }
        assert!(!f.s.compositor_deadline_pressure(frame.wrapping_add(1), Some(f.now.get())));
        assert!(!f.s.compositor_deadline_pressure(frame, None));
        let pressure = f.s.compositor_deadline_pressure(frame, Some(f.now.get()));
        assert!(f.s.complete(frame, Some(f.now.get())));
        assert!(!f.s.compositor_deadline_pressure(frame, Some(f.now.get())));
        pressure
    }
    assert!(proposed(true, true, false, true));
    assert!(!proposed(false, true, false, true));
    assert!(!proposed(true, false, false, true));
    assert!(!proposed(true, true, true, true));
    assert!(!proposed(true, true, false, false));
}
