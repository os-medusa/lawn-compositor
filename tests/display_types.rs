// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/display/manager/test/fake_display_snapshot_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_compositor::{compositor::output_scale::OutputScale, display::display_types::*};
use lawn_toolkit::base::geometry::{Rect, Size};
fn mode() -> DisplayMode {
    DisplayMode {
        pixel_size: Size::new(1920, 1080),
        refresh_millihz: 60000,
        pixel_clock_khz: 148500,
        horizontal_total: 2200,
        vertical_total: 1125,
        name: "preferred".into(),
        preferred: true,
        flags: 0,
    }
}
fn snapshot(id: &str, port: &str) -> DisplaySnapshot {
    DisplaySnapshot {
        session_id: DisplayId::new(id),
        persistent_key: "edid:vendor:model:serial".into(),
        port_key: port.into(),
        connector_name: "DP-1".into(),
        device_path: "/dev/dri/card0".into(),
        physical_size_mm: Size::new(600, 340),
        modes: vec![mode()],
        current_mode: Some(mode()),
        native_mode: Some(mode()),
        ..Default::default()
    }
}
#[test]
fn source_display_mode_identity_retains_actual_timing() {
    let first = mode();
    let mut second = first.clone();
    second.pixel_clock_khz += 1;
    assert!(first.is_valid());
    assert_ne!(first.stable_key(), second.stable_key());
    assert_eq!(first.stable_key(), "1920x1080@60000:148500:2200:1125:0");
    second.horizontal_total = 100;
    assert!(!second.is_valid());
    assert!(!DisplayMode::default().is_valid());
}
#[test]
fn source_hardware_snapshot_requires_unique_session_and_port_identity() {
    let mut hardware = HardwareSnapshot {
        compositor_instance_id: "instance".into(),
        seat_id: "seat0".into(),
        topology_generation: 4,
        displays: vec![
            snapshot("session-a", "card0-DP-1"),
            snapshot("session-b", "card0-DP-2"),
        ],
    };
    assert!(hardware.is_valid());
    hardware.displays[1].session_id = hardware.displays[0].session_id.clone();
    assert!(!hardware.is_valid());
    hardware.displays[1].session_id = DisplayId::new("session-b");
    hardware.displays[1].port_key = hardware.displays[0].port_key.clone();
    assert!(!hardware.is_valid());
}
#[test]
fn source_current_and_native_modes_must_match_timing_list_not_metadata() {
    let mut display = snapshot("session-a", "card0-DP-1");
    display.current_mode.as_mut().unwrap().refresh_millihz = 59940;
    assert!(!display.is_valid());
    display.current_mode = Some(mode());
    display.current_mode.as_mut().unwrap().name = "different".into();
    assert!(display.is_valid());
    display.native_mode.as_mut().unwrap().flags = 1;
    assert!(!display.is_valid());
    display.native_mode = None;
    display.modes.push(mode());
    assert!(!display.is_valid());
}
#[test]
fn source_applied_pixels_rotation_fallback_and_display_flags() {
    let capability =
        DisplayCapability::Scale | DisplayCapability::Rotation | DisplayCapability::SoftwareMirror;
    assert!(capability.test_flag(DisplayCapability::Scale));
    assert!(!capability.test_flag(DisplayCapability::None));
    assert!(DisplayCapabilities::default().test_flag(DisplayCapability::None));
    assert_eq!(capability.to_int(), 7);
    assert!(DisplayRotation::try_from(4).is_err() && LayoutEdge::try_from(4).is_err());
    let mut logical = LogicalDisplay {
        id: DisplayId::new("panel"),
        destinations: vec![DisplayId::new("panel"), DisplayId::new("projector")],
        bounds: Rect::new(0, 0, 800, 600),
        scale: OutputScale::from_numerator(180).unwrap(),
        ..Default::default()
    };
    let mut physical = snapshot("panel", "port-panel");
    let applied = AppliedConfiguration {
        physical_displays: vec![physical.clone()],
        ..Default::default()
    };
    assert!(logical.has_destination(&DisplayId::new("projector")));
    assert_eq!(
        applied.pixel_size(&logical, &logical.id),
        Size::new(1920, 1080)
    );
    logical.rotation = DisplayRotation::Rotate90;
    assert_eq!(
        applied.pixel_size(&logical, &logical.id),
        Size::new(1080, 1920)
    );
    assert_eq!(
        applied.pixel_size(&logical, &DisplayId::new("unknown")),
        Size::default()
    );
    physical.current_mode = None;
    assert_eq!(
        AppliedConfiguration {
            physical_displays: vec![physical],
            ..Default::default()
        }
        .pixel_size(&logical, &logical.id),
        Size::default()
    );
}
