use super::{Duration, K_DRAW_TIME_WINDOW, K_FULL_REPAINT_MEMORY, K_LATCH_MARGIN, Time};
use std::{collections::VecDeque, fmt::Write};

/// The primary plane actually prepared for this image, not the WM's
/// compositor-change flag or the early plane proposal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawRoute {
    Composited,
    Hybrid,
    Direct,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawTimeSource {
    GpuMark,
    RendererTimestamp,
    FenceSignal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrawObservation {
    pub done: Time,
    pub source: DrawTimeSource,
    pub route: Option<DrawRoute>,
}

impl DrawObservation {
    /// A draw on the compositor's GPU path, not client work on a direct plane.
    /// DRM sec/usec timestamps truncate the final nanosecond digits.
    pub(crate) fn profile_marker(self, presented: Option<Time>) -> Option<(&'static str, Time)> {
        if !matches!(self.route, Some(DrawRoute::Composited | DrawRoute::Hybrid))
            || presented.is_some_and(|stamp| self.done > stamp.saturating_add(999))
        {
            return None;
        }
        let name = match self.source {
            DrawTimeSource::GpuMark => "gpu.draw_complete",
            DrawTimeSource::RendererTimestamp => "renderer.draw_complete",
            DrawTimeSource::FenceSignal => "sync.draw_fence_signaled",
        };
        Some((name, self.done))
    }
}

/// FullDemand denotes the scheduler's request, not a proof of which
/// pixels the eventual renderer repaired (e.g. after buffer-age changes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum ShadowCostClass {
    Composited,
    CompositedFullDemand,
    Hybrid,
    HybridFullDemand,
}
impl ShadowCostClass {
    fn classify(route: Option<DrawRoute>, full: bool) -> Option<Self> {
        match (route?, full) {
            (DrawRoute::Composited, false) => Some(Self::Composited),
            (DrawRoute::Composited, true) => Some(Self::CompositedFullDemand),
            (DrawRoute::Hybrid, false) => Some(Self::Hybrid),
            (DrawRoute::Hybrid, true) => Some(Self::HybridFullDemand),
            (DrawRoute::Direct, _) => None,
        }
    }
}

/// Snapshot both possible GPU routes before drawing, since the real KMS
/// candidate can change during preparation/fallback.
#[derive(Clone, Copy)]
pub(super) struct ShadowPrediction {
    budgets: [Option<Duration>; 2],
    baseline_budget: Duration,
}
#[derive(Clone, Copy)]
pub(super) struct ShadowPending {
    pub prediction: ShadowPrediction,
    pub draw: Option<DrawObservation>,
}
impl ShadowPending {
    pub fn sample(
        self,
        frame: u64,
        epoch: u64,
        full: bool,
        began: Time,
        aimed: Time,
        presented: Time,
        period: Duration,
    ) -> Option<ShadowCostSample> {
        let draw = self.draw?;
        let class = ShadowCostClass::classify(draw.route, full)?;
        // A valid DRM sec/usec stamp can precede the actual event by at most
        // 999ns of representation loss. Never train on a future draw.
        if draw.done < began || draw.done > presented.saturating_add(999) {
            return None;
        }
        let index = usize::from(matches!(draw.route, Some(DrawRoute::Hybrid)));
        Some(ShadowCostSample {
            frame,
            epoch,
            class,
            source: draw.source,
            began,
            done: draw.done,
            aimed,
            presented,
            period,
            baseline_budget: self.prediction.baseline_budget,
            conditional_budget: self.prediction.budgets[index],
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShadowCostSample {
    pub frame: u64,
    pub epoch: u64,
    pub class: ShadowCostClass,
    pub source: DrawTimeSource,
    pub began: Time,
    pub done: Time,
    pub aimed: Time,
    pub presented: Time,
    pub period: Duration,
    pub baseline_budget: Duration,
    pub conditional_budget: Option<Duration>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShadowCostStats {
    pub eligible: u64,
    pub excluded: u64,
    pub compared: u64,
    pub baseline_overruns: u64,
    pub conditional_overruns: u64,
}

#[derive(Default)]
pub(super) struct CostShadow {
    pub mode: CostMode,
    histories: [VecDeque<(Time, Duration)>; 4],
    pub samples: VecDeque<ShadowCostSample>,
    pub stats: ShadowCostStats,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CostMode {
    #[default]
    Observe,
    EarlierOnly,
}
const MIN_SAMPLES: usize = 12;
const MAX_TRACE: usize = 128;
impl CostShadow {
    fn budget(&self, class: ShadowCostClass, now: Time, period: Duration) -> Option<Duration> {
        let mut values = [0; K_DRAW_TIME_WINDOW];
        let mut count = 0;
        for &(stamp, took) in &self.histories[class as usize] {
            if now >= stamp && now.saturating_sub(stamp) <= K_FULL_REPAINT_MEMORY {
                values[count] = took;
                count += 1;
            }
        }
        if count < MIN_SAMPLES {
            return None;
        }
        let values = &mut values[..count];
        values.sort_unstable();
        let rank = (count * 95).div_ceil(100) - 1; // empirical nearest rank q95
        Some(
            values[rank]
                .saturating_add(K_LATCH_MARGIN)
                .clamp(period / 3, period),
        )
    }
    pub fn predict(
        &self,
        full: bool,
        now: Time,
        period: Duration,
        baseline_budget: Duration,
    ) -> ShadowPrediction {
        ShadowPrediction {
            baseline_budget,
            budgets: [
                self.budget(
                    ShadowCostClass::classify(Some(DrawRoute::Composited), full)
                        .expect("composited class"),
                    now,
                    period,
                ),
                self.budget(
                    ShadowCostClass::classify(Some(DrawRoute::Hybrid), full).expect("hybrid class"),
                    now,
                    period,
                ),
            ],
        }
    }
    pub fn earlier_budget(
        &self,
        now: Time,
        period: Duration,
        baseline: Duration,
    ) -> Option<Duration> {
        if self.mode != CostMode::EarlierOnly {
            return None;
        }
        // Route is not known at wake selection. A recent measured class can
        // increase the budget, but no class can reduce the existing one.
        self.predict(false, now, period, baseline)
            .budgets
            .into_iter()
            .flatten()
            .max()
            .filter(|budget| *budget > baseline)
    }
    pub fn invalidate(&mut self) {
        self.histories.iter_mut().for_each(VecDeque::clear);
    }
    pub fn record(&mut self, sample: Option<ShadowCostSample>) {
        let Some(sample) = sample else {
            self.stats.excluded = self.stats.excluded.saturating_add(1);
            return;
        };
        let took = sample.done.saturating_sub(sample.began);
        let required = took.saturating_add(K_LATCH_MARGIN);
        self.stats.eligible = self.stats.eligible.saturating_add(1);
        if let Some(predicted) = sample.conditional_budget {
            // Same actual sample/route/epoch and timing margin for both budgets.
            // These are prediction overruns, NOT counterfactual missed flips.
            self.stats.compared = self.stats.compared.saturating_add(1);
            self.stats.baseline_overruns = self
                .stats
                .baseline_overruns
                .saturating_add(u64::from(required > sample.baseline_budget));
            self.stats.conditional_overruns = self
                .stats
                .conditional_overruns
                .saturating_add(u64::from(required > predicted));
        }
        let history = &mut self.histories[sample.class as usize];
        if history.len() == K_DRAW_TIME_WINDOW {
            history.pop_front();
        }
        history.push_back((sample.presented, took));
        if self.samples.len() == MAX_TRACE {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }
    /// Latest bounded measured samples from the existing debug request.
    /// No per-frame I/O. Sequence/epoch identify overlapping/truncated polls.
    pub fn format_stats(&self, line: &mut String) {
        let s = &self.stats;
        let _ = write!(
            line,
            " shadow-eligible {} shadow-excluded {} shadow-compared {} shadow-baseline-overruns {} shadow-conditional-overruns {} shadow-replay ",
            s.eligible, s.excluded, s.compared, s.baseline_overruns, s.conditional_overruns
        );
        if self.samples.is_empty() {
            line.push('-');
        }
        for (index, sample) in self.samples.iter().enumerate() {
            if index != 0 {
                line.push(';');
            }
            // frame:epoch:class:source:began:done:aimed:presented:period:baseline:conditional
            // Absolute monotonic timestamps and durations are integer ns.
            let _ = write!(
                line,
                "{}:{}:{:?}:{:?}:{}:{}:{}:{}:{}:{}:",
                sample.frame,
                sample.epoch,
                sample.class,
                sample.source,
                sample.began,
                sample.done,
                sample.aimed,
                sample.presented,
                sample.period,
                sample.baseline_budget
            );
            match sample.conditional_budget {
                Some(budget) => {
                    let _ = write!(line, "{budget}");
                }
                None => line.push('-'),
            }
        }
    }
}

#[cfg(test)]
mod profile_tests {
    use super::*;

    #[test]
    fn trace_marks_distinguish_evidence_and_do_not_invent_gpu_work() {
        let mut draw = DrawObservation {
            done: 10_999,
            source: DrawTimeSource::GpuMark,
            route: Some(DrawRoute::Composited),
        };
        assert_eq!(
            draw.profile_marker(Some(10_000)),
            Some(("gpu.draw_complete", 10_999))
        );
        assert_eq!(draw.profile_marker(Some(9_999)), None);

        draw.route = Some(DrawRoute::Hybrid);
        draw.source = DrawTimeSource::FenceSignal;
        assert_eq!(
            draw.profile_marker(None),
            Some(("sync.draw_fence_signaled", 10_999))
        );
        draw.source = DrawTimeSource::RendererTimestamp;
        assert_eq!(
            draw.profile_marker(None),
            Some(("renderer.draw_complete", 10_999))
        );
        for route in [Some(DrawRoute::Direct), None] {
            draw.route = route;
            assert_eq!(draw.profile_marker(None), None);
        }
    }
}
