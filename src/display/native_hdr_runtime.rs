// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source DisplayRuntime HDR state, secure scanout and Night Light policy.
//! The pinned source suspends PQ once on the first non-neutral SDR tint;
//! it never sends an SDR CTM or gamma ramp to a live HDR signal.
use super::{
    display_manager::DisplayManager,
    display_types::{AppliedConfiguration, DisplayId},
    hdr_state::{HdrOutputState, HdrRequestResult, HdrStatus},
    native_configuration::{NativeConfigurationOptions, NativeModeChange},
    native_exact_configuration::{
        NativeColorPowerPolicy, NativeOutputState, independent_color_routes, native_output_states,
    },
};
use crate::{
    backend::drm::{
        drm_commit_coordinator::{DrmCommitStatus, drm_commit_message},
        drm_output_configuration::GroupedConfigurationResult,
    },
    core::{
        native_session_runtime::NativeBackendSession, session_policies::SecurePresentationRuntime,
    },
    render::color_transform::ColorTransform,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HdrNote {
    pub status: HdrStatus,
    pub detail: String,
}
/// Native source actions are synchronous, also allowing the original policy
/// to be tested with a controlled link/transaction result.
pub trait NativeHdrBackend {
    fn states(&self) -> Vec<NativeOutputState>;
    fn applied(&self) -> Option<AppliedConfiguration>;
    fn configure(
        &self,
        change: NativeModeChange,
        options: NativeConfigurationOptions,
    ) -> GroupedConfigurationResult;
    fn set_tint(&self, id: &DisplayId, transform: ColorTransform);
    fn set_secure(&self, secure: bool);
    fn color_changed(&self);
    fn require_recovery(&self);
}
pub struct NativeHdrBackendRef<'a> {
    pub backend: &'a NativeBackendSession,
    pub manager: &'a DisplayManager,
    pub color_changed: Option<&'a dyn Fn()>,
}
impl NativeHdrBackend for NativeHdrBackendRef<'_> {
    fn states(&self) -> Vec<NativeOutputState> {
        native_output_states(&self.backend.runtime.outputs).unwrap_or_default()
    }
    fn applied(&self) -> Option<AppliedConfiguration> {
        self.manager.applied()
    }
    fn configure(
        &self,
        change: NativeModeChange,
        options: NativeConfigurationOptions,
    ) -> GroupedConfigurationResult {
        self.backend.configure_native_modes(&[change], options)
    }
    fn set_tint(&self, id: &DisplayId, transform: ColorTransform) {
        if let Some(head) = self
            .backend
            .runtime
            .outputs
            .heads()
            .into_iter()
            .find(|head| head.output.binding.model().display_id == id.value())
        {
            head.output.runtime.set_color_transform(transform);
        }
    }
    fn set_secure(&self, secure: bool) {
        self.backend.runtime.outputs.set_secure_scanout(secure);
    }
    fn color_changed(&self) {
        if let Some(changed) = self.color_changed {
            changed();
        }
    }
    fn require_recovery(&self) {
        if let Some(hardware) = self.manager.hardware() {
            self.manager.clear_applied(hardware.topology_generation);
        }
        // The grouped native backend already emits invalidation on rollback failure.
    }
}
impl NativeColorPowerPolicy {
    fn hdr_options(&self) -> NativeConfigurationOptions {
        NativeConfigurationOptions {
            linear_buffers: self.linear_buffers,
            keep_carried_frame: self.keep_carried_frame,
            carry_over_while_secure: self.carry_over_while_secure,
            ..Default::default()
        }
    }
    fn hdr_enable_blocker(
        &self,
        backend: &impl NativeHdrBackend,
        id: &DisplayId,
        output: Option<&NativeOutputState>,
    ) -> String {
        if !self.experimental_hdr_enabled {
            return "A renderer with managed color and the Wayland color-management protocol is required".into();
        }
        let (Some(output), Some(applied)) = (output, backend.applied()) else {
            return "A committed native display configuration is required".into();
        };
        let Some(logical) = applied
            .logical_displays
            .iter()
            .find(|logical| logical.has_destination(id))
        else {
            return "Enable the selected display before changing its HDR transport".into();
        };
        if logical.destinations.len() > 1
            && !independent_color_routes(&backend.states(), &logical.destinations)
        {
            return "HDR cloning requires independently rendered native outputs on one GPU".into();
        }
        if self.secure_scanout || self.startup_cover_showing {
            return "Unlock the desktop and wait for startup to finish before enabling HDR".into();
        }
        if !output.enabled || output.blanked || self.is_powered_off(id) {
            return "Wake the display before enabling HDR".into();
        }
        if !self.color_transform.is_identity() {
            return "Turn off Night Light before enabling HDR".into();
        }
        String::new()
    }
    pub fn hdr_state(&self, backend: &impl NativeHdrBackend, id: &DisplayId) -> HdrOutputState {
        let states = backend.states();
        let output = states.iter().find(|output| &output.id == id);
        let applied = backend.applied();
        let mut state = HdrOutputState::default();
        state.supported = output.is_some_and(|output| output.supports_hdr);
        state.active = output.is_some_and(|output| output.hdr_active) && applied.is_some();
        state.requested = state.active;
        if let Some(output) = output {
            state.reference_white =
                (output.reference_white as f32).min(output.peak_luminance) as i32;
            if state.supported || state.active {
                state.peak_luminance = output.peak_luminance as i32;
            }
            state.scanout_bits_per_channel = if state.active { 10 } else { 0 };
            if let Some(applied) = &applied {
                state.requested |= applied
                    .physical_displays
                    .iter()
                    .any(|snapshot| &snapshot.session_id == id && snapshot.color.hdr);
            }
        }
        if let Some(note) = self.hdr_notes.get(id) {
            state.status = note.status;
            state.detail = note.detail.clone();
        } else if state.active {
            state.status = HdrStatus::Active;
            state.detail = "PQ/BT.2020 signaling and a 10-bit scanout framebuffer committed".into();
        } else if state.supported {
            state.status = HdrStatus::Off;
            state.detail = self.hdr_enable_blocker(backend, id, output);
        } else {
            state.detail = if output.is_some() {
                "No verified HDR10 connector, plane, and renderer combination"
            } else {
                "HDR is unavailable on this backend"
            }
            .into();
        }
        state
    }
    pub fn set_hdr_enabled(
        &mut self,
        backend: &impl NativeHdrBackend,
        id: &DisplayId,
        enabled: bool,
    ) -> HdrRequestResult {
        let mut state = self.hdr_state(backend, id);
        let Some(output) = backend.states().into_iter().find(|out| &out.id == id) else {
            return HdrRequestResult {
                accepted: false,
                state,
            };
        };
        if output.hdr_active == enabled {
            if !enabled {
                self.suspended_color.remove(id);
                self.hdr_notes.remove(id);
                state = self.hdr_state(backend, id);
            }
            return HdrRequestResult {
                accepted: true,
                state,
            };
        }
        if enabled {
            if !state.supported {
                return HdrRequestResult {
                    accepted: false,
                    state,
                };
            }
            let blocker = self.hdr_enable_blocker(backend, id, Some(&output));
            if !blocker.is_empty() {
                state.detail = blocker;
                return HdrRequestResult {
                    accepted: false,
                    state,
                };
            }
        }
        self.change_hdr(backend, id, &output, enabled)
    }
    fn change_hdr(
        &mut self,
        backend: &impl NativeHdrBackend,
        id: &DisplayId,
        output: &NativeOutputState,
        enabled: bool,
    ) -> HdrRequestResult {
        let result = backend.configure(
            NativeModeChange {
                display: id.clone(),
                mode: output.mode,
                enabled: output.enabled,
                blanked: output.blanked,
                hdr: enabled,
                reference_white: output.reference_white,
            },
            self.hdr_options(),
        );
        if !result.succeeded() {
            let uncertain = result.status == DrmCommitStatus::RollbackFailed;
            let reverted = enabled
                && !backend.states().iter().any(|s| &s.id == id && s.hdr_active)
                && !uncertain;
            let mut diagnostic = drm_commit_message(result.status).to_owned();
            if !result.detail.is_empty() {
                diagnostic.push_str(": ");
                diagnostic.push_str(&result.detail);
            }
            if uncertain {
                backend.require_recovery();
                diagnostic.push_str("; native display recovery was requested");
            } else if reverted {
                diagnostic.push_str("; the display stayed in SDR");
            }
            self.hdr_notes.insert(
                id.clone(),
                HdrNote {
                    status: if reverted {
                        HdrStatus::Reverted
                    } else {
                        HdrStatus::Failed
                    },
                    detail: diagnostic,
                },
            );
            return HdrRequestResult {
                accepted: false,
                state: self.hdr_state(backend, id),
            };
        }
        self.hdr_notes.remove(id);
        if !enabled {
            backend.set_tint(id, self.color_transform);
        }
        backend.color_changed();
        let accepted = backend
            .states()
            .iter()
            .any(|s| &s.id == id && s.hdr_active == enabled);
        HdrRequestResult {
            accepted,
            state: self.hdr_state(backend, id),
        }
    }
    /// Source DisplayRuntime::bindFrames recovery after three real HDR
    /// rendering/commit failures. Caller has revalidated the route receipt.
    /// A failed SDR transaction requests native topology recovery at the
    /// owner; a successful one is not a user preference change.
    pub fn hdr_render_failed(
        &mut self,
        backend: &impl NativeHdrBackend,
        id: &DisplayId,
    ) -> Option<bool> {
        let output = backend
            .states()
            .into_iter()
            .find(|s| &s.id == id && s.hdr_active)?;
        let accepted = self.change_hdr(backend, id, &output, false).accepted;
        if accepted {
            self.hdr_notes.insert(
                id.clone(),
                HdrNote {
                    status: HdrStatus::Reverted,
                    detail: "HDR frame submission failed; restored SDR".into(),
                },
            );
        }
        Some(accepted)
    }
    pub fn set_secure_scanout(&mut self, backend: &impl NativeHdrBackend, secure: bool) {
        if self.secure_scanout == secure {
            return;
        }
        self.secure_scanout = secure;
        backend.color_changed();
        backend.set_secure(secure);
        if secure {
            for output in backend
                .states()
                .into_iter()
                .filter(|output| output.hdr_active)
            {
                if self
                    .change_hdr(backend, &output.id, &output, false)
                    .accepted
                {
                    self.suspended_color.insert(output.id.clone());
                    self.hdr_notes.insert(
                        output.id,
                        HdrNote {
                            status: HdrStatus::Reverted,
                            detail: "HDR is suspended while the session is locked".into(),
                        },
                    );
                }
            }
        } else {
            self.restore_suspended_color(backend);
        }
    }
    pub fn restore_suspended_color(&mut self, backend: &impl NativeHdrBackend) {
        if self.secure_scanout
            || !self.color_transform.is_identity()
            || backend.applied().is_none()
            || self.startup_cover_showing
        {
            return;
        }
        for id in self.suspended_color.iter().cloned().collect::<Vec<_>>() {
            if self.is_powered_off(&id) || !backend.states().iter().any(|output| output.id == id) {
                continue;
            }
            self.suspended_color.remove(&id); // source: never spin after a failed link/allocation.
            let result = self.set_hdr_enabled(backend, &id, true);
            if !result.accepted {
                self.hdr_notes.insert(
                    id,
                    HdrNote {
                        status: HdrStatus::Reverted,
                        detail: format!("HDR could not be restored: {}", result.state.detail),
                    },
                );
            }
        }
    }
    pub fn set_color_transform(
        &mut self,
        backend: &impl NativeHdrBackend,
        transform: ColorTransform,
    ) {
        let was_neutral = self.color_transform.is_identity();
        self.color_transform = transform;
        if was_neutral && !transform.is_identity() {
            for output in backend
                .states()
                .into_iter()
                .filter(|output| output.hdr_active)
            {
                if self
                    .change_hdr(backend, &output.id, &output, false)
                    .accepted
                {
                    self.suspended_color.insert(output.id.clone());
                    self.hdr_notes.insert(
                        output.id,
                        HdrNote {
                            status: HdrStatus::Reverted,
                            detail: "HDR is suspended while Night Light is active".into(),
                        },
                    );
                }
            }
        }
        for output in backend.states() {
            if !output.hdr_active {
                backend.set_tint(&output.id, transform);
            }
        }
        if !was_neutral && transform.is_identity() {
            self.restore_suspended_color(backend);
        }
        if was_neutral != transform.is_identity() {
            backend.color_changed();
        }
    }
}
