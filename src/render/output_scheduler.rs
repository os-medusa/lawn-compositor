// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original render/output_scheduler.{h,cpp}. Integer nanoseconds are the
//! exact Linux steady_clock duration and CLOCK_MONOTONIC epoch, including
//! signed arithmetic for early wakeups and slot division.
use super::refresh_mode::RefreshMode;
use std::collections::VecDeque;
#[path = "frame_timing.rs"]
mod frame_timing;
use frame_timing::{CostMode, CostShadow, ShadowPending, ShadowPrediction};
pub use frame_timing::{
    DrawObservation, DrawRoute, DrawTimeSource, ShadowCostClass, ShadowCostSample, ShadowCostStats,
};
pub type Time = i64;
pub type Duration = i64;
pub const MILLISECOND: Duration = 1_000_000;
pub const SECOND: Duration = 1_000_000_000;
pub const K_WAKEUP_SLACK: Duration = MILLISECOND;
pub const K_LATCH_MARGIN: Duration = 2 * MILLISECOND;
pub const K_DRAW_TIME_WINDOW: usize = 60;
pub const K_FULL_REPAINT_MEMORY: Duration = 10 * SECOND;
/// Downshift only after a full source draw-history window of independently
/// confirmed, inexpensive presents. Upward transitions are immediate.
pub const K_ADAPTIVE_QUEUE_WINDOW: usize = K_DRAW_TIME_WINDOW;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Scheduled,
    Rendering,
    FlipPending,
    Suspended,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Reason {
    Startup,
    Resume,
    Scene,
    Surface,
    Decoration,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WakeHint {
    Unknown,
    CallbacksOnly,
    VisualOnly,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub requests: u64,
    pub coalesced: u64,
    pub failures: u64,
    pub stale_completions: u64,
    pub skips: u64,
    pub missed: u64,
    pub late_demand: u64,
    /// Fixed frames with a known aim and qualified presentation clock.
    pub fixed_measured_presents: u64,
    pub fixed_measured_misses: u64,
    pub fixed_measured_late_demand: u64,
    pub fixed_unobservable_presents: u64,
    /// Late completion processing without a qualified presentation stamp;
    /// not evidence the monitor missed a slot.
    pub fixed_completion_late_without_stamp: u64,
    pub reasons: [u64; 5],
    /// Actual accepted scheduling depth, including already queued work.
    pub pending_high_water: usize,
    /// Accepted timing observations, not a claim of GPU power or KMS count.
    pub timed_draws: u64,
    /// Confirmed cheap presents admitted by the opt-in queue policy.
    pub adaptive_healthy_samples: u64,
    pub adaptive_downshifts: u64,
    pub adaptive_upshifts: u64,
    /// A selected earlier-only budget survived to a matching scheduler
    /// attempt. It does not assert that the fresh plan rendered or presented.
    pub earlier_budget_frames: u64,
}
#[derive(Default)]
struct AdaptiveQueue {
    healthy: usize,
    last_sample: Option<Time>,
}
#[derive(Clone, Copy)]
struct EarlierWake {
    slot: Time,
    budget: Duration,
}
#[derive(Clone, Copy)]
struct Pending {
    frame: u64,
    aimed: Time,
    queued: bool,
    began: Time,
    punctual: bool,
    full_repaint: bool,
    budget: Duration,
    period: Duration,
    timing_epoch: u64,
    known_vblank: bool,
    compositor_work: bool,
    took: Option<Duration>,
    shadow: Option<ShadowPending>,
}

#[derive(Clone, Copy)]
enum LandedTime {
    Measured(Time),
    CompletionFallback(Time),
}
impl LandedTime {
    fn time(self) -> Time {
        match self {
            Self::Measured(time) | Self::CompletionFallback(time) => time,
        }
    }
}
pub fn monotonic_now() -> Time {
    let stamp = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    stamp
        .tv_sec
        .saturating_mul(SECOND)
        .saturating_add(stamp.tv_nsec)
}

pub struct OutputScheduler {
    period: Duration,
    refresh_mode: RefreshMode,
    now: Box<dyn Fn() -> Time>,
    state: State,
    next: Time,
    // No hardware flip paces a callback-only VRR frame. Keep its logical
    // callback clock separate from real presentation/backoff deadlines.
    last_callbacks_at: Option<Time>,
    callback_wait: Option<Time>,
    deadline: Time,
    frame_time: Time,
    sample_time: Time,
    began: Time,
    vblank: Option<Time>,
    punctual: bool,
    frame_budget: Duration,
    frame_period: Duration,
    frame_refresh_mode: RefreshMode,
    frame_timing_epoch: u64,
    frame_known_vblank: bool,
    timing_epoch: u64,
    late_budget: Duration,
    drawn_budget: Duration,
    draw_times: VecDeque<Duration>,
    full_draw_times: VecDeque<(Time, Duration)>,
    full_demand: bool,
    full_frame: bool,
    requested: u64,
    consumed: u64,
    snapshot: u64,
    serial: u64,
    frame: u64,
    pending: VecDeque<Pending>,
    landed: Option<LandedTime>,
    fixed_pending_limit: usize,
    max_pending: usize,
    adaptive_queue: Option<AdaptiveQueue>,
    cost_shadow: Option<Box<CostShadow>>,
    frame_prediction: Option<ShadowPrediction>,
    earlier_wake: Option<EarlierWake>,
    failures: u32,
    stats: Stats,
}
impl OutputScheduler {
    pub fn new(period: Duration, now: impl Fn() -> Time + 'static) -> Result<Self, &'static str> {
        if period <= 0 {
            return Err("nonpositive output period");
        }
        Ok(Self {
            period,
            refresh_mode: RefreshMode::Fixed,
            now: Box::new(now),
            state: State::Suspended,
            next: 0,
            last_callbacks_at: None,
            callback_wait: None,
            deadline: 0,
            frame_time: 0,
            sample_time: 0,
            began: 0,
            vblank: None,
            punctual: true,
            frame_budget: 0,
            frame_period: period,
            frame_refresh_mode: RefreshMode::Fixed,
            frame_timing_epoch: 0,
            frame_known_vblank: false,
            timing_epoch: 0,
            late_budget: period / 3,
            drawn_budget: period / 3,
            draw_times: VecDeque::new(),
            full_draw_times: VecDeque::new(),
            full_demand: false,
            full_frame: false,
            requested: 0,
            consumed: 0,
            snapshot: 0,
            serial: 0,
            frame: 0,
            pending: VecDeque::new(),
            landed: None,
            fixed_pending_limit: 1,
            max_pending: 1,
            adaptive_queue: None,
            cost_shadow: None,
            frame_prediction: None,
            earlier_wake: None,
            failures: 0,
            stats: Stats::default(),
        })
    }
    pub fn with_native_clock(period: Duration) -> Result<Self, &'static str> {
        Self::new(period, monotonic_now)
    }
    pub fn period(&self) -> Duration {
        self.period
    }
    pub fn state(&self) -> State {
        self.state
    }
    pub fn refresh_mode(&self) -> RefreshMode {
        self.refresh_mode
    }
    /// Only the acknowledged native route may select Variable. The
    /// scheduler cannot infer that capability from a requested property
    /// or from one fast/slow flip. Preserve accepted storage and demand
    /// while invalidating all old timing evidence.
    pub fn set_refresh_mode(&mut self, mode: RefreshMode) -> bool {
        if mode == self.refresh_mode {
            return false;
        }
        // Fixed adaptive admission is dormant in Variable mode, not a
        // second queue or a preserved low-depth proof.
        let adaptive = self.adaptive_queue.take().is_some();
        self.refresh_mode = mode;
        self.invalidate_timing();
        self.adaptive_queue = adaptive.then(AdaptiveQueue::default);
        self.next = (self.now)();
        if self.state == State::Scheduled {
            self.state = State::Idle;
        }
        self.apply_pending_limit(self.fixed_pending_limit);
        true
    }
    pub fn stats(&self) -> &Stats {
        &self.stats
    }
    /// Opt-in comparison only; never consumes a demand or changes pacing,
    /// buffer depth, or PEAK pressure. Do not reuse previously armed samples
    /// across enable/disable even if their clock epoch is unchanged.
    pub fn set_cost_shadow(&mut self, enabled: bool) {
        if enabled == self.cost_shadow.is_some() {
            return;
        }
        self.set_cost_mode(enabled.then_some(CostMode::Observe));
    }
    /// A separate opt-in to conservative earlier wakeups. Observation alone
    /// cannot select an actual budget. Disabling preserves inspection.
    pub fn set_cost_augmentation(&mut self, enabled: bool) {
        self.set_cost_mode(if enabled {
            Some(CostMode::EarlierOnly)
        } else {
            self.cost_shadow.as_ref().map(|_| CostMode::Observe)
        });
    }
    fn set_cost_mode(&mut self, mode: Option<CostMode>) {
        if self.cost_shadow.as_ref().map(|shadow| shadow.mode) == mode {
            return;
        }
        self.cost_shadow = mode.map(|mode| {
            let mut shadow = Box::new(CostShadow::default());
            shadow.mode = mode;
            shadow
        });
        self.frame_prediction = None;
        // An earlier already armed deadline remains a scheduling promise.
        // Changing the mode can stop future selections, not delay this wake.
        for pending in &mut self.pending {
            pending.shadow = None;
        }
    }
    pub fn cost_shadow_stats(&self) -> Option<&ShadowCostStats> {
        self.cost_shadow.as_ref().map(|shadow| &shadow.stats)
    }
    pub fn cost_shadow_samples(&self) -> impl DoubleEndedIterator<Item = &ShadowCostSample> {
        self.cost_shadow
            .iter()
            .flat_map(|shadow| shadow.samples.iter())
    }
    pub fn timing_stats_suffix(&self) -> String {
        let s = self.stats();
        let mut line = format!(
            " fixed-measured-presents {} fixed-measured-misses {} fixed-measured-late-demand {} fixed-unobservable-presents {} fixed-completion-late-without-stamp {} shadow-enabled {}",
            s.fixed_measured_presents,
            s.fixed_measured_misses,
            s.fixed_measured_late_demand,
            s.fixed_unobservable_presents,
            s.fixed_completion_late_without_stamp,
            u8::from(self.cost_shadow.is_some()),
        );
        if let Some(shadow) = &self.cost_shadow {
            shadow.format_stats(&mut line);
        }
        use std::fmt::Write;
        let _ = write!(
            line,
            " earlier-budget-enabled {} earlier-budget-frames {}",
            u8::from(
                self.cost_shadow
                    .as_ref()
                    .is_some_and(|shadow| shadow.mode == CostMode::EarlierOnly)
            ),
            s.earlier_budget_frames
        );
        line
    }
    pub fn frame_time(&self) -> Time {
        self.frame_time
    }
    /// A known fixed-mode aim, not a predicted VRR scanout time. Native
    /// draw notifications use None to defer capture to the real flip.
    pub fn aimed_presentation_time(&self) -> Option<Time> {
        (self.serial != 0
            && self.frame_timing_epoch == self.timing_epoch
            && self.frame_refresh_mode == RefreshMode::Fixed)
            .then(|| self.frame_time.saturating_add(self.frame_period))
    }
    pub fn sample_time(&self) -> Time {
        self.sample_time
    }
    pub fn pending_frames(&self) -> usize {
        self.pending.len()
    }
    pub fn max_pending_frames(&self) -> usize {
        self.max_pending
    }
    pub fn adaptive_queue_enabled(&self) -> bool {
        self.refresh_mode == RefreshMode::Fixed && self.adaptive_queue.is_some()
    }
    pub fn draw_budget(&self) -> Duration {
        self.late_budget.max(self.drawn_budget)
    }
    pub fn slowest_draw_time(&self) -> Duration {
        self.draw_times.iter().copied().max().unwrap_or(0)
    }
    pub fn set_period(&mut self, period: Duration) -> bool {
        if period <= 0 {
            return false;
        }
        self.period = period;
        // Even the same nominal rate can denote a new clock/route.
        self.invalidate_timing();
        if self.state == State::Scheduled {
            self.state = State::Idle;
            self.settle();
        }
        true
    }
    fn invalidate_timing(&mut self) {
        self.timing_epoch = self
            .timing_epoch
            .checked_add(1)
            .expect("output timing epoch exhaustion");
        self.vblank = None;
        self.landed = None;
        self.last_callbacks_at = None;
        self.callback_wait = None;
        self.draw_times.clear();
        self.full_draw_times.clear();
        self.frame_prediction = None;
        self.earlier_wake = None;
        if let Some(shadow) = &mut self.cost_shadow {
            shadow.invalidate();
        }
        self.drawn_budget = self.period / 3;
        self.late_budget = self.period / 3;
        self.reset_adaptive_queue();
    }
    fn draw_point(&self, slot: Time) -> Time {
        if self.vblank.is_some() {
            slot + (self.period - self.budget())
        } else {
            slot
        }
    }
    fn budget(&self) -> Duration {
        if !self.full_demand {
            return self.draw_budget();
        }
        let slowest = self.full_repaint_draw_time();
        if slowest == 0 {
            return self.draw_budget();
        }
        self.draw_budget()
            .max((slowest + K_LATCH_MARGIN).clamp(self.period / 3, self.period))
    }
    pub fn full_repaint_draw_time(&self) -> Duration {
        let now = (self.now)();
        self.full_draw_times
            .iter()
            .filter(|(done, _)| done + K_FULL_REPAINT_MEMORY >= now)
            .map(|(_, took)| *took)
            .max()
            .unwrap_or(0)
    }
    fn slot_at(&self, time: Time) -> Time {
        let vblank = self.vblank.expect("slot requires a vblank timestamp");
        vblank + (time - vblank).div_euclid(self.period) * self.period
    }
    pub fn request(&mut self, reason: Reason, full_repaint: bool) {
        self.request_with_hint(reason, full_repaint, WakeHint::Unknown);
    }

    /// Positive output-local look-ahead; this is only a scheduling hint.
    /// An unknown or visual request can preempt the wait, and the fresh
    /// frame plan is always authoritative.
    pub fn request_callbacks_only(&mut self, reason: Reason) {
        self.request_with_hint(reason, false, WakeHint::CallbacksOnly);
    }
    /// Positive output-local scene-only demand, not a negative callback test.
    pub fn request_visual_only(&mut self, reason: Reason) {
        self.request_with_hint(reason, false, WakeHint::VisualOnly);
    }

    fn callback_deadline(&self) -> Option<Time> {
        if self.refresh_mode != RefreshMode::Variable {
            return None;
        }
        let due = self.last_callbacks_at?.saturating_add(self.period);
        // Compensate the normal early wakeup tolerance: unlike a draw
        // aimed at vblank, these callbacks must not run before their
        // nominal period, even when the millisecond timer fires early.
        ((self.now)() < due).then(|| due.saturating_add(K_WAKEUP_SLACK))
    }

    fn request_with_hint(&mut self, reason: Reason, full_repaint: bool, hint: WakeHint) {
        let fresh_visual = hint == WakeHint::VisualOnly
            && self
                .cost_shadow
                .as_ref()
                .is_some_and(|shadow| shadow.mode == CostMode::EarlierOnly)
            && self.state == State::Idle
            && self.requested == self.consumed
            && !matches!(reason, Reason::Startup | Reason::Resume);
        let upgraded_earlier_wake =
            if full_repaint && !self.full_demand && self.state == State::Scheduled {
                self.earlier_wake
            } else {
                None
            };
        if hint != WakeHint::CallbacksOnly
            || full_repaint
            || matches!(reason, Reason::Startup | Reason::Resume)
        {
            if self.callback_wait.take().is_some() && self.state == State::Scheduled {
                self.state = State::Idle;
            }
        } else if self.state == State::Idle && self.requested == self.consumed {
            // Do not postpone an already scheduled unknown/visual request
            // just because another callback hint arrived.
            self.callback_wait = self.callback_deadline();
        }
        self.stats.requests += 1;
        self.stats.reasons[reason as usize] += 1;
        if self.requested != self.consumed {
            self.stats.coalesced += 1;
        }
        self.requested += 1;
        if full_repaint && !self.full_demand && self.state == State::Scheduled {
            self.state = State::Idle;
        }
        self.full_demand |= full_repaint;
        if self.refresh_mode == RefreshMode::Fixed
            && let Some(policy) = &self.adaptive_queue
        {
            let stale = policy
                .last_sample
                .is_some_and(|stamp| (self.now)().saturating_sub(stamp) > K_FULL_REPAINT_MEMORY);
            // Use the source's measured budget (including known full
            // repaint cost). Never delay a newly expensive request merely
            // to collect more evidence at one pending frame.
            if matches!(reason, Reason::Startup | Reason::Resume)
                || stale
                || self.budget() > self.period / 2
            {
                self.reset_adaptive_queue();
            }
        }
        self.schedule();
        if fresh_visual || upgraded_earlier_wake.is_some() {
            self.maybe_earlier_wake(fresh_visual, upgraded_earlier_wake);
        }
    }
    fn schedule(&mut self) {
        if self.state != State::Idle || self.requested == self.consumed {
            return;
        }
        self.earlier_wake = None;
        let now = (self.now)();
        if self.refresh_mode == RefreshMode::Variable {
            // The accepted hardware state owns its actual cadence/range.
            // Demand may draw immediately after retirement; next also
            // preserves the source's existing failure retry backoff.
            self.deadline = now.max(self.next).max(self.callback_wait.unwrap_or(now));
            self.state = State::Scheduled;
            return;
        }
        self.deadline = now.max(self.draw_point(self.next));
        if self.vblank.is_some()
            && self.full_demand
            && self.next < self.slot_at(now)
            && now > self.draw_point(self.slot_at(now)) + K_WAKEUP_SLACK
        {
            self.deadline = self.draw_point(self.slot_at(now) + self.period);
        }
        self.state = State::Scheduled;
    }
    fn maybe_earlier_wake(&mut self, fresh_visual: bool, previous: Option<EarlierWake>) {
        let now = (self.now)();
        if self.state != State::Scheduled
            || self.refresh_mode != RefreshMode::Fixed
            || self.vblank.is_none()
            || self.next < self.slot_at(now)
            || !self.pending.is_empty()
            || self.failures != 0
        {
            return;
        }
        let baseline = self.budget();
        let budget = if let Some(previous) = previous.filter(|wake| wake.slot == self.next) {
            // Coalescing a full request can enlarge the legacy budget, but
            // must not postpone an already earlier wake for the same slot.
            previous.budget
        } else if fresh_visual && !self.full_demand {
            let Some(budget) = self
                .cost_shadow
                .as_ref()
                .and_then(|shadow| shadow.earlier_budget(now, self.period, baseline))
            else {
                return;
            };
            budget
        } else {
            return;
        };
        let deadline = now.max(self.next + (self.period - budget));
        if budget > baseline && deadline < self.deadline {
            self.deadline = deadline;
            self.earlier_wake = Some(EarlierWake {
                slot: self.next,
                budget,
            });
        }
    }
    fn settle(&mut self) {
        if !matches!(self.state, State::Idle | State::FlipPending) {
            return;
        }
        self.state = if self.pending.len() >= self.max_pending {
            State::FlipPending
        } else {
            State::Idle
        };
        self.schedule();
    }
    pub fn set_max_pending_frames(&mut self, count: usize) {
        // A caller explicitly selecting a fixed bound owns that decision.
        // The opt-in policy only controls a positively available bound of 2.
        self.adaptive_queue = None;
        self.fixed_pending_limit = count.max(1);
        self.apply_pending_limit(self.fixed_pending_limit);
    }
    fn apply_pending_limit(&mut self, count: usize) {
        self.max_pending = if self.refresh_mode == RefreshMode::Variable {
            1
        } else {
            count.max(1)
        };
        // A previously armed wake can be waiting with one accepted frame
        // when a 2->1 policy change occurs. Do not start another frame above
        // the new bound, or discard any already submitted storage.
        if self.state == State::Scheduled && self.pending.len() >= self.max_pending {
            self.state = State::FlipPending;
            self.earlier_wake = None;
        }
        self.settle();
    }
    /// The native output must already support the source's two accepted
    /// pending frames. Do not raise an owner's fixed capacity or change
    /// the non-opt-in scheduler. Unknown timing retains the original bound.
    pub fn set_adaptive_queue_depth(&mut self, enabled: bool) {
        if enabled {
            if self.adaptive_queue.is_none() && self.fixed_pending_limit == 2 {
                self.adaptive_queue = Some(AdaptiveQueue::default());
            }
        } else if self.adaptive_queue.is_some() {
            self.reset_adaptive_queue();
            self.adaptive_queue = None;
        }
    }
    fn reset_adaptive_queue(&mut self) {
        if let Some(policy) = &mut self.adaptive_queue {
            *policy = AdaptiveQueue::default();
            if self.refresh_mode == RefreshMode::Fixed && self.max_pending == 1 {
                self.stats.adaptive_upshifts = self.stats.adaptive_upshifts.saturating_add(1);
                self.apply_pending_limit(2);
            }
        }
    }
    fn observe_adaptive_present(&mut self, healthy_stamp: Option<Time>) {
        if !self.adaptive_queue_enabled() {
            return;
        }
        let Some(stamp) = healthy_stamp.filter(|_| self.budget() <= self.period / 2) else {
            self.reset_adaptive_queue();
            return;
        };
        let policy = self.adaptive_queue.as_mut().expect("policy enabled");
        if policy
            .last_sample
            .is_some_and(|last| stamp.saturating_sub(last) > K_FULL_REPAINT_MEMORY)
        {
            policy.healthy = 0;
        }
        policy.last_sample = Some(stamp);
        policy.healthy = (policy.healthy + 1).min(K_ADAPTIVE_QUEUE_WINDOW);
        self.stats.adaptive_healthy_samples = self.stats.adaptive_healthy_samples.saturating_add(1);
        if policy.healthy == K_ADAPTIVE_QUEUE_WINDOW && self.max_pending == 2 {
            self.stats.adaptive_downshifts = self.stats.adaptive_downshifts.saturating_add(1);
            self.apply_pending_limit(1);
        }
    }
    pub fn resume(&mut self) {
        if self.state != State::Suspended {
            return;
        }
        self.next = (self.now)();
        self.failures = 0;
        self.state = State::Idle;
        self.request(
            if self.serial != 0 {
                Reason::Resume
            } else {
                Reason::Startup
            },
            false,
        );
    }
    pub fn suspend(&mut self) {
        self.state = State::Suspended;
        self.frame = 0;
        self.pending.clear();
        self.full_demand = false;
        self.full_frame = false;
        self.invalidate_timing();
    }
    pub fn deadline(&self) -> Option<Time> {
        (self.state == State::Scheduled).then_some(self.deadline)
    }
    fn behind_pending_frame(&self, now: Time) -> bool {
        if self.refresh_mode == RefreshMode::Variable {
            return !self.pending.is_empty();
        }
        self.vblank.is_some()
            && self
                .pending
                .back()
                .is_some_and(|p| p.aimed <= now || p.aimed > self.slot_at(now) + self.period / 2)
    }
    pub fn begin(&mut self) -> u64 {
        let now = (self.now)();
        if self.state != State::Scheduled || now + K_WAKEUP_SLACK <= self.deadline {
            return 0;
        }
        if self.behind_pending_frame(now) {
            self.state = State::FlipPending;
            return 0;
        }
        self.snapshot = self.requested;
        self.callback_wait = None;
        self.began = now;
        self.serial += 1;
        self.frame = self.serial;
        self.state = State::Rendering;
        self.frame_refresh_mode = self.refresh_mode;
        let mut augmented_budget = None;
        let earlier_wake = self.earlier_wake.take();
        if self.refresh_mode == RefreshMode::Variable {
            // No fabricated nominal slots: tick the scene on the actual
            // draw clock, and let the matching flip govern further work.
            self.frame_time = now;
            self.sample_time = now;
            self.punctual = false;
            self.next = now;
        } else {
            self.frame_time = if self.vblank.is_some() {
                self.slot_at(now.max(self.deadline))
            } else {
                self.deadline + ((now - self.deadline) / self.period) * self.period
            };
            if let Some(wake) = earlier_wake
                .filter(|wake| wake.slot == self.frame_time && wake.budget > self.budget())
            {
                let draw_point = self.frame_time + (self.period - wake.budget);
                self.sample_time = draw_point.min(now.max(self.deadline));
                self.punctual = now <= draw_point + K_WAKEUP_SLACK;
                augmented_budget = Some(wake.budget);
                self.stats.earlier_budget_frames =
                    self.stats.earlier_budget_frames.saturating_add(1);
            } else {
                self.sample_time = self.draw_point(self.frame_time).min(now.max(self.deadline));
                self.punctual = self.vblank.is_none()
                    || now <= self.draw_point(self.frame_time) + K_WAKEUP_SLACK;
            }
            self.next = self.frame_time + self.period;
        }
        let baseline_budget = self.budget();
        self.frame_budget = baseline_budget.max(augmented_budget.unwrap_or(0));
        self.frame_period = self.period;
        self.frame_timing_epoch = self.timing_epoch;
        self.frame_known_vblank = self.refresh_mode == RefreshMode::Fixed && self.vblank.is_some();
        self.full_frame = self.full_demand;
        self.full_demand = false;
        self.frame_prediction = self
            .cost_shadow
            .as_ref()
            .filter(|_| self.frame_known_vblank)
            .map(|shadow| shadow.predict(self.full_frame, now, self.frame_period, baseline_budget));
        self.frame
    }
    pub fn submitted(&mut self, frame: u64) -> bool {
        self.submitted_with_compositor_work(frame, false)
    }
    /// The output driver selects actual compositor-owned work. Frame identity
    /// survives submission/queueing; a late completion cannot borrow a tag
    /// from a newer scene or client frame.
    pub fn submitted_with_compositor_work(&mut self, frame: u64, compositor_work: bool) -> bool {
        if frame == 0 || frame != self.frame || self.state != State::Rendering {
            return false;
        }
        self.consumed = self.snapshot;
        self.pending.push_back(Pending {
            frame,
            aimed: self.aimed_presentation_time().unwrap_or(self.frame_time),
            queued: !self.pending.is_empty(),
            began: self.began,
            punctual: self.punctual,
            full_repaint: self.full_frame,
            budget: self.frame_budget,
            period: self.frame_period,
            timing_epoch: self.frame_timing_epoch,
            known_vblank: self.frame_known_vblank,
            compositor_work,
            took: None,
            shadow: self
                .frame_prediction
                .take()
                .map(|prediction| ShadowPending {
                    prediction,
                    draw: None,
                }),
        });
        self.stats.pending_high_water = self.stats.pending_high_water.max(self.pending.len());
        self.frame = 0;
        self.failures = 0;
        self.state = State::Idle;
        self.settle();
        true
    }
    /// The accepted flip cookie retires the frame regardless of whether
    /// its reported timestamp is suitable for pacing. A backwards,
    /// repeated, pre-draw, zero or future monotonic stamp cannot reseed
    /// the current vblank clock or qualify adaptive/deadline evidence.
    fn pacing_stamp(&self, p: &Pending, presented: Option<Time>, now: Time) -> Option<Time> {
        // DRM's sec/usec timestamp truncates nanoseconds toward the
        // preceding microsecond. Permit precisely that representation
        // loss (at most 999ns), never a scheduling-slack-sized rewind.
        let earliest = p.began.saturating_sub(p.began.rem_euclid(1_000));
        presented.filter(|stamp| {
            p.timing_epoch == self.timing_epoch
                && *stamp > 0
                && *stamp >= earliest
                && *stamp <= now
                && self.vblank.is_none_or(|previous| *stamp > previous)
        })
    }
    /// Observe only a matching, punctual nonqueued compositor frame with
    /// measured draw completion that was too late for its intended vblank,
    /// plus an actual missed monotonic presentation. Direct scanout has
    /// no draw timestamp; unknown clocks, late demand and queued backlog
    /// cannot authorize PEAK.
    pub fn compositor_deadline_pressure(&self, frame: u64, presented: Option<Time>) -> bool {
        let Some(p) = self.pending.front().filter(|p| p.frame == frame) else {
            return false;
        };
        if self.state == State::Suspended
            || self.refresh_mode == RefreshMode::Variable
            || self.vblank.is_none()
            || !p.known_vblank
            || p.period != self.period
            || !p.compositor_work
            || !p.punctual
            || p.queued
        {
            return false;
        }
        let Some(took) = p
            .took
            .filter(|took| *took >= (p.period / 2).max(p.budget.saturating_sub(K_LATCH_MARGIN)))
        else {
            return false;
        };
        let Some(done) = p.began.checked_add(took) else {
            return false;
        };
        let Some(stamp) = self.pacing_stamp(p, presented, (self.now)()) else {
            return false;
        };
        done <= stamp
            && done > p.aimed.saturating_sub(K_LATCH_MARGIN)
            && stamp >= p.aimed.saturating_add(p.period / 2)
    }
    pub fn complete(&mut self, frame: u64, presented: Option<Time>) -> bool {
        if frame == 0
            || self.pending.front().is_none_or(|p| p.frame != frame)
            || self.state == State::Suspended
        {
            self.stats.stale_completions += 1;
            return false;
        }
        let front = *self.pending.front().expect("matched front");
        if front.timing_epoch != self.timing_epoch {
            // The native caller still retires this exact accepted storage
            // and preserves its feedback. It belongs to the old timing
            // generation, not the replacement clock's pacing/history.
            self.pending.pop_front();
            self.observe_adaptive_present(None);
            self.settle();
            return true;
        }
        let now = (self.now)();
        let stamp = self.pacing_stamp(&front, presented, now);
        let landing = stamp.map_or(LandedTime::CompletionFallback(now), LandedTime::Measured);
        let landed = landing.time();
        if self.refresh_mode == RefreshMode::Variable {
            // Matching actual retirement releases the single in-flight
            // frame. A valid monotonic stamp is the latest observed flip,
            // not a base for extrapolating another fixed slot. Unknown
            // timing may retire storage but cannot create a phase estimate.
            self.landed = Some(landing);
            if let Some(stamp) = stamp {
                self.vblank = Some(stamp);
            }
            self.next = self.next.max(landed);
            self.pending.pop_front();
            self.settle();
            return true;
        }
        let mut expected = front.aimed;
        let mut known_aim = front.known_vblank;
        if front.queued {
            if let Some(last) = self.landed {
                expected = expected.max(last.time() + self.period);
            }
            // An adjusted queued target cannot claim a measured miss on
            // the strength of an earlier completion-time-only observation.
            known_aim &= matches!(self.landed, Some(LandedTime::Measured(_)));
        }
        let missed = landed >= expected + self.period / 2;
        if stamp.is_some() && known_aim {
            self.stats.fixed_measured_presents =
                self.stats.fixed_measured_presents.saturating_add(1);
            if missed {
                if front.punctual {
                    self.stats.fixed_measured_misses =
                        self.stats.fixed_measured_misses.saturating_add(1);
                } else {
                    self.stats.fixed_measured_late_demand =
                        self.stats.fixed_measured_late_demand.saturating_add(1);
                }
            }
        } else {
            self.stats.fixed_unobservable_presents =
                self.stats.fixed_unobservable_presents.saturating_add(1);
            if stamp.is_none() && missed {
                self.stats.fixed_completion_late_without_stamp = self
                    .stats
                    .fixed_completion_late_without_stamp
                    .saturating_add(1);
            }
        }
        // The two budgets made before drawing compete on the exact same
        // eligible, punctual, nonqueued frame. Do not feed dispatch-time
        // fallback, direct scanout, or the replaced clock into the estimator.
        if let Some(shadow) = &mut self.cost_shadow
            && let Some(snapshot) = front.shadow
        {
            let sample = stamp
                .filter(|_| {
                    front.known_vblank
                        && front.punctual
                        && !front.queued
                        && front.period == self.period
                        && snapshot.draw.is_some_and(|draw| draw.done <= now)
                })
                .and_then(|presented| {
                    snapshot.sample(
                        front.frame,
                        front.timing_epoch,
                        front.full_repaint,
                        front.began,
                        expected,
                        presented,
                        front.period,
                    )
                });
            shadow.record(sample);
        }
        // Only actual front-of-queue completions with a real draw and a
        // timely monotonic presentation can justify a smaller queue.
        // Direct scanout, unknown clocks, queue overlap, late demand, delayed
        // delivery and missing/old draw evidence are not cheap-frame proof.
        let healthy_stamp = if self.adaptive_queue.is_some()
            && self.pending.len() == 1
            && front.known_vblank
            && front.period == self.period
            && front.punctual
            && !front.queued
            && !missed
        {
            stamp.filter(|stamp| {
                self.vblank.is_some()
                    && *stamp >= expected.saturating_sub(K_WAKEUP_SLACK)
                    && now.saturating_sub(*stamp) <= K_WAKEUP_SLACK
                    && front.took.is_some_and(|took| {
                        took.saturating_add(K_LATCH_MARGIN) <= front.period / 2
                            && front.began.checked_add(took).is_some_and(|done| {
                                done <= (*stamp).min(expected).saturating_sub(K_LATCH_MARGIN)
                            })
                    })
            })
        } else {
            None
        };
        self.landed = Some(landing);
        if missed {
            if front.punctual {
                self.stats.missed += 1;
            } else {
                self.stats.late_demand += 1;
            }
        }
        if let Some(stamp) = stamp {
            let overran = front
                .took
                .is_some_and(|took| took + K_LATCH_MARGIN > front.budget);
            if missed && front.punctual && !overran {
                self.late_budget = self.period.min(self.draw_budget() * 2);
            } else if self.late_budget > self.period / 3 {
                self.late_budget = (self.period / 3).max(self.late_budget - self.period / 30);
            }
            self.vblank = Some(stamp);
            self.next = self.slot_at(self.next + self.period / 2);
            self.next = self.next.max(self.slot_at(now));
            if self.state == State::Scheduled {
                self.deadline = now.max(self.draw_point(self.next));
                self.earlier_wake = None;
            }
        }
        self.pending.pop_front();
        self.observe_adaptive_present(healthy_stamp);
        self.settle();
        true
    }
    pub fn drawn(&mut self, frame: u64, done: Time) {
        self.record_draw(frame, done, None);
    }
    pub fn drawn_observed(&mut self, frame: u64, evidence: DrawObservation) {
        self.record_draw(frame, evidence.done, Some(evidence));
    }
    fn record_draw(&mut self, frame: u64, done: Time, evidence: Option<DrawObservation>) {
        let epoch = self.timing_epoch;
        let Some(pending) = self
            .pending
            .iter_mut()
            .find(|p| p.frame == frame && p.timing_epoch == epoch && p.took.is_none())
        else {
            return;
        };
        if done < pending.began {
            return;
        }
        let took = done - pending.began;
        // Renderer cost is independently measured, even if the later
        // KMS pacing stamp is absent. Admit it once only for this frame
        // and timing epoch; duplicate/retired route evidence is ignored.
        self.stats.timed_draws = self.stats.timed_draws.saturating_add(1);
        pending.took = Some(took);
        if let Some(shadow) = &mut pending.shadow {
            shadow.draw = evidence;
        }
        self.draw_times.push_back(took);
        if self.draw_times.len() > K_DRAW_TIME_WINDOW {
            self.draw_times.pop_front();
        }
        if pending.full_repaint {
            self.full_draw_times.push_back((done, took));
            while self
                .full_draw_times
                .front()
                .is_some_and(|(time, _)| time + K_FULL_REPAINT_MEMORY < done)
            {
                self.full_draw_times.pop_front();
            }
        }
        self.drawn_budget =
            (self.slowest_draw_time() + K_LATCH_MARGIN).clamp(self.period / 3, self.period);
    }
    /// A fresh callback-only plan found no actual image for KMS to pace.
    /// If the previous callback-only delivery was too recent in VRR mode,
    /// retain the current request and wait for its logical deadline. New
    /// potentially visual demand can still request an immediate replan.
    pub fn callbacks_only_ready(&mut self, frame: u64) -> bool {
        if frame == 0 || frame != self.frame || self.state != State::Rendering {
            return false;
        }
        let Some(deadline) = self.callback_deadline() else {
            return true;
        };
        self.frame = 0;
        self.state = State::Idle;
        // A more recent, unplanned request must not inherit this wait.
        self.callback_wait = (self.requested == self.snapshot).then_some(deadline);
        self.settle();
        false
    }

    /// Pace subsequent callback-only work from the actual delivery time,
    /// never an invented present/vblank stamp. Fixed mode still uses its
    /// original slot clock and skipped-frame semantics.
    pub fn callbacks_only_completed(&mut self, frame: u64) {
        if frame != 0 && frame == self.frame && self.state == State::Rendering {
            if self.refresh_mode == RefreshMode::Variable {
                self.last_callbacks_at = Some((self.now)());
            }
            self.skipped(frame);
        }
    }

    pub fn skipped(&mut self, frame: u64) {
        if frame == 0 || frame != self.frame || self.state != State::Rendering {
            return;
        }
        self.consumed = self.snapshot;
        self.frame = 0;
        self.stats.skips += 1;
        self.state = State::Idle;
        self.settle();
    }
    pub fn failed(&mut self, frame: u64) {
        if frame == 0 {
            return;
        }
        if frame == self.frame && self.state == State::Rendering {
            self.frame = 0;
            self.state = State::Idle;
        } else {
            let Some(index) = self.pending.iter().position(|p| p.frame == frame) else {
                return;
            };
            self.pending.remove(index);
        }
        self.stats.failures += 1;
        let backoff = 50 * MILLISECOND * (1i64 << self.failures.min(5));
        self.failures = self.failures.saturating_add(1);
        self.next = self.next.max((self.now)() + backoff);
        self.reset_adaptive_queue();
        self.settle();
    }
}
