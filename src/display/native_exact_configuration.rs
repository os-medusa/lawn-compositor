//! Source DisplayRuntime::configureExact: translate validated logical
//! requests to actual DRM modes and color/power policy before configuring.
use super::{
    display_configuration_validator::validate_extended,
    display_manager::DisplayManager,
    display_types::{
        AppliedConfiguration, ConfigurationResult, DisplayConfiguration, DisplayError,
        DisplayErrorCode, DisplayId, DisplayMode, HardwareSnapshot, OutputColorSettings,
    },
    native_configuration::{NativeConfigurationOptions, NativeModeChange},
    native_display_delegate::{ConfigureMode, ConfigureOperation, PowerState},
    native_hdr_runtime::HdrNote,
    native_initial_outputs::{NativeBoundHead, NativeInitialOutputs},
    native_reprobe_rescue::RescueReceipt,
};
use crate::{
    backend::drm::{
        drm_commit_coordinator::{DrmCommitStatus, drm_commit_message},
        drm_output_runtime::OutputConfigurationFacts,
    },
    core::native_session_runtime::NativeBackendSession,
    render::color_transform::ColorTransform,
};
use lawn_toolkit::base::geometry::Size;
use smithay::reexports::drm::control::Mode;
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

#[derive(Clone)]
pub struct NativeOutputState {
    pub id: DisplayId,
    pub device_path: String,
    pub driver: String,
    pub foreign_renderer: bool,
    pub crtc: u32,
    pub mode: Mode,
    pub modes: Vec<Mode>,
    pub enabled: bool,
    pub blanked: bool,
    pub hdr_active: bool,
    pub reference_white: i32,
    pub supports_hdr: bool,
    pub peak_luminance: f32,
}
/// Live policy consumers retain their existing inspect-and-service behavior.
pub fn native_output_states(
    outputs: &NativeInitialOutputs,
) -> Result<Vec<NativeOutputState>, DisplayError> {
    initial_native_output_states(&outputs.heads(), ConfigureMode::Commit)
}

/// Only the initial TEST_ONLY facts read is passive. Route inspection and
/// the grouped atomic test later in the transaction are separate steps.
pub(crate) fn initial_native_output_states(
    heads: &[Rc<NativeBoundHead>],
    mode: ConfigureMode,
) -> Result<Vec<NativeOutputState>, DisplayError> {
    heads
        .iter()
        .map(|head| {
            let id = DisplayId::new(head.output.binding.model().display_id);
            let busy = || {
                error(
                    DisplayErrorCode::Busy,
                    "Native output is busy",
                    vec![id.clone()],
                )
            };
            let config = head.config.try_borrow().map_err(|_| busy())?;
            let runtime = &head.output.runtime;
            let facts = match mode {
                ConfigureMode::TestOnly => runtime.peek_configuration_facts(),
                ConfigureMode::Commit => runtime.inspect(OutputConfigurationFacts::read),
            }
            .map_err(|_| busy())?;
            Ok(NativeOutputState {
                id,
                device_path: head.device.path.clone(),
                driver: head.device.driver.clone(),
                foreign_renderer: head.device.foreign_renderer,
                crtc: config.scanout.crtc_id,
                mode: config.mode,
                modes: config.modes.clone(),
                enabled: facts.enabled,
                blanked: facts.blanked,
                hdr_active: facts.hdr_active,
                reference_white: facts.reference_white,
                supports_hdr: head.output.native_hdr.as_ref().is_some_and(|h| h.supported),
                peak_luminance: head
                    .output
                    .native_hdr
                    .as_ref()
                    .map_or(1000., |h| h.peak_luminance),
            })
        })
        .collect()
}
#[derive(Default)]
pub struct NativeColorPowerPolicy {
    pub power_states: BTreeMap<DisplayId, PowerState>,
    pub wake_on_input: BTreeSet<DisplayId>,
    pub suspended_color: BTreeSet<DisplayId>,
    pub hdr_notes: BTreeMap<DisplayId, HdrNote>,
    pub experimental_hdr_enabled: bool,
    pub secure_scanout: bool,
    pub startup_cover_showing: bool,
    pub startup_color_pending: bool,
    pub color_transform: ColorTransform,
    pub carry_over_while_secure: bool,
    pub keep_carried_frame: bool,
    pub linear_buffers: bool,
    pub route_alternatives: BTreeMap<String, i32>,
}
pub struct NativeExactPlan {
    pub changes: Vec<NativeModeChange>,
    pub layout_changed: bool,
    pub deferred_hdr: BTreeSet<DisplayId>,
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
fn geometry(mode: Mode) -> Size {
    let (w, h) = mode.size();
    Size::new(i32::from(w), i32::from(h))
}
pub(crate) fn exact_native_mode(native: Mode, requested: &DisplayMode) -> bool {
    let raw: drm_ffi::drm_mode_modeinfo = native.into();
    geometry(native) == requested.pixel_size
        && raw.clock as i32 == requested.pixel_clock_khz
        && i32::from(raw.htotal) == requested.horizontal_total
        && i32::from(raw.vtotal) == requested.vertical_total
        && raw.flags == requested.flags
}
fn same_native_timing(a: Mode, b: Mode) -> bool {
    let a: drm_ffi::drm_mode_modeinfo = a.into();
    let b: drm_ffi::drm_mode_modeinfo = b.into();
    a.clock == b.clock && a.flags == b.flags && a.htotal == b.htotal && a.vtotal == b.vtotal
}
pub fn independent_color_routes(states: &[NativeOutputState], destinations: &[DisplayId]) -> bool {
    let mut device = None;
    let mut crtcs = BTreeSet::new();
    for id in destinations {
        let Some(output) = states.iter().find(|output| &output.id == id) else {
            return false;
        };
        if output.foreign_renderer
            || device.is_some_and(|device| device != &output.device_path)
            || !crtcs.insert(output.crtc)
        {
            return false;
        }
        device = Some(&output.device_path);
    }
    true
}

/// Exact source configure policy. Geometry-only logical scale/rotation does
/// not recreate native scanout targets; color-only changes leave other heads.
pub fn plan_exact_native_configuration(
    hardware: &HardwareSnapshot,
    applied: Option<&AppliedConfiguration>,
    configuration: &DisplayConfiguration,
    states: &[NativeOutputState],
    policy: &NativeColorPowerPolicy,
) -> Result<NativeExactPlan, DisplayError> {
    use DisplayErrorCode::*;
    let revision = applied.map_or(0, |a| a.revision);
    let validated = validate_extended(hardware, revision, configuration);
    if !validated.succeeded {
        return Err(validated.error);
    }
    let mut changes = Vec::new();
    let mut deferred_hdr = BTreeSet::new();
    let mut layout_changed = false;
    let restoring_layout = applied.is_some_and(|applied| applied.logical_displays.is_empty());
    for output in states {
        for request in &configuration.displays {
            if request.display != output.id {
                continue;
            }
            let selected = output
                .modes
                .iter()
                .copied()
                .find(|mode| exact_native_mode(*mode, &request.mode))
                .or_else(|| (!request.enabled).then_some(output.mode))
                .ok_or_else(|| {
                    error(
                        UnsupportedMode,
                        "The requested native mode is unavailable",
                        vec![output.id.clone()],
                    )
                })?;
            let powered_off = policy.is_powered_off(&output.id);
            let blanked = request.enabled
                && powered_off
                && matches!(output.driver.as_str(), "virtio_gpu" | "vmwgfx" | "qxl");
            let enabled = request.enabled && (!powered_off || blanked);
            layout_changed |= output.enabled != enabled
                || output.blanked != blanked
                || geometry(output.mode) != request.mode.pixel_size
                || !same_native_timing(output.mode, selected);
            let color = request.color.unwrap_or(OutputColorSettings {
                hdr: output.hdr_active,
                reference_white: output.reference_white,
            });
            let starting = policy.startup_cover_showing;
            let held = color.hdr
                && (((policy.suspended_color.contains(&output.id)
                    || configuration.restoring_preview)
                    && (policy.secure_scanout
                        || !policy.color_transform.is_identity()
                        || starting))
                    || (starting
                        && restoring_layout
                        && policy.experimental_hdr_enabled
                        && output.supports_hdr));
            if enabled && held {
                deferred_hdr.insert(output.id.clone());
            }
            let hdr = enabled && !blanked && color.hdr && !held;
            if hdr {
                let unsafe_clone = configuration.mirror_groups.iter().any(|group| {
                    group.contains(&output.id) && !independent_color_routes(states, group)
                });
                let blocker = if !policy.experimental_hdr_enabled || !output.supports_hdr {
                    Some("HDR10 transport is unavailable for this destination")
                } else if unsafe_clone {
                    Some("A clone cannot drive independent native color pipelines")
                } else if starting {
                    Some("Wait for desktop startup to finish")
                } else if policy.secure_scanout {
                    Some("Unlock the session before enabling HDR")
                } else if !policy.color_transform.is_identity() {
                    Some("Turn off Night Light before enabling HDR")
                } else {
                    std::option::Option::None
                };
                if let Some(blocker) = blocker {
                    return Err(error(UnsupportedProperty, blocker, vec![output.id.clone()]));
                }
            }
            changes.push(NativeModeChange {
                display: output.id.clone(),
                mode: selected,
                enabled,
                blanked,
                hdr,
                reference_white: color.reference_white,
            });
        }
    }
    if !layout_changed {
        changes.retain(|change| {
            states
                .iter()
                .find(|output| output.id == change.display)
                .is_some_and(|output| {
                    output.hdr_active != change.hdr
                        || output.reference_white != change.reference_white
                })
        });
    }
    Ok(NativeExactPlan {
        changes,
        layout_changed,
        deferred_hdr,
    })
}
impl NativeColorPowerPolicy {
    pub fn is_powered_off(&self, id: &DisplayId) -> bool {
        self.power_states
            .get(id)
            .is_some_and(|state| *state != PowerState::On)
    }
    /// Even the logical-only path collects live facts in COMMIT. Servicing
    /// these reads can cross a lifecycle boundary before native authority is
    /// acquired. Reject here, not after a modeset has received its receipt.
    pub(crate) fn prepare_exact_plan(
        &self,
        hardware: &HardwareSnapshot,
        applied: Option<&AppliedConfiguration>,
        configuration: &DisplayConfiguration,
        heads: &[Rc<NativeBoundHead>],
        mode: ConfigureMode,
        operation: &ConfigureOperation,
    ) -> Result<(Vec<NativeOutputState>, NativeExactPlan), DisplayError> {
        let ready = initial_native_output_states(heads, mode).and_then(|states| {
            let plan =
                plan_exact_native_configuration(hardware, applied, configuration, &states, self)?;
            Ok((states, plan))
        });
        if operation.is_current() {
            ready
        } else {
            Err(ConfigureOperation::stale().error)
        }
    }
    pub(crate) fn configure_exact(
        &mut self,
        backend: &NativeBackendSession,
        manager: &DisplayManager,
        configuration: &DisplayConfiguration,
        mode: ConfigureMode,
        operation: &ConfigureOperation,
        rescue: Option<&RescueReceipt>,
    ) -> ConfigurationResult {
        self.configure_exact_with(
            &backend.runtime.outputs,
            || backend.runtime.topology_epoch(),
            manager,
            configuration,
            mode,
            operation,
            rescue,
            |changes, options, forward| {
                backend.configure_native_modes_with_forward(changes, options, forward)
            },
        )
    }
    pub(crate) fn configure_exact_with(
        &mut self,
        outputs: &NativeInitialOutputs,
        epoch: impl Fn() -> u64,
        manager: &DisplayManager,
        configuration: &DisplayConfiguration,
        mode: ConfigureMode,
        operation: &ConfigureOperation,
        rescue: Option<&RescueReceipt>,
        execute:impl FnOnce(&[NativeModeChange],NativeConfigurationOptions,&dyn Fn()->bool)->crate::backend::drm::drm_output_configuration::GroupedConfigurationResult,
    ) -> ConfigurationResult {
        use DisplayErrorCode::*;
        let Some(hardware) = manager.hardware() else {
            return failure(error(
                Unavailable,
                "The hardware snapshot is unavailable",
                vec![],
            ));
        };
        let applied = manager.applied();
        let (states, plan) = match self.prepare_exact_plan(
            &hardware,
            applied.as_ref(),
            configuration,
            &outputs.heads(),
            mode,
            operation,
        ) {
            Ok(ready) => ready,
            Err(error) => return failure(error),
        };
        // COMMIT's live facts may service queued native work. Recheck the
        // exact projected receipt now, before acquiring issuing authority.
        // The same read-only forward proof then follows target preparation
        // and every new native issue, not compensation/adoption.
        if let Some(proof) = rescue {
            if !proof.current(outputs, epoch(), manager, self, operation, configuration)
                || !proof.matches_plan(&plan)
            {
                return failure(error(
                    StaleConfiguration,
                    "Native reprobe rescue admission changed before issue",
                    vec![],
                ));
            }
        }
        let forward = || rescue.is_none_or(|proof| proof.forward(outputs));
        if !plan.changes.is_empty() {
            let result = execute(
                &plan.changes,
                NativeConfigurationOptions {
                    test_only: mode == ConfigureMode::TestOnly,
                    linear_buffers: self.linear_buffers,
                    keep_carried_frame: self.keep_carried_frame,
                    carry_over_while_secure: self.carry_over_while_secure,
                },
                &forward,
            );
            if !result.succeeded() {
                let affected = states
                    .iter()
                    .filter(|state| result.failed_device.as_ref() == Some(&state.device_path))
                    .map(|state| state.id.clone())
                    .collect();
                if result.status == DrmCommitStatus::RollbackFailed {
                    manager.clear_applied(hardware.topology_generation);
                }
                let code = match result.status {
                    DrmCommitStatus::RollbackFailed => RevertFailed,
                    DrmCommitStatus::TestFailed | DrmCommitStatus::TransferUnavailable => {
                        TestFailed
                    }
                    DrmCommitStatus::Invalidated => StaleConfiguration,
                    DrmCommitStatus::PreparationFailed => ResourceExhausted,
                    _ => CommitFailed,
                };
                let mut message = drm_commit_message(result.status).to_owned();
                if !result.detail.is_empty() {
                    message.push_str(": ");
                    message.push_str(&result.detail);
                }
                return failure(error(code, message, affected));
            }
        }
        if mode != ConfigureMode::TestOnly {
            for request in &configuration.displays {
                self.hdr_notes.remove(&request.display);
                if !request.enabled || request.color.is_some_and(|color| !color.hdr) {
                    self.suspended_color.remove(&request.display);
                }
            }
            if !plan.deferred_hdr.is_empty() && self.startup_cover_showing {
                self.startup_color_pending = true;
            }
            self.suspended_color.extend(plan.deferred_hdr);
            for change in &plan.changes {
                if !operation.is_current() {
                    break;
                }
                if !change.hdr {
                    if let Some(head) = outputs.heads().into_iter().find(|head| {
                        head.output.binding.model().display_id == change.display.value()
                    }) {
                        head.output
                            .runtime
                            .set_color_transform(self.color_transform);
                    }
                }
            }
        }
        ConfigurationResult {
            succeeded: true,
            ..Default::default()
        }
    }
}
