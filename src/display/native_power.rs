// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source DisplayRuntime::setPower. Off/suspend changes only the affected
//! active routes, retains layout and uses source global-idle wake policy.
use super::{
    display_manager::DisplayManager,
    display_types::{
        AppliedConfiguration, ConfigurationResult, DisplayError, DisplayErrorCode, DisplayId,
    },
    hdr_state::HdrStatus,
    native_configuration::{NativeConfigurationOptions, NativeModeChange},
    native_display_delegate::PowerState,
    native_exact_configuration::{
        NativeColorPowerPolicy, NativeOutputState, exact_native_mode, native_output_states,
    },
    native_hdr_runtime::{HdrNote, NativeHdrBackendRef},
};
use crate::{
    backend::drm::drm_commit_coordinator::{DrmCommitStatus, drm_commit_message},
    core::native_session_runtime::NativeBackendSession,
};
use std::collections::{BTreeMap, BTreeSet};

pub struct NativePowerPlan {
    pub next: BTreeMap<DisplayId, PowerState>,
    pub wake_on_input: BTreeSet<DisplayId>,
    pub changed_active: BTreeSet<DisplayId>,
    pub changes: Vec<NativeModeChange>,
    pub lock_last_lit: bool,
    pub any_will_be_on: bool,
}
fn error(
    code: DisplayErrorCode,
    message: impl Into<String>,
    affected_displays: Vec<DisplayId>,
) -> DisplayError {
    DisplayError {
        code,
        message: message.into(),
        affected_displays,
    }
}
fn failure(error: DisplayError) -> ConfigurationResult {
    ConfigurationResult {
        error,
        ..Default::default()
    }
}
/// Source request planning. On a logical output, only destinations whose
/// active power state changes enter the native configuration batch.
pub fn plan_native_power(
    applied: &AppliedConfiguration,
    states: &[NativeOutputState],
    policy: &NativeColorPowerPolicy,
    displays: &[DisplayId],
    state: PowerState,
) -> Result<NativePowerPlan, DisplayError> {
    use DisplayErrorCode::*;
    for id in displays {
        if !applied
            .physical_displays
            .iter()
            .any(|physical| &physical.session_id == id)
        {
            return Err(error(
                UnknownOutput,
                "Unknown power target",
                vec![id.clone()],
            ));
        }
    }
    let mut next = policy.power_states.clone();
    let mut wake = policy.wake_on_input.clone();
    for physical in &applied.physical_displays {
        let id = &physical.session_id;
        if displays.is_empty() || displays.contains(id) {
            next.insert(id.clone(), state);
            // Explicit per-head requests supersede global idle wake even
            // if that destination was already powered down.
            if state == PowerState::On || !displays.is_empty() {
                wake.remove(id);
            } else if !policy.is_powered_off(id) {
                wake.insert(id.clone());
            }
        }
    }
    let will_be_on = |id: &DisplayId| next.get(id).is_none_or(|state| *state == PowerState::On);
    let mut changed_active = BTreeSet::new();
    let (mut any_was_on, mut any_will_be_on) = (false, false);
    for logical in &applied.logical_displays {
        for id in &logical.destinations {
            let was_on = !policy.is_powered_off(id);
            let will = will_be_on(id);
            any_was_on |= was_on;
            any_will_be_on |= will;
            if was_on != will {
                changed_active.insert(id.clone());
            }
        }
    }
    let mut changes = Vec::new();
    for output in states {
        if !changed_active.contains(&output.id) {
            continue;
        }
        let mut mode = output.mode;
        if let Some(physical) = applied
            .physical_displays
            .iter()
            .find(|p| p.session_id == output.id)
        {
            if let Some(current) = &physical.current_mode {
                mode = output
                    .modes
                    .iter()
                    .copied()
                    .find(|native| exact_native_mode(*native, current))
                    .ok_or_else(|| {
                        error(
                            UnsupportedMode,
                            "The applied native mode is unavailable",
                            vec![output.id.clone()],
                        )
                    })?;
            }
        }
        let off = !will_be_on(&output.id);
        let blanked = off && matches!(output.driver.as_str(), "virtio_gpu" | "vmwgfx" | "qxl");
        changes.push(NativeModeChange {
            display: output.id.clone(),
            mode,
            enabled: !off || blanked,
            blanked,
            hdr: false,
            reference_white: output.reference_white,
        });
    }
    Ok(NativePowerPlan {
        next,
        wake_on_input: wake,
        changed_active,
        changes,
        lock_last_lit: any_was_on && !any_will_be_on,
        any_will_be_on,
    })
}
/// Source DisplayRuntime::reprobe policy after all new native routes are
/// bound: a disconnected display must never be targeted by future idle wake.
pub fn reconcile_reprobed_policy(
    policy: &mut NativeColorPowerPolicy,
    hardware: &super::display_types::HardwareSnapshot,
    hdr_before: &[DisplayId],
) {
    let present: BTreeSet<_> = hardware
        .displays
        .iter()
        .map(|display| display.session_id.clone())
        .collect();
    for id in hdr_before {
        if present.contains(id) {
            policy.hdr_notes.insert(
                id.clone(),
                HdrNote {
                    status: HdrStatus::Reverted,
                    detail: "HDR was cleared by a display reprobe".into(),
                },
            );
        }
    }
    policy.power_states.retain(|id, _| present.contains(id));
    policy.hdr_notes.retain(|id, _| present.contains(id));
    policy.suspended_color.clear();
    policy.wake_on_input.retain(|id| present.contains(id));
    policy.linear_buffers = false;
    policy.route_alternatives.clear();
}

impl NativeColorPowerPolicy {
    /// Source KMS power operation. Power/idle state changes only on success;
    /// the owner emits output-color/lit/cursor updates and gated suspended-HDR
    /// restoration after releasing the mutable policy borrow.
    pub fn set_power(
        &mut self,
        backend: &NativeBackendSession,
        manager: &DisplayManager,
        displays: &[DisplayId],
        state: PowerState,
        color_changed: Option<&dyn Fn()>,
    ) -> ConfigurationResult {
        use DisplayErrorCode::*;
        let Some(applied) = manager.applied() else {
            return failure(error(Unavailable, "No applied display state", vec![]));
        };
        let mut states = match native_output_states(&backend.runtime.outputs) {
            Ok(states) => states,
            Err(error) => return failure(error),
        };
        let mut plan = match plan_native_power(&applied, &states, self, displays, state) {
            Ok(plan) => plan,
            Err(error) => return failure(error),
        };
        if plan.lock_last_lit {
            if let Err(err) = backend.runtime.lock_for_power() {
                return failure(error(Busy, err.to_string(), vec![]));
            }
            self.secure_scanout = backend.runtime.session_blocked();
            states = match native_output_states(&backend.runtime.outputs) {
                Ok(states) => states,
                Err(error) => return failure(error),
            };
            plan = match plan_native_power(&applied, &states, self, displays, state) {
                Ok(plan) => plan,
                Err(error) => return failure(error),
            };
        }
        if !plan.changed_active.is_empty() {
            let hdr_before: Vec<_> = states
                .iter()
                .filter(|output| output.hdr_active)
                .map(|output| output.id.clone())
                .collect();
            let result = backend.configure_native_modes(
                &plan.changes,
                NativeConfigurationOptions {
                    linear_buffers: self.linear_buffers,
                    keep_carried_frame: self.keep_carried_frame,
                    carry_over_while_secure: self.carry_over_while_secure,
                    ..Default::default()
                },
            );
            if !result.succeeded() {
                if result.status == DrmCommitStatus::RollbackFailed {
                    manager.clear_applied(applied.topology_generation);
                }
                let status = if result.status == DrmCommitStatus::RollbackFailed {
                    RevertFailed
                } else {
                    CommitFailed
                };
                let mut message = drm_commit_message(result.status).to_owned();
                if !result.detail.is_empty() {
                    message.push_str(": ");
                    message.push_str(&result.detail);
                }
                return failure(error(status, message, vec![]));
            }
            for id in hdr_before {
                if plan.changed_active.contains(&id)
                    && plan
                        .next
                        .get(&id)
                        .is_some_and(|state| *state != PowerState::On)
                {
                    self.suspended_color.insert(id.clone());
                }
                if let Some(head) = backend
                    .runtime
                    .outputs
                    .heads()
                    .into_iter()
                    .find(|h| h.output.binding.model().display_id == id.value())
                {
                    if head
                        .output
                        .runtime
                        .inspect(|driver| !driver.hdr_active())
                        .unwrap_or(false)
                    {
                        self.hdr_notes.insert(
                            id,
                            HdrNote {
                                status: HdrStatus::Reverted,
                                detail: "HDR is suspended while the display is powered down".into(),
                            },
                        );
                        head.output
                            .runtime
                            .set_color_transform(self.color_transform);
                    }
                }
            }
        }
        self.power_states = plan.next;
        self.wake_on_input = plan.wake_on_input;
        if !plan.changed_active.is_empty() {
            if let Some(changed) = color_changed {
                changed();
            }
        }
        if state == PowerState::On {
            self.restore_suspended_color(&NativeHdrBackendRef {
                backend,
                manager,
                color_changed,
            });
        }
        if !plan.changed_active.is_empty() {
            if !plan.any_will_be_on {
                backend.runtime.retire_closing();
            }
            if self.secure_scanout {
                backend.runtime.acknowledge_secure_dark_outputs();
            }
        }
        ConfigurationResult {
            succeeded: true,
            applied: Some(applied),
            ..Default::default()
        }
    }
}
