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
        self.submit_armed()
    }
    fn submit_armed(&mut self) -> (u64, Time, Time) {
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
        self.finish_draw(frame, start, aimed, route, took);
    }
    fn finish_draw(
        &mut self,
        frame: u64,
        start: Time,
        aimed: Time,
        route: DrawRoute,
        took: Duration,
    ) {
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

fn rare_route_head(augment: bool) -> Head {
    let mut h = Head::new(true);
    h.scheduler.set_cost_augmentation(augment);
    for _ in 0..12 {
        h.draw(false, DrawRoute::Hybrid, 5 * MS);
    }
    for _ in 0..K_DRAW_TIME_WINDOW {
        h.draw(false, DrawRoute::Composited, MS);
    }
    assert_eq!(h.scheduler.draw_budget(), PERIOD / 3);
    h
}

#[test]
fn earlier_visual_wake_retains_measured_rare_route_after_global_window_eviction() {
    let mut control = rare_route_head(false);
    let mut experiment = rare_route_head(true);
    assert_eq!(control.now.get(), experiment.now.get());
    assert_eq!(experiment.scheduler.deadline(), None);
    let base = experiment.now.get();
    for h in [&mut control, &mut experiment] {
        h.scheduler.request_visual_only(Reason::Scene);
    }
    assert_eq!(
        control.scheduler.deadline(),
        Some(base + PERIOD - PERIOD / 3)
    );
    assert_eq!(experiment.scheduler.deadline(), Some(base + 3 * MS));
    let (frame, start, aimed) = control.submit_armed();
    let (other, other_start, other_aim) = experiment.submit_armed();
    assert_eq!(aimed, other_aim);
    assert_eq!(aimed, base + PERIOD);
    let before_control = control.scheduler.stats().fixed_measured_misses;
    let before_experiment = experiment.scheduler.stats().fixed_measured_misses;
    control.finish_draw(frame, start, aimed, DrawRoute::Hybrid, 5 * MS);
    experiment.finish_draw(other, other_start, other_aim, DrawRoute::Hybrid, 5 * MS);
    assert_eq!(
        control.scheduler.stats().fixed_measured_misses,
        before_control + 1
    );
    assert_eq!(
        experiment.scheduler.stats().fixed_measured_misses,
        before_experiment
    );
    assert_eq!(experiment.latest().baseline_budget, PERIOD / 3);
    assert_eq!(experiment.latest().conditional_budget, Some(7 * MS));
    assert_eq!(experiment.scheduler.stats().earlier_budget_frames, 1);
    assert_eq!(experiment.scheduler.deadline(), None);
}

#[test]
fn earlier_budget_does_not_postpone_coalesced_demand_or_choose_callback_deadline() {
    let mut control = rare_route_head(false);
    let mut experiment = rare_route_head(true);
    for h in [&mut control, &mut experiment] {
        h.scheduler.request_callbacks_only(Reason::Surface);
        h.scheduler.request_visual_only(Reason::Scene);
    }
    assert_eq!(
        control.scheduler.deadline(),
        experiment.scheduler.deadline()
    );
    for h in [&mut control, &mut experiment] {
        h.now.set(h.scheduler.deadline().unwrap());
        let frame = h.scheduler.begin();
        assert!(h.scheduler.callbacks_only_ready(frame));
        h.scheduler.callbacks_only_completed(frame);
        assert_eq!(h.scheduler.deadline(), None);
    }
    assert_eq!(experiment.scheduler.stats().earlier_budget_frames, 0);
    experiment.scheduler.request_visual_only(Reason::Scene);
    let earlier = experiment.scheduler.deadline().unwrap();
    experiment.scheduler.request_callbacks_only(Reason::Surface);
    experiment.scheduler.request(Reason::Scene, true);
    for _ in 0..20 {
        experiment.scheduler.request(Reason::Surface, false);
        assert_eq!(experiment.scheduler.deadline(), Some(earlier));
    }
    experiment.now.set(earlier);
    let frame = experiment.scheduler.begin();
    assert_ne!(frame, 0);
    // A request during the selected draw is not swallowed by its snapshot.
    experiment.scheduler.request_callbacks_only(Reason::Surface);
    experiment.scheduler.callbacks_only_completed(frame);
    assert!(experiment.scheduler.deadline().unwrap() > earlier);
    experiment.now.set(experiment.scheduler.deadline().unwrap());
    let callback = experiment.scheduler.begin();
    assert_ne!(callback, 0);
    experiment.scheduler.callbacks_only_completed(callback);
    assert_eq!(experiment.scheduler.deadline(), None);
    assert_eq!(experiment.scheduler.stats().earlier_budget_frames, 1);
}

#[test]
fn earlier_budget_yields_to_legacy_full_repaint_slot_selection_after_delay() {
    let mut control = rare_route_head(false);
    let mut experiment = rare_route_head(true);
    // A delayed full repaint must choose the source's next viable slot,
    // independent of the preceding early visual-only arm.
    for h in [&mut control, &mut experiment] {
        h.scheduler.request_visual_only(Reason::Scene);
        h.now.set(h.now.get() + PERIOD + 9 * MS);
        h.scheduler.request(Reason::Scene, true);
    }
    assert_eq!(
        control.scheduler.deadline(),
        experiment.scheduler.deadline()
    );
    assert!(experiment.scheduler.deadline().unwrap() > experiment.now.get());
    let (_, _, aim) = control.submit_armed();
    let (_, _, experimental_aim) = experiment.submit_armed();
    assert_eq!(aim, experimental_aim);
    assert_eq!(experiment.scheduler.stats().earlier_budget_frames, 0);
}

#[test]
fn earlier_budget_never_uses_unknown_or_queued_wake_as_visual_proof() {
    let mut control = rare_route_head(false);
    let mut experiment = rare_route_head(true);
    for h in [&mut control, &mut experiment] {
        h.scheduler.set_max_pending_frames(2);
        h.scheduler.request(Reason::Scene, false);
    }
    assert_eq!(
        control.scheduler.deadline(),
        experiment.scheduler.deadline()
    );
    for h in [&mut control, &mut experiment] {
        // Work admitted with an exact accepted pending image must preserve
        // the original scheduling/queue authority even with fresh visual debt.
        h.submit_armed();
        h.scheduler.request_visual_only(Reason::Scene);
    }
    assert_eq!(
        control.scheduler.deadline(),
        experiment.scheduler.deadline()
    );
    assert_eq!(experiment.scheduler.stats().earlier_budget_frames, 0);
}

#[test]
fn earlier_budget_rejects_aged_unknown_and_reconfigured_timing() {
    use lawn_compositor::render::refresh_mode::RefreshMode;
    let mut control = rare_route_head(false);
    let mut experiment = rare_route_head(true);
    for h in [&mut control, &mut experiment] {
        h.now.set(h.now.get() + K_FULL_REPAINT_MEMORY + PERIOD);
        assert_eq!(h.scheduler.deadline(), None);
        h.draw(false, DrawRoute::Composited, MS); // establish fresh cadence
        h.scheduler.request_visual_only(Reason::Scene);
    }
    assert_eq!(
        control.scheduler.deadline(),
        experiment.scheduler.deadline()
    );
    for h in [&mut control, &mut experiment] {
        assert!(h.scheduler.set_refresh_mode(RefreshMode::Variable));
        h.scheduler.request_visual_only(Reason::Scene);
        assert_eq!(h.scheduler.deadline(), Some(h.now.get()));
        assert!(h.scheduler.set_refresh_mode(RefreshMode::Fixed));
        h.scheduler.request_visual_only(Reason::Scene);
    }
    assert_eq!(
        control.scheduler.deadline(),
        experiment.scheduler.deadline()
    );
    assert_eq!(experiment.scheduler.stats().earlier_budget_frames, 0);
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
