// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/display/manager/configure_displays_task_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_compositor::{
    compositor::output_scale::OutputScale,
    display::{display_configuration_validator::validate_extended, display_types::*},
};
use lawn_toolkit::base::geometry::{Rect, Size};
fn id(value: &str) -> DisplayId {
    DisplayId::new(value)
}
fn output(name: &str, size: Size) -> DisplaySnapshot {
    let mode = DisplayMode {
        pixel_size: size,
        refresh_millihz: 60000,
        pixel_clock_khz: 148500,
        horizontal_total: size.width + 100,
        vertical_total: size.height + 50,
        flags: 0,
        name: "mode".into(),
        preferred: true,
    };
    DisplaySnapshot {
        session_id: id(name),
        persistent_key: format!("edid-{name}"),
        port_key: format!("port-{name}"),
        connector_name: name.into(),
        device_path: "/dev/dri/card0".into(),
        physical_size_mm: Size::new(600, 340),
        modes: vec![mode.clone()],
        current_mode: Some(mode),
        capabilities: DisplayCapability::Scale | DisplayCapability::Rotation,
        ..Default::default()
    }
}
fn hardware() -> HardwareSnapshot {
    HardwareSnapshot {
        compositor_instance_id: "instance".into(),
        seat_id: "seat0".into(),
        topology_generation: 3,
        displays: vec![
            output("internal", Size::new(1920, 1080)),
            output("external", Size::new(2560, 1440)),
        ],
    }
}
fn configuration(hardware: &HardwareSnapshot) -> DisplayConfiguration {
    DisplayConfiguration {
        base: DisplayConfigurationBase {
            compositor_instance_id: hardware.compositor_instance_id.clone(),
            topology_generation: hardware.topology_generation,
            applied_revision: 7,
        },
        primary: id("internal"),
        displays: vec![
            DisplayRequest {
                display: id("internal"),
                mode: hardware.displays[0].modes[0].clone(),
                ..Default::default()
            },
            DisplayRequest {
                display: id("external"),
                mode: hardware.displays[1].modes[0].clone(),
                scale: OutputScale::from_numerator(150).unwrap(),
                rotation: DisplayRotation::Rotate90,
                ..Default::default()
            },
        ],
        placements: vec![DisplayPlacement {
            display: id("external"),
            parent: id("internal"),
            edge: LayoutEdge::Right,
            offset: 0,
        }],
        ..Default::default()
    }
}
#[test]
fn source_normalizes_exact_mixed_scale_rotated_request() {
    let hardware = hardware();
    let result = validate_extended(&hardware, 7, &configuration(&hardware));
    assert!(result.succeeded, "{}", result.error.message);
    assert_eq!(
        result.logical_bounds[&id("internal")],
        Rect::new(0, 0, 1920, 1080)
    );
    assert_eq!(
        result.logical_bounds[&id("external")],
        Rect::new(1920, 0, 1152, 2048)
    );
}
#[test]
fn source_rejects_stale_unknown_unsupported_and_all_disabled() {
    let hardware = hardware();
    let mut requested = configuration(&hardware);
    requested.base.applied_revision = 6;
    assert_eq!(
        validate_extended(&hardware, 7, &requested).error.code,
        DisplayErrorCode::StaleConfiguration
    );
    requested = configuration(&hardware);
    requested.displays[1].display = id("missing");
    assert_eq!(
        validate_extended(&hardware, 7, &requested).error.code,
        DisplayErrorCode::UnknownOutput
    );
    requested = configuration(&hardware);
    requested.displays[1].mode.refresh_millihz = 59940;
    assert_eq!(
        validate_extended(&hardware, 7, &requested).error.code,
        DisplayErrorCode::UnsupportedMode
    );
    // Invalid raw enum values cannot construct a typed request.
    assert!(DisplayRotation::try_from(7).is_err());
    assert!(LayoutEdge::try_from(9).is_err());
    requested = configuration(&hardware);
    for output in &mut requested.displays {
        output.enabled = false;
    }
    assert_eq!(
        validate_extended(&hardware, 7, &requested).error.code,
        DisplayErrorCode::NoEnabledOutput
    );
}
#[test]
fn source_accepts_different_mode_software_mirrors() {
    let mut hardware = hardware();
    for display in &mut hardware.displays {
        display.capabilities = display.capabilities | DisplayCapability::SoftwareMirror;
    }
    let mut requested = configuration(&hardware);
    requested.placements.clear();
    requested.mirror_groups = vec![vec![id("internal"), id("external")]];
    let result = validate_extended(&hardware, 7, &requested);
    assert!(result.succeeded, "{}", result.error.message);
    assert!(result.logical_bounds.contains_key(&id("internal")));
    assert!(!result.logical_bounds.contains_key(&id("external")));
    requested.primary = id("external");
    assert_eq!(
        validate_extended(&hardware, 7, &requested).error.code,
        DisplayErrorCode::InvalidLayout
    );
}
#[test]
fn source_color_scale_rotation_and_mirror_capability_validation() {
    let mut hardware = hardware();
    let mut requested = configuration(&hardware);
    requested.displays[1].enabled = false;
    requested.displays[1].color = Some(OutputColorSettings {
        hdr: true,
        reference_white: 401,
    });
    assert_eq!(
        validate_extended(&hardware, 7, &requested).error.code,
        DisplayErrorCode::UnsupportedProperty
    );
    requested = configuration(&hardware);
    hardware.displays[1].capabilities = DisplayCapability::Rotation.into();
    assert_eq!(
        validate_extended(&hardware, 7, &requested).error.message,
        "The display does not support the requested scale"
    );
    hardware.displays[1].capabilities = DisplayCapability::Scale.into();
    assert_eq!(
        validate_extended(&hardware, 7, &requested).error.message,
        "The display does not support rotation"
    );
    hardware.displays[1].capabilities = DisplayCapability::Scale | DisplayCapability::Rotation;
    requested.placements.clear();
    requested.mirror_groups = vec![vec![id("internal"), id("external")]];
    assert_eq!(
        validate_extended(&hardware, 7, &requested).error.code,
        DisplayErrorCode::UnsupportedProperty
    );
}

use lawn_compositor::{
    display::native_exact_configuration::{
        NativeColorPowerPolicy, NativeOutputState, plan_exact_native_configuration,
    },
    render::color_transform::ColorTransform,
};
fn native_state(hardware: &HardwareSnapshot) -> Vec<NativeOutputState> {
    hardware
        .displays
        .iter()
        .enumerate()
        .map(|(index, display)| {
            let mode = &display.modes[0];
            let native: smithay::reexports::drm::control::Mode = drm_ffi::drm_mode_modeinfo {
                clock: mode.pixel_clock_khz as u32,
                hdisplay: mode.pixel_size.width as u16,
                vdisplay: mode.pixel_size.height as u16,
                htotal: mode.horizontal_total as u16,
                vtotal: mode.vertical_total as u16,
                flags: mode.flags,
                ..Default::default()
            }
            .into();
            NativeOutputState {
                id: display.session_id.clone(),
                device_path: display.device_path.clone(),
                driver: "amdgpu".into(),
                foreign_renderer: false,
                crtc: index as u32 + 1,
                mode: native,
                modes: vec![native],
                enabled: true,
                blanked: false,
                hdr_active: false,
                reference_white: 203,
                peak_luminance: 1000.,
                supports_hdr: display
                    .capabilities
                    .test_flag(DisplayCapability::HighDynamicRange),
            }
        })
        .collect()
}
fn source_applied(hardware: &HardwareSnapshot) -> AppliedConfiguration {
    AppliedConfiguration {
        compositor_instance_id: hardware.compositor_instance_id.clone(),
        topology_generation: hardware.topology_generation,
        revision: 7,
        physical_displays: hardware.displays.clone(),
        logical_displays: vec![],
        ..Default::default()
    }
}

#[test]
fn source_configure_exact_preserves_native_targets_for_logical_and_unchanged_color_requests() {
    let hardware = hardware();
    let states = native_state(&hardware);
    let applied = source_applied(&hardware);
    let mut request = configuration(&hardware);
    let policy = NativeColorPowerPolicy::default();
    // Scale/rotation changes are logical; neither requires a new KMS target.
    let noop =
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .unwrap();
    assert!(!noop.layout_changed && noop.changes.is_empty());
    request.displays[1].color = Some(OutputColorSettings {
        hdr: false,
        reference_white: 250,
    });
    let color =
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .unwrap();
    assert!(!color.layout_changed);
    assert_eq!(color.changes.len(), 1);
    assert_eq!(color.changes[0].display, id("external"));
    assert_eq!(color.changes[0].reference_white, 250);
    request.displays[1].enabled = false;
    request.placements.clear();
    let layout =
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .unwrap();
    assert!(layout.layout_changed);
    assert_eq!(layout.changes.len(), 2);
    assert!(!layout.changes[1].enabled);
}

#[test]
fn source_configure_exact_powered_off_virtual_driver_uses_software_blank_and_exact_native_mode() {
    let hardware = hardware();
    let mut states = native_state(&hardware);
    let applied = source_applied(&hardware);
    let request = configuration(&hardware);
    let mut policy = NativeColorPowerPolicy::default();
    policy.power_states.insert(
        id("external"),
        lawn_compositor::display::native_display_delegate::PowerState::Off,
    );
    states[1].driver = "virtio_gpu".into();
    let plan =
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .unwrap();
    assert!(plan.layout_changed && plan.changes[1].enabled && plan.changes[1].blanked);
    states[1].driver = "amdgpu".into();
    let plan =
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .unwrap();
    assert!(!plan.changes[1].enabled && !plan.changes[1].blanked);
    // Hardware snapshot advertises a mode that the native route no longer has.
    states[1].modes.clear();
    let error =
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .err()
            .unwrap();
    assert_eq!(error.code, DisplayErrorCode::UnsupportedMode);
    assert_eq!(error.affected_displays, [id("external")]);
}

#[test]
fn source_configure_exact_hdr_policy_refuses_fresh_enable_but_preserves_suspended_choice() {
    let mut hardware = hardware();
    hardware.displays[1].capabilities =
        hardware.displays[1].capabilities | DisplayCapability::HighDynamicRange;
    let states = native_state(&hardware);
    let mut applied = source_applied(&hardware);
    // Existing desktop layout, not startup restoration of an empty layout.
    applied.logical_displays.push(LogicalDisplay {
        id: id("internal"),
        ..Default::default()
    });
    let mut request = configuration(&hardware);
    request.displays[1].color = Some(OutputColorSettings {
        hdr: true,
        reference_white: 203,
    });
    let mut policy = NativeColorPowerPolicy::default();
    let unavailable =
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .err()
            .unwrap();
    assert_eq!(unavailable.code, DisplayErrorCode::UnsupportedProperty);
    policy.experimental_hdr_enabled = true;
    let enable =
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .unwrap();
    assert_eq!(enable.changes.len(), 1);
    assert!(enable.changes[0].hdr);
    policy.secure_scanout = true;
    let blocked =
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .err()
            .unwrap();
    assert!(blocked.message.contains("Unlock"));
    policy.suspended_color.insert(id("external"));
    let suspended =
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .unwrap();
    assert!(suspended.changes.is_empty());
    assert!(suspended.deferred_hdr.contains(&id("external")));
    policy.secure_scanout = false;
    policy.suspended_color.clear();
    policy.color_transform = ColorTransform {
        red: 1.,
        green: 0.8,
        blue: 0.6,
    };
    let night =
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .err()
            .unwrap();
    assert!(night.message.contains("Night Light"));
    request.restoring_preview = true;
    let deferred =
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .unwrap();
    assert!(deferred.deferred_hdr.contains(&id("external")));
    policy.color_transform = ColorTransform::default();
    policy.startup_cover_showing = true;
    request.restoring_preview = false;
    applied.logical_displays.clear();
    let starting =
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .unwrap();
    assert!(starting.deferred_hdr.contains(&id("external")));
}

#[test]
fn source_configure_exact_hdr_clone_requires_independent_crtcs_on_renderer_gpu() {
    let mut hardware = hardware();
    for output in &mut hardware.displays {
        output.capabilities = output.capabilities
            | DisplayCapability::SoftwareMirror
            | DisplayCapability::HighDynamicRange;
    }
    let mut states = native_state(&hardware);
    let applied = source_applied(&hardware);
    let mut request = configuration(&hardware);
    request.displays[1].rotation = DisplayRotation::Normal;
    request.displays[1].scale = OutputScale::default();
    request.displays[1].color = Some(OutputColorSettings {
        hdr: true,
        reference_white: 203,
    });
    request.placements.clear();
    request.mirror_groups = vec![vec![id("internal"), id("external")]];
    let policy = NativeColorPowerPolicy {
        experimental_hdr_enabled: true,
        ..Default::default()
    };
    assert!(
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .is_ok()
    );
    states[1].foreign_renderer = true;
    let foreign =
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .err()
            .unwrap();
    assert_eq!(foreign.code, DisplayErrorCode::UnsupportedProperty);
    assert!(foreign.message.contains("clone"));
    states[1].foreign_renderer = false;
    states[1].crtc = states[0].crtc;
    assert!(
        plan_exact_native_configuration(&hardware, Some(&applied), &request, &states, &policy)
            .is_err()
    );
}

use lawn_compositor::display::{
    native_display_delegate::PowerState, native_power::plan_native_power,
};
fn lit_applied(hardware: &HardwareSnapshot) -> AppliedConfiguration {
    let mut applied = source_applied(hardware);
    for (index, physical) in hardware.displays.iter().enumerate() {
        applied.logical_displays.push(LogicalDisplay {
            id: physical.session_id.clone(),
            destinations: vec![physical.session_id.clone()],
            wayland_name: physical.connector_name.clone(),
            bounds: Rect::new(index as i32 * 1920, 0, 1920, 1080),
            work_area: Rect::new(index as i32 * 1920, 0, 1920, 1080),
            primary: index == 0,
            ..Default::default()
        });
    }
    applied
}

#[test]
fn source_power_global_idle_locks_last_lit_and_wakes_only_previously_on_destinations() {
    let hardware = hardware();
    let mut states = native_state(&hardware);
    states[1].driver = "virtio_gpu".into();
    states[1].reference_white = 250;
    let applied = lit_applied(&hardware);
    let mut policy = NativeColorPowerPolicy::default();
    let off = plan_native_power(&applied, &states, &policy, &[], PowerState::Off).unwrap();
    assert!(off.lock_last_lit && !off.any_will_be_on);
    assert_eq!(
        off.wake_on_input,
        [id("internal"), id("external")].into_iter().collect()
    );
    assert_eq!(off.changes.len(), 2);
    assert!(!off.changes[0].enabled && !off.changes[0].blanked);
    assert!(off.changes[1].enabled && off.changes[1].blanked);
    assert!(!off.changes[1].hdr);
    assert_eq!(off.changes[1].reference_white, 250);
    policy.power_states = off.next;
    policy.wake_on_input = off.wake_on_input;
    // Explicit already-off request (e.g. lid) removes only that idle wake.
    let explicit = plan_native_power(
        &applied,
        &states,
        &policy,
        &[id("internal")],
        PowerState::Suspend,
    )
    .unwrap();
    assert!(explicit.changes.is_empty());
    assert_eq!(
        explicit.wake_on_input,
        [id("external")].into_iter().collect()
    );
    policy.power_states = explicit.next;
    policy.wake_on_input = explicit.wake_on_input;
    let wake = plan_native_power(
        &applied,
        &states,
        &policy,
        &[id("external")],
        PowerState::On,
    )
    .unwrap();
    assert!(wake.any_will_be_on && !wake.lock_last_lit);
    assert_eq!(wake.changes.len(), 1);
    assert_eq!(wake.changes[0].display, id("external"));
    assert!(wake.changes[0].enabled && !wake.changes[0].blanked);
    assert!(wake.wake_on_input.is_empty());
}

#[test]
fn source_power_unknown_and_unavailable_modes_rejected_only_on_affected_route() {
    let hardware = hardware();
    let mut states = native_state(&hardware);
    let applied = lit_applied(&hardware);
    let policy = NativeColorPowerPolicy::default();
    let unknown = plan_native_power(
        &applied,
        &states,
        &policy,
        &[id("missing")],
        PowerState::Off,
    )
    .err()
    .unwrap();
    assert_eq!(unknown.code, DisplayErrorCode::UnknownOutput);
    states[1].modes.clear();
    let first_only = plan_native_power(
        &applied,
        &states,
        &policy,
        &[id("internal")],
        PowerState::Off,
    )
    .unwrap();
    assert_eq!(first_only.changes.len(), 1);
    assert!(!first_only.lock_last_lit && first_only.any_will_be_on);
    assert!(first_only.wake_on_input.is_empty());
    let missing = plan_native_power(
        &applied,
        &states,
        &policy,
        &[id("external")],
        PowerState::Off,
    )
    .err()
    .unwrap();
    assert_eq!(missing.code, DisplayErrorCode::UnsupportedMode);
    assert_eq!(missing.affected_displays, [id("external")]);
}

use lawn_compositor::{
    backend::drm::{
        drm_commit_coordinator::DrmCommitStatus,
        drm_output_configuration::GroupedConfigurationResult,
    },
    display::{
        hdr_state::HdrStatus,
        native_configuration::{NativeConfigurationOptions, NativeModeChange},
        native_hdr_runtime::NativeHdrBackend,
    },
};
use std::cell::{Cell, RefCell};
struct ControlledHdrBackend {
    states: RefCell<Vec<NativeOutputState>>,
    applied: RefCell<Option<AppliedConfiguration>>,
    changes: RefCell<Vec<(DisplayId, bool)>>,
    tints: RefCell<Vec<(DisplayId, ColorTransform)>>,
    secure: Cell<bool>,
    fail_once: Cell<bool>,
    notifications: Cell<u32>,
    recovered: Cell<bool>,
}
impl ControlledHdrBackend {
    fn new() -> Self {
        let mut hardware = hardware();
        hardware.displays[0].capabilities =
            hardware.displays[0].capabilities | DisplayCapability::HighDynamicRange;
        hardware.displays[0].color.hdr = true;
        let mut states = native_state(&hardware);
        states[0].hdr_active = true;
        let applied = lit_applied(&hardware);
        Self {
            states: RefCell::new(states),
            applied: RefCell::new(Some(applied)),
            changes: RefCell::default(),
            tints: RefCell::default(),
            secure: Cell::default(),
            fail_once: Cell::default(),
            notifications: Cell::default(),
            recovered: Cell::default(),
        }
    }
}
impl NativeHdrBackend for ControlledHdrBackend {
    fn states(&self) -> Vec<NativeOutputState> {
        self.states.borrow().clone()
    }
    fn applied(&self) -> Option<AppliedConfiguration> {
        self.applied.borrow().clone()
    }
    fn configure(
        &self,
        change: NativeModeChange,
        _: NativeConfigurationOptions,
    ) -> GroupedConfigurationResult {
        self.changes
            .borrow_mut()
            .push((change.display.clone(), change.hdr));
        let status = if self.fail_once.replace(false) {
            DrmCommitStatus::TestFailed
        } else {
            let mut states = self.states.borrow_mut();
            let output = states
                .iter_mut()
                .find(|out| out.id == change.display)
                .unwrap();
            output.hdr_active = change.hdr;
            DrmCommitStatus::Success
        };
        GroupedConfigurationResult {
            status,
            detail: String::new(),
            failed_device: None,
            batches: vec![],
        }
    }
    fn set_tint(&self, id: &DisplayId, tint: ColorTransform) {
        assert!(
            !self
                .states
                .borrow()
                .iter()
                .find(|out| &out.id == id)
                .unwrap()
                .hdr_active,
            "never send SDR tint to PQ"
        );
        self.tints.borrow_mut().push((id.clone(), tint));
    }
    fn set_secure(&self, secure: bool) {
        self.secure.set(secure);
    }
    fn color_changed(&self) {
        self.notifications.set(self.notifications.get() + 1);
    }
    fn require_recovery(&self) {
        self.recovered.set(true);
        self.applied.replace(None);
    }
}
fn non_neutral() -> ColorTransform {
    ColorTransform {
        red: 1.,
        green: 0.8,
        blue: 0.6,
    }
}

#[test]
fn source_night_light_suspends_hdr_once_and_restores_only_after_neutral() {
    let backend = ControlledHdrBackend::new();
    let mut policy = NativeColorPowerPolicy {
        experimental_hdr_enabled: true,
        ..Default::default()
    };
    policy.set_color_transform(&backend, non_neutral());
    assert_eq!(*backend.changes.borrow(), [(id("internal"), false)]);
    assert!(policy.suspended_color.contains(&id("internal")));
    assert_eq!(
        policy.hdr_state(&backend, &id("internal")).status,
        HdrStatus::Reverted
    );
    assert!(policy.hdr_state(&backend, &id("internal")).requested);
    assert_eq!(
        policy
            .hdr_state(&backend, &id("internal"))
            .scanout_bits_per_channel,
        0
    );
    policy.set_color_transform(
        &backend,
        ColorTransform {
            green: 0.7,
            ..non_neutral()
        },
    );
    assert_eq!(*backend.changes.borrow(), [(id("internal"), false)]);
    policy.set_color_transform(&backend, ColorTransform::default());
    assert_eq!(
        *backend.changes.borrow(),
        [(id("internal"), false), (id("internal"), true)]
    );
    assert!(policy.suspended_color.is_empty());
    assert_eq!(
        policy
            .hdr_state(&backend, &id("internal"))
            .scanout_bits_per_channel,
        10
    );
}
#[test]
fn source_failed_hdr_suspension_never_tints_pq_or_retries_on_animation_step() {
    let backend = ControlledHdrBackend::new();
    backend.fail_once.set(true);
    let mut policy = NativeColorPowerPolicy {
        experimental_hdr_enabled: true,
        ..Default::default()
    };
    policy.set_color_transform(&backend, non_neutral());
    policy.set_color_transform(
        &backend,
        ColorTransform {
            blue: 0.5,
            ..non_neutral()
        },
    );
    assert_eq!(*backend.changes.borrow(), [(id("internal"), false)]);
    assert!(
        backend
            .tints
            .borrow()
            .iter()
            .all(|(id_, _)| id_ == &id("external"))
    );
    assert!(policy.hdr_state(&backend, &id("internal")).active);
    assert!(policy.suspended_color.is_empty());
}
#[test]
fn source_lock_startup_power_gates_hdr_restore_and_failed_restore_does_not_spin() {
    let backend = ControlledHdrBackend::new();
    let mut policy = NativeColorPowerPolicy {
        experimental_hdr_enabled: true,
        ..Default::default()
    };
    policy.set_secure_scanout(&backend, true);
    assert!(backend.secure.get());
    assert_eq!(*backend.changes.borrow(), [(id("internal"), false)]);
    policy.startup_cover_showing = true;
    policy.set_secure_scanout(&backend, false);
    assert_eq!(backend.changes.borrow().len(), 1);
    policy.startup_cover_showing = false;
    policy.power_states.insert(id("internal"), PowerState::Off);
    policy.restore_suspended_color(&backend);
    assert!(policy.suspended_color.contains(&id("internal")));
    policy.power_states.insert(id("internal"), PowerState::On);
    backend.fail_once.set(true);
    policy.restore_suspended_color(&backend);
    assert_eq!(
        *backend.changes.borrow(),
        [(id("internal"), false), (id("internal"), true)]
    );
    assert!(policy.suspended_color.is_empty());
    assert_eq!(
        policy.hdr_state(&backend, &id("internal")).status,
        HdrStatus::Reverted
    );
    assert!(
        policy
            .hdr_state(&backend, &id("internal"))
            .detail
            .contains("could not be restored")
    );
    policy.restore_suspended_color(&backend);
    assert_eq!(backend.changes.borrow().len(), 2);
}

#[test]
fn source_hdr_render_failure_reverts_effective_transport_without_rewriting_preference() {
    let backend = ControlledHdrBackend::new();
    let mut policy = NativeColorPowerPolicy {
        experimental_hdr_enabled: true,
        ..Default::default()
    };
    let id = id("internal");
    assert_eq!(policy.hdr_render_failed(&backend, &id), Some(true));
    let state = policy.hdr_state(&backend, &id);
    assert_eq!(state.status, HdrStatus::Reverted);
    assert!(!state.active);
    assert!(state.requested);
    assert_eq!(state.scanout_bits_per_channel, 0);
    assert_eq!(state.detail, "HDR frame submission failed; restored SDR");
    assert_eq!(*backend.changes.borrow(), [(id.clone(), false)]);
    assert_eq!(
        *backend.tints.borrow(),
        [(id.clone(), ColorTransform::default())]
    );
    assert_eq!(backend.notifications.get(), 1);
    assert!(policy.suspended_color.is_empty());
    // No repeated reconfiguration of an output that is already SDR.
    assert_eq!(policy.hdr_render_failed(&backend, &id), None);
    assert_eq!(backend.changes.borrow().len(), 1);
}

#[test]
fn source_hdr_render_failure_failed_sdr_requests_recovery_not_false_sdr() {
    let backend = ControlledHdrBackend::new();
    let mut policy = NativeColorPowerPolicy {
        experimental_hdr_enabled: true,
        ..Default::default()
    };
    let id = id("internal");
    backend.fail_once.set(true);
    // The owner must invalidate even if the transaction's old state is
    // intact; that old HDR route could not present its scene.
    assert_eq!(policy.hdr_render_failed(&backend, &id), Some(false));
    let state = policy.hdr_state(&backend, &id);
    assert_eq!(state.status, HdrStatus::Failed);
    assert!(state.active);
    assert!(backend.tints.borrow().is_empty());
    assert_eq!(backend.changes.borrow().len(), 1);
    assert!(policy.suspended_color.is_empty());
}

fn fallback_hardware() -> HardwareSnapshot {
    let mut snapshot = hardware();
    snapshot.displays[0].connection_type = DisplayConnectionType::Internal;
    snapshot.displays[1].connection_type = DisplayConnectionType::External;
    for (i, display) in snapshot.displays.iter_mut().enumerate() {
        display.capabilities = display.capabilities | DisplayCapability::HighDynamicRange;
        display.base_connector_key = format!("port-{i}");
    }
    let mut low = snapshot.displays[1].modes[0].clone();
    low.refresh_millihz = 50000;
    low.pixel_clock_khz = 100000;
    low.preferred = false;
    snapshot.displays[1].modes.push(low);
    snapshot
}
fn recovery_failure(code: DisplayErrorCode, affected: Vec<DisplayId>) -> ConfigurationResult {
    ConfigurationResult {
        error: DisplayError {
            code,
            message: "test link failure".into(),
            affected_displays: affected,
        },
        ..Default::default()
    }
}
fn recovery_success() -> ConfigurationResult {
    ConfigurationResult {
        succeeded: true,
        ..Default::default()
    }
}
#[test]
fn native_source_recovery_retries_failed_hdr_group_in_sdr_without_lowering_mode() {
    use lawn_compositor::display::{
        native_display_delegate::ConfigureMode,
        native_fallback_configuration::configure_with_fallback,
    };
    let hardware = fallback_hardware();
    let mut request = configuration(&hardware);
    request.allow_mode_fallback = true;
    for output in &mut request.displays {
        output.color = Some(OutputColorSettings {
            hdr: true,
            reference_white: 200,
        });
    }
    let mut probes = vec![];
    let result = configure_with_fallback(
        &hardware,
        7,
        &request,
        ConfigureMode::TestOnly,
        |r, phase| {
            assert_eq!(phase, ConfigureMode::TestOnly);
            probes.push(r.clone());
            if r.displays[1].color.unwrap().hdr {
                recovery_failure(DisplayErrorCode::TestFailed, vec![id("external")])
            } else {
                recovery_success()
            }
        },
        || true,
        || panic!("resource retry before SDR"),
    );
    assert_eq!(probes.len(), 2);
    assert!(result.succeeded && result.degraded);
    let selected = result.selected.unwrap();
    assert!(selected.displays[0].color.unwrap().hdr);
    assert!(!selected.displays[1].color.unwrap().hdr);
    assert_eq!(selected.displays[1].mode, request.displays[1].mode);
    // User previews and commits are exact, never silently select SDR.
    request.allow_mode_fallback = false;
    let explicit = configure_with_fallback(
        &hardware,
        7,
        &request,
        ConfigureMode::TestOnly,
        |r, _| {
            assert!(r.displays[1].color.unwrap().hdr);
            recovery_failure(DisplayErrorCode::TestFailed, vec![])
        },
        || panic!("exact preview"),
        || false,
    );
    assert!(!explicit.succeeded && explicit.selected.is_none());
    request.allow_mode_fallback = true;
    let commit = configure_with_fallback(
        &hardware,
        7,
        &request,
        ConfigureMode::Commit,
        |r, phase| {
            assert_eq!(phase, ConfigureMode::Commit);
            assert_eq!(r, &request);
            recovery_failure(DisplayErrorCode::CommitFailed, vec![])
        },
        || panic!("exact commit"),
        || false,
    );
    assert!(!commit.succeeded);
}
#[test]
fn hdr_recovery_discards_stale_probes_before_selecting_or_retrying_sdr() {
    use lawn_compositor::display::{
        native_display_delegate::ConfigureMode,
        native_fallback_configuration::configure_with_fallback,
    };
    let hardware = fallback_hardware();
    let mut request = configuration(&hardware);
    request.allow_mode_fallback = true;
    request.displays[1].color = Some(OutputColorSettings {
        hdr: true,
        reference_white: 200,
    });
    // Before any probe, during the failed HDR probe, or during the
    // successful SDR retry. None can select a layout for the old topology.
    for revoke_at in 0..=2 {
        let current = std::cell::Cell::new(revoke_at != 0);
        let mut probes = 0;
        let result = configure_with_fallback(
            &hardware,
            7,
            &request,
            ConfigureMode::TestOnly,
            |candidate, _| {
                probes += 1;
                if revoke_at == probes {
                    current.set(false);
                }
                if candidate.displays[1].color.unwrap().hdr {
                    recovery_failure(DisplayErrorCode::TestFailed, vec![id("external")])
                } else {
                    recovery_success()
                }
            },
            || current.get(),
            || panic!("stale HDR request must not allocate alternative routes"),
        );
        assert_eq!(probes, revoke_at);
        assert_eq!(result.error.code, DisplayErrorCode::StaleConfiguration);
        assert!(!result.succeeded && result.selected.is_none());
    }
}

#[test]
fn native_source_recovery_uses_affected_connector_mode_and_bounded_resource_retry() {
    use lawn_compositor::display::{
        native_display_delegate::ConfigureMode,
        native_fallback_configuration::configure_with_fallback,
    };
    let hardware = fallback_hardware();
    let mut request = configuration(&hardware);
    request.allow_mode_fallback = true;
    let mut probes = vec![];
    let mut resources = 0;
    let result = configure_with_fallback(
        &hardware,
        7,
        &request,
        ConfigureMode::TestOnly,
        |r, _| {
            assert_eq!(r.displays[0].mode, request.displays[0].mode);
            probes.push(r.clone());
            if r.displays[1].mode.refresh_millihz == 50000 {
                recovery_success()
            } else {
                recovery_failure(DisplayErrorCode::TestFailed, vec![id("external")])
            }
        },
        || true,
        || {
            resources += 1;
            resources <= 3
        },
    );
    assert_eq!(resources, 3); // three retries on initial candidate
    assert_eq!(probes.len(), 5);
    assert!(result.succeeded && result.degraded);
    assert_eq!(
        result.selected.unwrap().displays[1].mode.refresh_millihz,
        50000
    );
    assert_eq!(result.error.affected_displays, vec![id("external")]);
}
#[test]
fn native_source_recovery_rescues_internal_only_and_rejects_stale_epoch() {
    use lawn_compositor::display::{
        native_display_delegate::ConfigureMode,
        native_fallback_configuration::configure_with_fallback,
    };
    let hardware = fallback_hardware();
    let mut request = configuration(&hardware);
    request.allow_mode_fallback = true;
    let result = configure_with_fallback(
        &hardware,
        7,
        &request,
        ConfigureMode::TestOnly,
        |r, _| {
            if !r.displays[1].enabled {
                recovery_success()
            } else {
                recovery_failure(DisplayErrorCode::TestFailed, vec![id("external")])
            }
        },
        || true,
        || false,
    );
    assert!(result.succeeded && result.degraded);
    let selected = result.selected.unwrap();
    assert!(selected.displays[0].enabled && !selected.displays[1].enabled);
    assert_eq!(selected.primary, id("internal"));
    let valid = std::cell::Cell::new(true);
    let invalidated = configure_with_fallback(
        &hardware,
        7,
        &request,
        ConfigureMode::TestOnly,
        |_, _| {
            valid.set(false);
            recovery_success()
        },
        || valid.get(),
        || false,
    );
    assert!(!invalidated.succeeded);
    assert_eq!(invalidated.error.code, DisplayErrorCode::StaleConfiguration);
}

#[test]
fn source_first_native_resource_retry_requires_all_outputs_disabled() {
    use lawn_compositor::display::native_fallback_configuration::can_try_linear_recovery;
    let mut states = native_state(&hardware());
    assert!(!can_try_linear_recovery(false, &states));
    states[0].enabled = false;
    assert!(!can_try_linear_recovery(false, &states));
    states[1].enabled = false;
    assert!(can_try_linear_recovery(false, &states));
    assert!(!can_try_linear_recovery(true, &states));
    assert!(!can_try_linear_recovery(false, &[]));
}

#[test]
fn source_native_reprobe_prunes_disconnected_wake_and_hdr_suspension_and_retains_present_power() {
    use lawn_compositor::display::{
        hdr_state::HdrStatus, native_display_delegate::PowerState, native_hdr_runtime::HdrNote,
        native_power::reconcile_reprobed_policy,
    };
    let mut hardware = hardware();
    hardware.displays.truncate(1);
    let mut policy = NativeColorPowerPolicy::default();
    policy.power_states.insert(id("internal"), PowerState::Off);
    policy
        .power_states
        .insert(id("external"), PowerState::Suspend);
    policy
        .wake_on_input
        .extend([id("internal"), id("external")]);
    policy
        .suspended_color
        .extend([id("internal"), id("external")]);
    policy.hdr_notes.insert(
        id("external"),
        HdrNote {
            status: HdrStatus::Failed,
            detail: "old failure".into(),
        },
    );
    policy.linear_buffers = true;
    reconcile_reprobed_policy(&mut policy, &hardware, &[id("internal"), id("external")]);
    assert_eq!(policy.power_states.len(), 1);
    assert!(policy.is_powered_off(&id("internal")));
    assert_eq!(
        policy.wake_on_input.into_iter().collect::<Vec<_>>(),
        [id("internal")]
    );
    assert!(policy.suspended_color.is_empty());
    assert_eq!(policy.hdr_notes.len(), 1);
    assert_eq!(
        policy.hdr_notes[&id("internal")].status,
        HdrStatus::Reverted
    );
    assert!(!policy.linear_buffers);
}
