// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::render::output_scheduler::*;
use std::{cell::Cell, rc::Rc};

const MS: i64 = MILLISECOND;
const PERIOD: i64 = 10 * MS;
struct Head {
    now: Rc<Cell<Time>>,
    scheduler: OutputScheduler,
}
impl Head {
    fn new(shadow: bool) -> Self {
        let now = Rc::new(Cell::new(100 * MS));
        let mut scheduler = OutputScheduler::new(PERIOD, {
            let now = now.clone();
            move || now.get()
        })
        .unwrap();
        scheduler.set_cost_shadow(shadow);
        scheduler.resume();
        let frame = scheduler.begin();
        assert_ne!(frame, 0);
        assert!(scheduler.submitted(frame));
        now.set(110 * MS);
        assert!(scheduler.complete(frame, Some(now.get())));
        Self { now, scheduler }
    }
    fn submit(&mut self, full: bool) -> (u64, Time, Time) {
        self.scheduler.request(Reason::Scene, full);
        self.now
            .set(self.now.get().max(self.scheduler.deadline().unwrap()));
        let frame = self.scheduler.begin();
        assert_ne!(frame, 0);
        let target = self.scheduler.aimed_presentation_time().unwrap();
        assert!(self.scheduler.submitted(frame));
        (frame, self.now.get(), target)
    }
    fn draw(&mut self, full: bool, route: DrawRoute, took: Duration) {
        let (frame, start, aimed) = self.submit(full);
        self.scheduler.drawn_observed(
            frame,
            DrawObservation {
                done: start + took,
                source: DrawTimeSource::GpuMark,
                route: Some(route),
            },
        );
        let present = if start + took > aimed {
            aimed + ((start + took - aimed + PERIOD - 1) / PERIOD) * PERIOD
        } else {
            aimed
        };
        self.now.set(present.max(start + took));
        assert!(self.scheduler.complete(frame, Some(present)));
    }
    fn latest(&self) -> &ShadowCostSample {
        self.scheduler.cost_shadow_samples().last().unwrap()
    }
}

#[test]
fn predicts_before_actual_draw_and_keeps_full_demand_and_hybrid_history_separate() {
    let mut h = Head::new(true);
    for _ in 0..12 {
        h.draw(false, DrawRoute::Composited, 2 * MS);
        assert_eq!(h.latest().conditional_budget, None);
    }
    // The unexpectedly expensive sample must NOT train its own prediction.
    h.draw(false, DrawRoute::Composited, 7 * MS);
    assert_eq!(h.latest().conditional_budget, Some(4 * MS));
    assert_eq!(h.latest().class, ShadowCostClass::Composited);
    assert_eq!(h.latest().done - h.latest().began, 7 * MS);
    h.draw(false, DrawRoute::Composited, MS);
    assert_eq!(h.latest().conditional_budget, Some(9 * MS));
    h.draw(true, DrawRoute::Composited, 2 * MS);
    assert_eq!(h.latest().class, ShadowCostClass::CompositedFullDemand);
    assert_eq!(h.latest().conditional_budget, None);
    h.draw(false, DrawRoute::Hybrid, 2 * MS);
    assert_eq!(h.latest().class, ShadowCostClass::Hybrid);
    assert_eq!(h.latest().conditional_budget, None);
    let stats = h.scheduler.cost_shadow_stats().unwrap();
    assert_eq!(stats.eligible, 16);
    assert_eq!(stats.compared, 2);
    assert_eq!(stats.conditional_overruns, 1);
}

#[test]
fn unobservable_feedback_does_not_supply_a_measured_miss_or_train_cost() {
    let mut h = Head::new(true);
    let (frame, start, aimed) = h.submit(false);
    h.scheduler.drawn_observed(
        frame,
        DrawObservation {
            done: start + MS,
            source: DrawTimeSource::FenceSignal,
            route: Some(DrawRoute::Composited),
        },
    );
    let before = h.scheduler.stats().clone();
    h.now.set(aimed + PERIOD);
    assert!(h.scheduler.complete(frame, None));
    assert_eq!(
        h.scheduler.stats().missed,
        before.missed + 1,
        "legacy counter unchanged"
    );
    assert_eq!(
        h.scheduler.stats().fixed_measured_misses,
        before.fixed_measured_misses
    );
    assert_eq!(
        h.scheduler.stats().fixed_unobservable_presents,
        before.fixed_unobservable_presents + 1
    );
    assert_eq!(
        h.scheduler.stats().fixed_completion_late_without_stamp,
        before.fixed_completion_late_without_stamp + 1
    );
    assert_eq!(h.scheduler.cost_shadow_samples().count(), 0);
}

#[test]
fn invalid_and_old_epoch_evidence_never_train_new_route() {
    let mut h = Head::new(true);
    let (frame, start, aimed) = h.submit(false);
    h.scheduler.drawn_observed(
        frame + 1,
        DrawObservation {
            done: start + MS,
            source: DrawTimeSource::FenceSignal,
            route: Some(DrawRoute::Composited),
        },
    );
    h.scheduler.drawn_observed(
        frame,
        DrawObservation {
            done: start + MS,
            source: DrawTimeSource::FenceSignal,
            route: Some(DrawRoute::Composited),
        },
    );
    assert!(h.scheduler.set_period(PERIOD));
    h.now.set(aimed);
    assert!(h.scheduler.complete(frame, Some(aimed)));
    assert_eq!(h.scheduler.cost_shadow_samples().count(), 0);

    // Re-seed vblank for this epoch. Direct scanout is not GPU cost evidence.
    h.draw(false, DrawRoute::Direct, MS);
    h.draw(false, DrawRoute::Direct, MS);
    let (frame, start, aimed) = h.submit(false);
    h.scheduler.drawn_observed(
        frame,
        DrawObservation {
            done: start - MS,
            source: DrawTimeSource::RendererTimestamp,
            route: Some(DrawRoute::Composited),
        },
    );
    h.scheduler.drawn_observed(
        frame,
        DrawObservation {
            done: aimed + 10 * MS,
            source: DrawTimeSource::RendererTimestamp,
            route: Some(DrawRoute::Composited),
        },
    );
    h.now.set(aimed);
    assert!(h.scheduler.complete(frame, Some(aimed)));
    assert_eq!(h.scheduler.cost_shadow_samples().count(), 0);
    h.draw(false, DrawRoute::Composited, MS);
    assert_eq!(h.latest().conditional_budget, None);
}

#[test]
fn draw_evidence_cannot_extend_beyond_current_processing_time() {
    let mut h = Head::new(true);
    // A kernel presentation stamp truncated to microseconds may be 500ns
    // earlier than a real draw mark, but neither event can be in our future.
    let (frame, _, aimed) = h.submit(false);
    h.scheduler.drawn_observed(
        frame,
        DrawObservation {
            done: aimed + 500,
            source: DrawTimeSource::GpuMark,
            route: Some(DrawRoute::Composited),
        },
    );
    h.now.set(aimed);
    assert!(h.scheduler.complete(frame, Some(aimed)));
    assert_eq!(h.scheduler.cost_shadow_samples().count(), 0);

    let (frame, _, aimed) = h.submit(false);
    h.scheduler.drawn_observed(
        frame,
        DrawObservation {
            done: aimed + 500,
            source: DrawTimeSource::GpuMark,
            route: Some(DrawRoute::Composited),
        },
    );
    h.now.set(aimed + 1000);
    assert!(h.scheduler.complete(frame, Some(aimed)));
    assert_eq!(h.scheduler.cost_shadow_samples().count(), 1);
    assert_eq!(h.latest().done, aimed + 500);
}

#[test]
fn measured_miss_and_timestamp_provenance_survive_retirement_once() {
    let mut h = Head::new(true);
    let (frame, start, aimed) = h.submit(false);
    let evidence = DrawObservation {
        done: start + 7 * MS,
        source: DrawTimeSource::FenceSignal,
        route: Some(DrawRoute::Composited),
    };
    h.scheduler.drawn_observed(frame, evidence);
    let before = h.scheduler.stats().clone();
    h.now.set(aimed + PERIOD);
    assert!(h.scheduler.complete(frame, Some(h.now.get())));
    assert_eq!(
        h.scheduler.stats().fixed_measured_misses,
        before.fixed_measured_misses + 1
    );
    assert_eq!(h.latest().source, DrawTimeSource::FenceSignal);
    assert_eq!(h.latest().frame, frame);
    h.scheduler.drawn_observed(frame, evidence);
    assert!(!h.scheduler.complete(frame, Some(h.now.get())));
    assert_eq!(h.scheduler.cost_shadow_samples().count(), 1);
}

#[test]
fn history_ages_without_idle_timers_and_resets_on_same_rate_modeset() {
    let mut h = Head::new(true);
    for _ in 0..13 {
        h.draw(true, DrawRoute::Hybrid, 2 * MS);
    }
    assert_eq!(h.latest().class, ShadowCostClass::HybridFullDemand);
    assert_eq!(h.latest().conditional_budget, Some(4 * MS));
    let previous_epoch = h.latest().epoch;
    h.now.set(h.now.get() + K_FULL_REPAINT_MEMORY + PERIOD);
    assert_eq!(
        h.scheduler.deadline(),
        None,
        "aging alone is not render demand"
    );
    h.draw(true, DrawRoute::Hybrid, MS);
    assert_eq!(h.latest().conditional_budget, None);
    for _ in 0..12 {
        h.draw(true, DrawRoute::Hybrid, 3 * MS);
    }
    assert_eq!(h.latest().conditional_budget, Some(5 * MS));
    assert!(h.scheduler.set_period(PERIOD));
    h.draw(true, DrawRoute::Hybrid, MS); // seed new phase, not old history
    h.draw(true, DrawRoute::Hybrid, MS);
    assert_ne!(h.latest().epoch, previous_epoch);
    assert_eq!(h.latest().conditional_budget, None);
    let (frame, start, aimed) = h.submit(true);
    h.scheduler.set_cost_shadow(false);
    h.scheduler.set_cost_shadow(true);
    h.scheduler.drawn_observed(
        frame,
        DrawObservation {
            done: start + MS,
            source: DrawTimeSource::GpuMark,
            route: Some(DrawRoute::Hybrid),
        },
    );
    h.now.set(aimed);
    assert!(h.scheduler.complete(frame, Some(aimed)));
    assert_eq!(h.scheduler.cost_shadow_samples().count(), 0);
}

#[test]
fn shadow_is_bounded_and_schedule_matches_control_across_generated_trace() {
    let mut shadow = Head::new(true);
    let mut control = Head::new(false);
    let mut seed: u32 = 42;
    for _ in 0..1600 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let full = seed % 4 == 0;
        let duration = MS + i64::from(seed % 7) * MS / 4;
        let route = if seed & 8 != 0 {
            DrawRoute::Hybrid
        } else {
            DrawRoute::Composited
        };
        let delay = i64::from(seed % 11) * MS / 2;
        shadow.now.set(shadow.now.get() + delay);
        control.now.set(control.now.get() + delay);
        shadow.draw(full, route, duration);
        control.draw(full, route, duration);
        let a = &shadow.scheduler;
        let b = &control.scheduler;
        assert_eq!(shadow.now.get(), control.now.get());
        assert_eq!(a.state(), b.state());
        assert_eq!(a.deadline(), b.deadline());
        assert_eq!(a.draw_budget(), b.draw_budget());
        assert_eq!(a.max_pending_frames(), b.max_pending_frames());
        assert_eq!(a.stats(), b.stats());
        assert_eq!(control.scheduler.cost_shadow_samples().count(), 0);
        assert!(shadow.scheduler.cost_shadow_samples().count() <= 128);
    }
    assert_eq!(shadow.scheduler.cost_shadow_samples().count(), 128);
    let samples: Vec<_> = shadow.scheduler.cost_shadow_samples().collect();
    assert!(samples.windows(2).all(|w| w[0].frame < w[1].frame));
    assert!(shadow.scheduler.cost_shadow_stats().unwrap().compared > 100);
    // The experiment must remain viewable even without a dedicated tool.
    let line = shadow.scheduler.timing_stats_suffix();
    assert!(line.contains("shadow-enabled 1"));
    assert!(line.contains("shadow-replay "));
    assert!(
        !control
            .scheduler
            .timing_stats_suffix()
            .contains("shadow-replay ")
    );
}
