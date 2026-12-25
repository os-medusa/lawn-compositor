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
