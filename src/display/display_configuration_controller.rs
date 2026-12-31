// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/display/resolution_notification_controller.h/.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    display_configuration_validator::{ValidationResult, validate_extended},
    display_configurator::DisplayConfigurator,
    display_manager::DisplayManager,
    display_preferences::DisplayPreferences,
    display_types::*,
    native_display_delegate::{NativeDisplayDelegate, PowerState},
    native_reprobe_rescue::ReprobeReceipt,
    recovery_intent::{RecoveryIntent, RecoverySource},
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    signal::{Signal, Subscription},
    timer::Timer,
    uuid::Uuid,
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
fn failure(code: DisplayErrorCode, message: &str) -> ConfigurationResult {
    ConfigurationResult {
        error: DisplayError {
            code,
            message: message.into(),
            affected_displays: vec![],
        },
        ..Default::default()
    }
}
fn with_error(error: DisplayError) -> ConfigurationResult {
    ConfigurationResult {
        error,
        ..Default::default()
    }
}
fn next_token(prefix: &str) -> String {
    format!("{prefix}-{}", Uuid::generate())
}
fn inherit_color(request: &mut DisplayConfiguration, applied: &AppliedConfiguration) {
    for entry in &mut request.displays {
        if entry.color.is_none()
            && let Some(snapshot) = applied
                .physical_displays
                .iter()
                .find(|snapshot| snapshot.session_id == entry.display)
        {
            entry.color = Some(snapshot.color);
        }
    }
}
// This is local operation intent, not a flag accepted from IPC.
#[derive(Clone)]
enum RequestKind {
    Layout,
    Color(DisplayId, OutputColorSettings),
    Automatic(RecoverySource, Option<ReprobeReceipt>),
}
#[derive(Clone)]
struct Preview {
    token: String,
    owner: String,
    requested: DisplayConfiguration,
    kind: RequestKind,
    rollback_request: DisplayConfiguration,
    rollback_applied: AppliedConfiguration,
    deadline_ms: i64,
}
pub struct DisplayConfigurationController {
    this: Weak<Self>,
    manager: Rc<DisplayManager>,
    delegate: Rc<dyn NativeDisplayDelegate>,
    configurator: Rc<DisplayConfigurator>,
    preferences: DisplayPreferences,
    preview_timer: Rc<Timer>,
    _hardware_invalidated: Subscription,
    preview: RefCell<Option<Preview>>,
    recovery_intent: RefCell<Option<RecoveryIntent>>,
    operation_active: Cell<bool>,
    topology_pending: Cell<bool>,
    hardware_epoch: Cell<u64>,
    pub operation_finished: Signal<(String, ConfigurationResult)>,
    pub preview_changed: Signal<(String, i64)>,
}
impl DisplayConfigurationController {
    pub fn new(
        ev: &Rc<EventLoop>,
        manager: Rc<DisplayManager>,
        delegate: Rc<dyn NativeDisplayDelegate>,
        preferences: DisplayPreferences,
    ) -> Rc<Self> {
        let configurator = DisplayConfigurator::new(delegate.clone());
        Rc::new_cyclic(|this: &Weak<Self>| {
            let timer = Timer::new(ev);
            timer.set_single_shot(true);
            let weak = this.clone();
            timer.on_timeout(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.start_revert(
                        DisplayErrorCode::Cancelled,
                        "Display preview timed out".into(),
                        String::new(),
                    );
                }
            });
            let weak = this.clone();
            let invalidated = delegate.hardware_invalidated().connect(move |generation| {
                if let Some(this) = weak.upgrade() {
                    this.hardware_invalidated(generation);
                }
            });
            Self {
                this: this.clone(),
                manager,
                delegate,
                configurator,
                preferences,
                preview_timer: timer,
                _hardware_invalidated: invalidated,
                preview: RefCell::default(),
                recovery_intent: RefCell::default(),
                operation_active: Cell::new(false),
                topology_pending: Cell::new(false),
                hardware_epoch: Cell::new(0),
                operation_finished: Signal::default(),
                preview_changed: Signal::default(),
            }
        })
    }
    pub fn recovery_state(&self) -> Option<AppliedConfiguration> {
        self.preview
            .borrow()
            .as_ref()
            .map(|preview| preview.rollback_applied.clone())
            .or_else(|| self.manager.applied())
    }
    pub(super) fn desired_recovery(
        &self,
        hardware: &HardwareSnapshot,
        revision: u64,
    ) -> Option<DisplayConfiguration> {
        self.recovery_intent
            .borrow()
            .as_ref()?
            .request(hardware, revision)
    }
    fn clear_recovery(&self, hardware: &HardwareSnapshot) {
        let matching = self
            .recovery_intent
            .borrow()
            .as_ref()
            .is_some_and(|i| i.matches(hardware));
        if matching {
            self.recovery_intent.take();
        }
    }
    fn supersede_recovery(&self, hardware: &HardwareSnapshot) {
        let matching = self
            .recovery_intent
            .borrow()
            .as_ref()
            .is_some_and(|intent| intent.overlaps(hardware));
        if matching {
            self.recovery_intent.take();
        }
    }
    /// Legacy HDR writes remain non-persistent. Update retained color only for
    /// the actual monitor in the same live snapshot, before publication.
    pub(crate) fn record_hdr_preference(
        &self,
        expected: &HardwareSnapshot,
        revision: u64,
        id: &DisplayId,
        enabled: bool,
    ) {
        if self.manager.hardware().as_ref() != Some(expected)
            || self
                .manager
                .applied()
                .is_none_or(|a| a.revision != revision)
        {
            return;
        }
        if let Some(intent) = self.recovery_intent.borrow_mut().as_mut() {
            intent.update_color(expected, id, |mut color| {
                color.hdr = enabled;
                color
            });
        }
        self.manager.record_hdr_preference(id, enabled);
    }
    pub fn set_topology_pending(&self, pending: bool) {
        self.topology_pending.set(pending);
    }
    pub fn busy(&self) -> bool {
        self.operation_active.get()
    }
    pub fn can_change_output_color_mode(&self) -> bool {
        !self.busy()
            && self.preview.borrow().is_none()
            && !self.topology_pending.get()
            && !self.manager.is_publishing()
    }
    pub fn current_request(&self) -> Option<DisplayConfiguration> {
        Some(Self::make_request(
            &self.manager.hardware()?,
            &self.manager.applied()?,
        ))
    }
    pub fn preview_token(&self) -> String {
        self.preview
            .borrow()
            .as_ref()
            .map_or(String::new(), |p| p.token.clone())
    }
    pub fn preview_deadline_ms(&self) -> i64 {
        self.preview.borrow().as_ref().map_or(0, |p| p.deadline_ms)
    }
    fn finish(&self, token: String, result: ConfigurationResult) {
        self.operation_active.set(false);
        self.operation_finished.emit((token, result));
    }
    fn reject(&self, token: &str, code: DisplayErrorCode, message: &str) {
        self.operation_finished
            .emit((token.into(), failure(code, message)));
    }
    pub fn test(&self, request: &DisplayConfiguration) -> String {
        let token = next_token("test");
        if self.busy()
            || self.preview.borrow().is_some()
            || self.manager.is_publishing()
            || self.topology_pending.get()
        {
            self.reject(
                &token,
                DisplayErrorCode::Busy,
                "A display preview is active",
            );
            return token;
        }
        let Some(hardware) = self.manager.hardware() else {
            self.finish(
                token.clone(),
                failure(DisplayErrorCode::Unavailable, "No display hardware state"),
            );
            return token;
        };
        self.operation_active.set(true);
        let applied = self.manager.applied();
        let revision = applied.as_ref().map_or(0, |a| a.revision);
        let mut exact = request.clone();
        exact.allow_mode_fallback = false;
        if let Some(applied) = applied {
            inherit_color(&mut exact, &applied);
        }
        let weak = self.this.clone();
        let operation = token.clone();
        self.configurator.test(
            &hardware,
            revision,
            &exact,
            Box::new(move |result| {
                if let Some(this) = weak.upgrade() {
                    this.finish(operation, result);
                }
            }),
        );
        token
    }
    pub fn apply(&self, request: &DisplayConfiguration, owner: &str, timeout_ms: i32) -> String {
        if timeout_ms < 0 {
            let token = next_token("apply");
            self.reject(
                &token,
                DisplayErrorCode::InvalidLayout,
                "An explicit layout timeout cannot be negative",
            );
            return token;
        }
        self.apply_with_token(
            request,
            owner,
            timeout_ms,
            next_token("apply"),
            RequestKind::Layout,
        )
    }
    pub fn preview_color(
        &self,
        base: &DisplayConfigurationBase,
        owner: &str,
        id: DisplayId,
        color: OutputColorSettings,
    ) -> Result<String, DisplayError> {
        let Some(mut request) = self.current_request().filter(|r| r.base == *base) else {
            return Err(failure(
                DisplayErrorCode::StaleConfiguration,
                "Display configuration changed; refresh before applying",
            )
            .error);
        };
        let Some(entry) = request.displays.iter_mut().find(|d| d.display == id) else {
            return Err(failure(DisplayErrorCode::UnknownOutput, "No such physical output").error);
        };
        if !color.is_valid() {
            return Err(failure(
                DisplayErrorCode::UnsupportedProperty,
                "Specify reference white of 80–400 cd/m²",
            )
            .error);
        }
        entry.color = Some(color);
        // Only the color delta is persisted if this factual preview is confirmed.
        Ok(self.apply_with_token(
            &request,
            owner,
            15_000,
            next_token("apply"),
            RequestKind::Color(id, color),
        ))
    }
    pub(super) fn restore_startup(&self, request: &DisplayConfiguration) -> String {
        self.apply_with_token(
            request,
            "topology",
            -1,
            next_token("apply"),
            RequestKind::Automatic(RecoverySource::Startup, None),
        )
    }
    // Reconciliation must own the operation before even a synchronous rejection
    // can publish its receipt and a subscriber can dispatch the event loop.
    pub(super) fn apply_topology(
        &self,
        request: &DisplayConfiguration,
        source: RecoverySource,
        reprobe: Option<ReprobeReceipt>,
        register: impl FnOnce(&str),
    ) {
        let token = next_token("apply");
        register(&token);
        self.apply_with_token(
            request,
            "topology",
            -1,
            token,
            RequestKind::Automatic(source, reprobe),
        );
    }
    fn apply_with_token(
        &self,
        request: &DisplayConfiguration,
        owner: &str,
        timeout_ms: i32,
        token: String,
        kind: RequestKind,
    ) -> String {
        let automatic = matches!(kind, RequestKind::Automatic(..));
        if self.busy()
            || self.preview.borrow().is_some()
            || self.manager.is_publishing()
            || (self.topology_pending.get() && !automatic)
        {
            self.reject(
                &token,
                DisplayErrorCode::Busy,
                "A display transaction is active",
            );
            return token;
        }
        let (Some(hardware), Some(previous)) = (self.manager.hardware(), self.manager.applied())
        else {
            self.finish(
                token.clone(),
                failure(DisplayErrorCode::Unavailable, "No applied display state"),
            );
            return token;
        };
        let mut exact = request.clone();
        inherit_color(&mut exact, &previous);
        exact.allow_mode_fallback = automatic;
        let validated = validate_extended(&hardware, previous.revision, &exact);
        if !validated.succeeded {
            self.finish(token.clone(), with_error(validated.error));
            return token;
        }
        self.operation_active.set(true);
        let weak = self.this.clone();
        let operation = token.clone();
        let owner = owner.to_string();
        let epoch = self.hardware_epoch.get();
        let normalized = validated.normalized.clone();
        let hardware_copy = hardware.clone();
        let revision = previous.revision;
        let reprobe = match &kind {
            RequestKind::Automatic(_, reprobe) => reprobe.clone(),
            _ => None,
        };
        self.configurator.apply_reprobe(
            &hardware,
            revision,
            &normalized,
            reprobe,
            Box::new(move |mut result| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                if !result.succeeded {
                    this.finish(operation, result);
                    return;
                }
                let selected = result.selected.as_ref().map_or_else(
                    || validated.clone(),
                    |selected| validate_extended(&hardware_copy, previous.revision, selected),
                );
                if !selected.succeeded {
                    this.finish(operation, with_error(selected.error));
                    return;
                }
                let mut applied = if result.selected.is_some() {
                    Self::make_applied(&hardware_copy, &selected, previous.revision.wrapping_add(1))
                } else {
                    result.applied.clone().unwrap_or_else(|| {
                        Self::make_applied(
                            &hardware_copy,
                            &selected,
                            previous.revision.wrapping_add(1),
                        )
                    })
                };
                if applied.revision <= previous.revision {
                    applied.revision = previous.revision.wrapping_add(1);
                }
                if let RequestKind::Automatic(source, _) = kind {
                    // Own the original desired layout before any manager
                    // subscriber can invalidate topology during publication.
                    if result.degraded
                        && RecoveryIntent::reduced(&validated.normalized, &selected.normalized)
                    {
                        let retain_existing = source == RecoverySource::Previous
                            && this
                                .recovery_intent
                                .borrow()
                                .as_ref()
                                .is_some_and(|i| i.matches(&hardware_copy));
                        if !retain_existing
                            && let Some(intent) =
                                RecoveryIntent::new(&hardware_copy, &validated.normalized)
                        {
                            this.recovery_intent.replace(Some(intent));
                        }
                    }
                    // A current full publication settles the intent. If a
                    // subscriber invalidates during publication, the older
                    // coordinator generation may still have A-only previous;
                    // keep the full intent for that replacement generation.
                    let settles =
                        !RecoveryIntent::reduced(&validated.normalized, &selected.normalized)
                            && (source == RecoverySource::Saved
                                || (source == RecoverySource::Retained && !result.degraded));
                    let mut error = DisplayError::default();
                    if !this
                        .manager
                        .install_applied(applied.clone(), Some(&mut error))
                    {
                        this.finish(operation, with_error(error));
                    } else {
                        result.applied = Some(applied);
                        if epoch != this.hardware_epoch.get() {
                            result.succeeded = false;
                            result.error = failure(
                                DisplayErrorCode::StaleConfiguration,
                                "Hardware changed during recovery publication",
                            )
                            .error;
                        } else if settles {
                            this.clear_recovery(&hardware_copy);
                        }
                        this.finish(operation, result);
                    }
                    return;
                }
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |time| time.as_millis().min(i64::MAX as u128) as i64);
                let preview = Preview {
                    token: next_token("preview"),
                    owner,
                    requested: validated.normalized.clone(),
                    kind,
                    rollback_request: Self::make_request(&hardware_copy, &previous),
                    rollback_applied: previous,
                    deadline_ms: now.saturating_add(i64::from(timeout_ms.max(1))),
                };
                let preview_token = preview.token.clone();
                let deadline = preview.deadline_ms;
                this.preview.replace(Some(preview));
                let mut error = DisplayError::default();
                if !this
                    .manager
                    .install_applied(applied.clone(), Some(&mut error))
                {
                    this.operation_active.set(false);
                    this.start_revert(error.code, error.message, operation);
                    return;
                }
                if epoch != this.hardware_epoch.get() {
                    this.preview.replace(None);
                    let mut result = failure(
                        DisplayErrorCode::StaleConfiguration,
                        "Hardware changed during publication",
                    );
                    result.applied = Some(applied);
                    this.finish(operation, result);
                    return;
                }
                if timeout_ms == 0 {
                    let saved = this.preview.borrow().as_ref().is_some_and(|preview| {
                        this.persist_preview(&hardware_copy, preview, &mut error)
                    });
                    if !saved {
                        this.operation_active.set(false);
                        this.start_revert(error.code, error.message, operation);
                        return;
                    }
                    this.preview.replace(None);
                    result.applied = Some(applied);
                    this.finish(operation, result);
                    return;
                }
                let _ = this
                    .preview_timer
                    .start_with(Duration::from_millis(timeout_ms.max(1) as u64));
                result.applied = Some(applied);
                this.operation_active.set(false);
                this.preview_changed.emit((preview_token, deadline));
                this.operation_finished.emit((operation, result));
            }),
        );
        token
    }
    fn persist_preview(
        &self,
        hardware: &HardwareSnapshot,
        preview: &Preview,
        error: &mut DisplayError,
    ) -> bool {
        match &preview.kind {
            RequestKind::Layout => {
                if !self
                    .preferences
                    .save(hardware, &preview.requested, Some(error))
                {
                    return false;
                }
                self.supersede_recovery(hardware);
                true
            }
            RequestKind::Color(id, color) => {
                if !self
                    .preferences
                    .save_color(hardware, id, *color, Some(error))
                {
                    return false;
                }
                if let Some(intent) = self.recovery_intent.borrow_mut().as_mut() {
                    intent.update_color(hardware, id, |_| *color);
                }
                true
            }
            RequestKind::Automatic(..) => unreachable!("automatic recovery has no user preview"),
        }
    }
    pub fn confirm(&self, token: &str, owner: &str) -> String {
        let operation = next_token("confirm");
        let preview = self.preview.borrow().clone();
        let Some(preview) = preview.filter(|p| p.token == token && p.owner == owner) else {
            self.reject(
                &operation,
                DisplayErrorCode::Cancelled,
                "The preview token is not owned by this client",
            );
            return operation;
        };
        if self.busy() {
            self.reject(
                &operation,
                DisplayErrorCode::Busy,
                "The display preview is being reverted",
            );
            return operation;
        }
        let mut error = DisplayError::default();
        if self
            .manager
            .hardware()
            .is_none_or(|hardware| !self.persist_preview(&hardware, &preview, &mut error))
        {
            self.finish(operation.clone(), with_error(error));
            return operation;
        }
        self.preview_timer.stop();
        self.preview.replace(None);
        self.preview_changed.emit((String::new(), 0));
        self.finish(
            operation.clone(),
            ConfigurationResult {
                succeeded: true,
                applied: self.manager.applied(),
                ..Default::default()
            },
        );
        operation
    }
    pub fn revert(&self, token: &str, owner: &str) -> String {
        if self
            .preview
            .borrow()
            .as_ref()
            .is_none_or(|p| p.token != token || p.owner != owner)
            || self.busy()
        {
            let operation = next_token("revert");
            if self.busy() {
                self.reject(
                    &operation,
                    DisplayErrorCode::Busy,
                    "The display preview is being reverted",
                );
            } else {
                self.reject(
                    &operation,
                    DisplayErrorCode::Cancelled,
                    "The preview token is not owned by this client",
                );
            }
            return operation;
        }
        self.start_revert(
            DisplayErrorCode::Cancelled,
            "Display preview reverted".into(),
            String::new(),
        )
    }
    fn start_revert(
        &self,
        reason: DisplayErrorCode,
        message: String,
        failed_operation: String,
    ) -> String {
        let preview = self.preview.borrow().clone();
        let Some(mut preview) = preview.filter(|_| !self.busy()) else {
            return String::new();
        };
        self.preview_timer.stop();
        let operation = if failed_operation.is_empty() {
            next_token("revert")
        } else {
            failed_operation.clone()
        };
        self.operation_active.set(true);
        let Some(hardware) = self.manager.hardware().filter(|hardware| {
            hardware.topology_generation == preview.rollback_applied.topology_generation
        }) else {
            self.preview.replace(None);
            self.preview_changed.emit((String::new(), 0));
            self.finish(
                operation.clone(),
                failure(
                    DisplayErrorCode::RevertFailed,
                    "Display topology changed during preview",
                ),
            );
            return operation;
        };
        let revision = self.manager.applied().map_or(0, |a| a.revision);
        preview.rollback_request.base.applied_revision = revision;
        preview.rollback_request.restoring_preview = true;
        let request = preview.rollback_request.clone();
        let weak = self.this.clone();
        let completion_token = operation.clone();
        self.configurator.apply(
            &hardware,
            revision,
            &request,
            Box::new(move |mut result| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                this.preview.replace(None);
                this.preview_changed.emit((String::new(), 0));
                if !result.succeeded {
                    result.error.code = DisplayErrorCode::RevertFailed;
                    this.finish(completion_token, result);
                    return;
                }
                let mut restored = preview.rollback_applied;
                restored.revision = this
                    .manager
                    .applied()
                    .map_or(restored.revision.wrapping_add(1), |a| {
                        a.revision.wrapping_add(1)
                    });
                let mut error = DisplayError::default();
                if !this
                    .manager
                    .install_applied(restored.clone(), Some(&mut error))
                {
                    this.finish(completion_token, with_error(error));
                    return;
                }
                this.finish(
                    completion_token,
                    ConfigurationResult {
                        succeeded: failed_operation.is_empty(),
                        error: DisplayError {
                            code: reason,
                            message,
                            affected_displays: vec![],
                        },
                        applied: Some(restored),
                        ..Default::default()
                    },
                );
            }),
        );
        operation
    }
    pub fn set_power(&self, displays: &[DisplayId], state: PowerState) -> String {
        let token = next_token("power");
        if self.busy()
            || self.preview.borrow().is_some()
            || self.manager.is_publishing()
            || self.topology_pending.get()
        {
            self.reject(
                &token,
                DisplayErrorCode::Busy,
                "A display transaction is active",
            );
            return token;
        }
        self.operation_active.set(true);
        let weak = self.this.clone();
        let operation = token.clone();
        self.delegate.set_display_power(
            displays,
            state,
            Box::new(move |result| {
                if let Some(this) = weak.upgrade() {
                    this.finish(operation, result);
                }
            }),
        );
        token
    }
    pub fn owner_disconnected(&self, owner: &str) {
        let owner_matches = self
            .preview
            .borrow()
            .as_ref()
            .is_some_and(|p| p.owner == owner);
        if owner_matches {
            self.start_revert(
                DisplayErrorCode::Cancelled,
                "Display client disconnected".into(),
                String::new(),
            );
        }
    }
    pub fn hardware_invalidated(&self, _generation: u64) {
        self.hardware_epoch
            .set(self.hardware_epoch.get().wrapping_add(1));
        self.preview_timer.stop();
        if self.preview.replace(None).is_some() {
            self.preview_changed.emit((String::new(), 0));
        }
    }
    fn make_applied(
        hardware: &HardwareSnapshot,
        validated: &ValidationResult,
        revision: u64,
    ) -> AppliedConfiguration {
        let mut applied = AppliedConfiguration {
            compositor_instance_id: hardware.compositor_instance_id.clone(),
            topology_generation: hardware.topology_generation,
            revision,
            physical_displays: hardware.displays.clone(),
            placements: validated.normalized.placements.clone(),
            ..Default::default()
        };
        for physical in &mut applied.physical_displays {
            for request in &validated.normalized.displays {
                if request.display == physical.session_id {
                    physical.current_mode = request.enabled.then(|| request.mode.clone());
                    if let Some(color) = request.color {
                        physical.color = color;
                    }
                }
            }
        }
        for request in &validated.normalized.displays {
            if !request.enabled {
                continue;
            }
            let mut destinations = vec![request.display.clone()];
            let mut destination_only = false;
            for group in &validated.normalized.mirror_groups {
                if group.first() == Some(&request.display) {
                    destinations = group.clone();
                } else if group.iter().skip(1).any(|id| id == &request.display) {
                    destination_only = true;
                }
            }
            if destination_only {
                continue;
            }
            let bounds = validated
                .logical_bounds
                .get(&request.display)
                .copied()
                .unwrap_or_default();
            let physical = hardware
                .displays
                .iter()
                .find(|physical| physical.session_id == request.display);
            applied.logical_displays.push(LogicalDisplay {
                id: request.display.clone(),
                destinations,
                wayland_name: physical.map_or_else(
                    || request.display.value().to_string(),
                    |p| p.connector_name.clone(),
                ),
                bounds,
                work_area: bounds,
                scale: request.scale,
                rotation: request.rotation,
                primary: request.display == validated.normalized.primary,
            });
        }
        applied
    }
    fn make_request(
        hardware: &HardwareSnapshot,
        applied: &AppliedConfiguration,
    ) -> DisplayConfiguration {
        let mut result = DisplayConfiguration {
            base: DisplayConfigurationBase {
                compositor_instance_id: hardware.compositor_instance_id.clone(),
                topology_generation: hardware.topology_generation,
                applied_revision: applied.revision,
            },
            placements: applied.placements.clone(),
            ..Default::default()
        };
        for physical in &applied.physical_displays {
            let logical = applied
                .logical_displays
                .iter()
                .find(|logical| logical.has_destination(&physical.session_id));
            let Some(mode) = physical
                .current_mode
                .clone()
                .or(physical.native_mode.clone())
            else {
                continue;
            };
            result.displays.push(DisplayRequest {
                display: physical.session_id.clone(),
                enabled: logical.is_some(),
                mode,
                scale: logical.map_or(Default::default(), |l| l.scale),
                rotation: logical.map_or(DisplayRotation::Normal, |l| l.rotation),
                color: Some(physical.color),
            });
            if let Some(logical) = logical.filter(|logical| logical.primary) {
                result.primary = logical.destinations.first().cloned().unwrap_or_default();
            }
        }
        for logical in &applied.logical_displays {
            if logical.destinations.len() > 1 {
                result.mirror_groups.push(logical.destinations.clone());
            }
        }
        result
    }
}

#[cfg(test)]
mod recovery_intent_tests {
    use super::*;
    use crate::{
        core::main_loop::MainLoop,
        display::callback_native_display_delegate::CallbackNativeDisplayDelegate,
    };
    use lawn_toolkit::base::geometry::Size;
    #[test]
    fn legacy_hdr_updates_matching_intent_before_publication_and_never_uses_stale_receipt() {
        let main = MainLoop::new().unwrap();
        let mode = DisplayMode {
            pixel_size: Size::new(1920, 1080),
            refresh_millihz: 60_000,
            pixel_clock_khz: 148500,
            horizontal_total: 2200,
            vertical_total: 1125,
            name: "mode".into(),
            ..Default::default()
        };
        let a = DisplayId::new("a");
        let hw = HardwareSnapshot {
            compositor_instance_id: "instance".into(),
            seat_id: "seat0".into(),
            topology_generation: 1,
            displays: vec![DisplaySnapshot {
                session_id: a.clone(),
                persistent_key: "display-a".into(),
                port_key: "port-a".into(),
                connector_name: "DP-1".into(),
                device_path: "card0".into(),
                physical_size_mm: Size::new(600, 340),
                modes: vec![mode.clone()],
                ..Default::default()
            }],
        };
        let manager = Rc::new(DisplayManager::default());
        assert!(manager.install_hardware(hw.clone(), None));
        assert!(manager.install_applied(
            AppliedConfiguration {
                compositor_instance_id: hw.compositor_instance_id.clone(),
                topology_generation: 1,
                revision: 1,
                physical_displays: hw.displays.clone(),
                ..Default::default()
            },
            None
        ));
        let native =
            CallbackNativeDisplayDelegate::new(main.event_loop(), hw.clone(), None, None, None);
        let controller = DisplayConfigurationController::new(
            main.event_loop(),
            manager.clone(),
            native,
            DisplayPreferences::new("/dev/null".into()),
        );
        let desired = DisplayConfiguration {
            base: DisplayConfigurationBase {
                compositor_instance_id: hw.compositor_instance_id.clone(),
                topology_generation: 1,
                applied_revision: 1,
            },
            primary: a.clone(),
            displays: vec![DisplayRequest {
                display: a.clone(),
                mode,
                color: Some(OutputColorSettings {
                    hdr: false,
                    reference_white: 250,
                }),
                ..Default::default()
            }],
            ..Default::default()
        };
        controller
            .recovery_intent
            .replace(RecoveryIntent::new(&hw, &desired));
        let applied_color = || manager.applied().unwrap().physical_displays[0].color;
        let desired_color = || {
            controller
                .recovery_intent
                .borrow()
                .as_ref()
                .unwrap()
                .request(&hw, 1)
                .unwrap()
                .displays[0]
                .color
                .unwrap()
        };
        controller.record_hdr_preference(&hw, 0, &a, true);
        let mut wrong = hw.clone();
        wrong.displays[0].persistent_key = "different-monitor".into();
        controller.record_hdr_preference(&wrong, 1, &a, true);
        assert!(!desired_color().hdr && !applied_color().hdr);
        let notified = Rc::new(Cell::new(false));
        let _sub = manager.displays_changed.connect({
            let controller = controller.clone();
            let hw = hw.clone();
            let notified = notified.clone();
            move |_| {
                assert!(
                    controller.desired_recovery(&hw, 2).unwrap().displays[0]
                        .color
                        .unwrap()
                        .hdr
                );
                notified.set(true);
            }
        });
        controller.record_hdr_preference(&hw, 1, &a, true);
        assert!(notified.get());
        assert_eq!(
            desired_color(),
            OutputColorSettings {
                hdr: true,
                reference_white: 250
            }
        );
        assert!(applied_color().hdr);
    }
}
