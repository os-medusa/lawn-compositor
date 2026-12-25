// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    callback_native_display_delegate::CallbackNativeDisplayDelegate,
    display_configuration_controller::DisplayConfigurationController,
    display_configuration_validator::validate_extended, display_manager::DisplayManager,
    display_preferences::DisplayPreferences, display_types::*,
    recommended_scale::recommended_scale,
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
pub struct DisplayTopologyCoordinator {
    manager: Rc<DisplayManager>,
    delegate: Rc<CallbackNativeDisplayDelegate>,
    controller: Rc<DisplayConfigurationController>,
    probe: Probe,
    preferences: DisplayPreferences,
    retry: Rc<Timer>,
    _operation_finished: Subscription,
    previous: RefCell<Option<AppliedConfiguration>>,
    pending: Cell<bool>,
    running: Cell<bool>,
    operation_token: RefCell<String>,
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
                    // Keep source operation-token publication after the caller's turn.
                    ev.post(move |_| {
                        let Some(this) = this.upgrade() else {
                            return;
                        };
                        if this.running.get() && *this.operation_token.borrow() == token {
                            this.running.set(false);
                            if !this.pending.get() {
                                this.controller.set_topology_pending(false);
                            }
                            this.reconciled.emit(succeeded);
                        }
                        if this.pending.get() {
                            let _ = this.retry.start_with(Duration::ZERO);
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
                pending: Cell::new(false),
                running: Cell::new(false),
                operation_token: RefCell::default(),
                attempts: Cell::new(0),
                revision: Cell::new(0),
                reconciled: Signal::default(),
            }
        })
    }
    pub fn invalidate(&self) {
        if !self.pending.get()
            && !self.running.get()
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
        self.pending.set(true);
        self.attempts.set(0);
        self.controller.set_topology_pending(true);
        self.delegate.invalidate_snapshots();
        if !self.retry.is_active() {
            let _ = self.retry.start_with(Duration::from_millis(100));
        }
    }
    fn candidate(&self, hardware: &HardwareSnapshot, revision: u64) -> DisplayConfiguration {
        if let Some(saved) = self.preferences.restore(hardware, revision, None)
            && validate_extended(hardware, revision, &saved).succeeded
        {
            return saved;
        }
        let mut result = DisplayConfiguration {
            base: DisplayConfigurationBase {
                compositor_instance_id: hardware.compositor_instance_id.clone(),
                topology_generation: hardware.topology_generation,
                applied_revision: revision,
            },
            ..Default::default()
        };
        let previous = self.previous.borrow().clone();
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
        self.preferences.restore_known_colors(hardware, &mut result);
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
            return result;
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
        result
    }
    fn run(&self) {
        if !self.pending.get() || self.running.get() || self.controller.busy() {
            return;
        }
        if let Some(applied) = self.manager.applied() {
            self.revision.set(self.revision.get().max(applied.revision));
        }
        let Some(hardware) = (self.probe)().filter(HardwareSnapshot::is_valid) else {
            self.attempts.set(self.attempts.get() + 1);
            if self.attempts.get() < 3 {
                let _ = self.retry.start_with(Duration::from_millis(250));
            } else {
                self.pending.set(false);
                self.controller.set_topology_pending(false);
                self.reconciled.emit(false);
            }
            return;
        };
        let revision = self.revision.get().wrapping_add(1);
        self.revision.set(revision);
        let request = self.candidate(&hardware, revision);
        if !self.manager.install_hardware(hardware.clone(), None) {
            self.reconciled.emit(false);
            return;
        }
        self.delegate.set_snapshot(hardware.clone());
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
        if !self.manager.install_applied(empty, None) {
            self.reconciled.emit(false);
            return;
        }
        self.pending.set(false);
        if hardware.displays.is_empty() {
            self.controller.set_topology_pending(false);
            self.reconciled.emit(true);
            return;
        }
        self.running.set(true);
        let operation = self.controller.apply(&request, "topology", -1);
        self.operation_token.replace(operation);
    }
}
