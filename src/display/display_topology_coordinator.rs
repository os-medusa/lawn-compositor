use super::{
    callback_native_display_delegate::CallbackNativeDisplayDelegate,
    display_configuration_controller::DisplayConfigurationController,
    display_configuration_validator::validate_extended, display_manager::DisplayManager,
    display_preferences::DisplayPreferences, display_types::*,
    native_reprobe_rescue::ReprobeReceipt, recommended_scale::recommended_scale,
    recovery_intent::RecoverySource,
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    signal::{Signal, Subscription},
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    rc::{Rc, Weak},
    time::Duration,
};
pub type Probe = Rc<dyn Fn() -> Option<HardwareSnapshot>>;
pub(super) struct ProbeOutcome {
    pub hardware: HardwareSnapshot,
    pub reprobe: Option<ReprobeReceipt>,
}
type NativeProbe = Rc<dyn Fn() -> Option<ProbeOutcome>>;

// Local request generations are not DRM topology generations: even a failed
// probe (no new hardware snapshot) may have been superseded by another request.
enum Run {
    Idle,
    Publishing(u64),
    Applying { generation: u64, token: String },
}
pub struct DisplayTopologyCoordinator {
    manager: Rc<DisplayManager>,
    delegate: Rc<CallbackNativeDisplayDelegate>,
    controller: Rc<DisplayConfigurationController>,
    probe: NativeProbe,
    preferences: DisplayPreferences,
    retry: Rc<Timer>,
    _operation_finished: Subscription,
    previous: RefCell<Option<AppliedConfiguration>>,
    requested: Cell<u64>,
    consumed: Cell<u64>,
    owner: RefCell<Run>,
    attempts: Cell<u32>,
    revision: Cell<u64>,
    pub reconciled: Signal<bool>,
}
impl DisplayTopologyCoordinator {
    pub fn new(
        ev: &Rc<EventLoop>,
        manager: Rc<DisplayManager>,
        delegate: Rc<CallbackNativeDisplayDelegate>,
        controller: Rc<DisplayConfigurationController>,
        probe: Probe,
        preferences: DisplayPreferences,
    ) -> Rc<Self> {
        Self::new_with_probe(
            ev,
            manager,
            delegate,
            controller,
            Rc::new(move || {
                probe().map(|hardware| ProbeOutcome {
                    hardware,
                    reprobe: None,
                })
            }),
            preferences,
        )
    }
    pub(super) fn new_with_probe(
        ev: &Rc<EventLoop>,
        manager: Rc<DisplayManager>,
        delegate: Rc<CallbackNativeDisplayDelegate>,
        controller: Rc<DisplayConfigurationController>,
        probe: NativeProbe,
        preferences: DisplayPreferences,
    ) -> Rc<Self> {
        Rc::new_cyclic(|weak: &Weak<Self>| {
            let retry = Timer::new(ev);
            retry.set_single_shot(true);
            let this = weak.clone();
            retry.on_timeout(move |_| {
                if let Some(this) = this.upgrade() {
                    this.run();
                }
            });
            let this = weak.clone();
            let ev = ev.clone();
            let finished = controller
                .operation_finished
                .connect(move |(token, result)| {
                    let this = this.clone();
                    let succeeded = result.succeeded;
                    // A completion belongs to its controller operation even if a
                    // same-turn subscriber invalidates before reconciliation.
                    ev.post(move |_| {
                        if let Some(this) = this.upgrade() {
                            this.operation_finished(&token, succeeded);
                        }
                    });
                });
            Self {
                manager,
                delegate,
                controller,
                probe,
                preferences,
                retry,
                _operation_finished: finished,
                previous: RefCell::default(),
                requested: Cell::new(0),
                consumed: Cell::new(0),
                owner: RefCell::new(Run::Idle),
                attempts: Cell::new(0),
                revision: Cell::new(0),
                reconciled: Signal::default(),
            }
        })
    }
    pub fn invalidate(&self) {
        if !self.pending()
            && self.idle()
            && self
                .manager
                .applied()
                .is_some_and(|applied| !applied.logical_displays.is_empty())
        {
            self.previous.replace(self.controller.recovery_state());
        }
        self.schedule();
    }
    pub fn start(&self) {
        self.previous.replace(None);
        self.schedule();
    }
    fn schedule(&self) {
        self.requested.set(
            self.requested
                .get()
                .checked_add(1)
                .expect("topology request generation exhausted"),
        );
        self.attempts.set(0);
        self.controller.set_topology_pending(true);
        self.delegate.invalidate_snapshots();
        self.arm_pending(Duration::from_millis(100));
    }
    fn pending(&self) -> bool {
        self.requested.get() != self.consumed.get()
    }
    fn idle(&self) -> bool {
        matches!(*self.owner.borrow(), Run::Idle)
    }
    fn arm_pending(&self, delay: Duration) {
        if self.pending() && self.idle() && !self.controller.busy() && !self.retry.is_active() {
            let _ = self.retry.start_with(delay);
        }
    }
    // Drop the synchronous owner without consuming the replacement request.
    fn superseded(&self, generation: u64) -> bool {
        debug_assert!(matches!(*self.owner.borrow(), Run::Publishing(g) if g == generation));
        if self.requested.get() == generation {
            return false;
        }
        self.owner.replace(Run::Idle);
        self.arm_pending(Duration::ZERO);
        true
    }
    fn finish_current(&self, generation: u64, succeeded: bool) {
        debug_assert_eq!(self.requested.get(), generation);
        self.owner.replace(Run::Idle);
        self.consumed.set(generation);
        self.controller.set_topology_pending(false);
        self.reconciled.emit(succeeded);
    }
    fn operation_finished(&self, token: &str, succeeded: bool) {
        let matching = match &*self.owner.borrow() {
            Run::Applying {
                generation,
                token: expected,
            } if expected == token => Some(*generation),
            _ => None,
        };
        if let Some(generation) = matching {
            if self.requested.get() == generation {
                self.finish_current(generation, succeeded);
                return;
            }
            // The controller keeps its real (possibly committed) receipt. It
            // cannot close the external gate or settle a newer reconciliation.
            self.owner.replace(Run::Idle);
        }
        // Also wake pending work after an unrelated external operation.
        self.arm_pending(Duration::ZERO);
    }
    fn candidate(
        &self,
        hardware: &HardwareSnapshot,
        revision: u64,
    ) -> (DisplayConfiguration, RecoverySource) {
        topology_candidate(
            hardware,
            revision,
            self.previous.borrow().as_ref(),
            &self.preferences,
            self.controller.desired_recovery(hardware, revision),
        )
    }
    fn run(&self) {
        if !self.pending() || !self.idle() || self.controller.busy() {
            return;
        }
        let generation = self.requested.get();
        self.owner.replace(Run::Publishing(generation));
        if let Some(applied) = self.manager.applied() {
            self.revision.set(self.revision.get().max(applied.revision));
        }
        let Some(ProbeOutcome { hardware, reprobe }) =
            (self.probe)().filter(|p| p.hardware.is_valid())
        else {
            if self.superseded(generation) {
                return;
            }
            self.attempts.set(self.attempts.get() + 1);
            if self.attempts.get() < 3 {
                self.owner.replace(Run::Idle);
                self.arm_pending(Duration::from_millis(250));
            } else {
                self.finish_current(generation, false);
            }
            return;
        };
        if self.requested.get() != generation {
            // A successful probe can already have retired/rebound the old
            // heads. Publish its hardware receipt, but don't select a plan.
            self.manager.install_hardware(hardware, None);
            self.superseded(generation);
            return;
        }
        // Sample the preferences before any publication callback can change
        // them, just as on ordinary startup. Invalidation discards this plan.
        let revision = self.revision.get().wrapping_add(1);
        self.revision.set(revision);
        let (request, source) = self.candidate(&hardware, revision);
        let installed = self.manager.install_hardware(hardware.clone(), None);
        if self.superseded(generation) {
            return;
        }
        if !installed {
            self.owner.replace(Run::Idle);
            self.reconciled.emit(false);
            return;
        }
        self.delegate.set_snapshot(hardware.clone());
        if self.superseded(generation) {
            return;
        }
        let mut empty = AppliedConfiguration {
            compositor_instance_id: hardware.compositor_instance_id.clone(),
            topology_generation: hardware.topology_generation,
            revision,
            physical_displays: hardware.displays.clone(),
            ..Default::default()
        };
        for physical in &mut empty.physical_displays {
            physical.current_mode = None;
        }
        let installed = self.manager.install_applied(empty, None);
        if self.superseded(generation) {
            return;
        }
        if !installed {
            self.owner.replace(Run::Idle);
            self.reconciled.emit(false);
            return;
        }
        if hardware.displays.is_empty() {
            self.finish_current(generation, true);
            return;
        }
        self.controller
            .apply_topology(&request, source, reprobe, |token| {
                self.consumed.set(generation);
                self.owner.replace(Run::Applying {
                    generation,
                    token: token.into(),
                });
            });
    }
}

/// Reuse the original topology startup/recovery selection for native startup
/// before a future hotplug reprobe.
pub fn source_topology_candidate(
    hardware: &HardwareSnapshot,
    revision: u64,
    previous: Option<&AppliedConfiguration>,
    preferences: &DisplayPreferences,
) -> DisplayConfiguration {
    topology_candidate(hardware, revision, previous, preferences, None).0
}
fn topology_candidate(
    hardware: &HardwareSnapshot,
    revision: u64,
    previous: Option<&AppliedConfiguration>,
    preferences: &DisplayPreferences,
    desired: Option<DisplayConfiguration>,
) -> (DisplayConfiguration, RecoverySource) {
    if let Some(saved) = preferences.restore(hardware, revision, None)
        && validate_extended(hardware, revision, &saved).succeeded
    {
        return (saved, RecoverySource::Saved);
    }
    if let Some(desired) = desired {
        return (desired, RecoverySource::Retained);
    }
    let mut result = DisplayConfiguration {
        base: DisplayConfigurationBase {
            compositor_instance_id: hardware.compositor_instance_id.clone(),
            topology_generation: hardware.topology_generation,
            applied_revision: revision,
        },
        ..Default::default()
    };
    let mut active = BTreeSet::new();
    for physical in &hardware.displays {
        let logical = previous.as_ref().and_then(|previous| {
            previous
                .logical_displays
                .iter()
                .find(|old| old.has_destination(&physical.session_id))
        });
        let Some(mut mode) = physical
            .native_mode
            .clone()
            .or_else(|| physical.current_mode.clone())
            .or_else(|| physical.modes.first().cloned())
        else {
            continue;
        };
        let mut previously_known = false;
        if let Some(previous) = previous.as_ref() {
            for old in &previous.physical_displays {
                if old.session_id != physical.session_id {
                    continue;
                }
                previously_known = true;
                if let Some(current) = old.current_mode.as_ref() {
                    for available in &physical.modes {
                        if available.stable_key() == current.stable_key() {
                            mode = available.clone();
                        }
                    }
                }
            }
        }
        let enabled = logical.is_some() || !previously_known;
        result.displays.push(DisplayRequest {
            display: physical.session_id.clone(),
            enabled,
            mode,
            scale: logical.map_or_else(|| recommended_scale(physical), |logical| logical.scale),
            rotation: logical.map_or(DisplayRotation::Normal, |logical| logical.rotation),
            color: None,
        });
        if enabled {
            active.insert(physical.session_id.clone());
        }
        if logical.is_some_and(|logical| logical.primary) && !result.primary.is_valid() {
            result.primary = physical.session_id.clone();
        }
    }
    preferences.restore_known_colors(hardware, &mut result);
    if active.is_empty()
        && let Some(first) = result.displays.first_mut()
    {
        first.enabled = true;
        active.insert(first.display.clone());
    }
    if !active.contains(&result.primary) {
        if let Some(request) = result.displays.iter().find(|request| request.enabled) {
            result.primary = request.display.clone();
        }
    }
    let mut mirror_sinks = BTreeSet::new();
    if let Some(previous) = &previous {
        for logical in &previous.logical_displays {
            let group: Vec<_> = logical
                .destinations
                .iter()
                .filter(|id| active.contains(*id))
                .cloned()
                .collect();
            if group.len() > 1 {
                mirror_sinks.extend(group.iter().skip(1).cloned());
                if group.contains(&result.primary) {
                    result.primary = group[0].clone();
                }
                result.mirror_groups.push(group);
            }
        }
        for placement in &previous.placements {
            if active.contains(&placement.display)
                && active.contains(&placement.parent)
                && !mirror_sinks.contains(&placement.display)
                && !mirror_sinks.contains(&placement.parent)
            {
                result.placements.push(placement.clone());
            }
        }
    }
    if validate_extended(hardware, revision, &result).succeeded {
        return (result, RecoverySource::Previous);
    }
    result.placements.clear();
    let mut parent = result.primary.clone();
    for request in &result.displays {
        if !request.enabled
            || request.display == result.primary
            || mirror_sinks.contains(&request.display)
        {
            continue;
        }
        result.placements.push(DisplayPlacement {
            display: request.display.clone(),
            parent: parent.clone(),
            edge: LayoutEdge::Right,
            offset: 0,
        });
        parent = request.display.clone();
    }
    (result, RecoverySource::Previous)
}
