// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/display/cros_display_config.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_compositor::{
    core::main_loop::MainLoop,
    display::{
        callback_native_display_delegate::CallbackNativeDisplayDelegate,
        display_configuration_controller::DisplayConfigurationController,
        display_configuration_validator::validate_extended,
        display_manager::DisplayManager,
        display_preferences::DisplayPreferences,
        display_types as native,
        hdr_state::{HdrOutputState, HdrStatus},
    },
    ipc::display_dbus_types as wire,
};
use lawn_toolkit::base::{
    dbus::Message,
    dbus_types::signature_of,
    geometry::{Rect, Size},
};
use std::rc::Rc;
fn mode() -> native::DisplayMode {
    native::DisplayMode {
        pixel_size: Size::new(1920, 1080),
        refresh_millihz: 60000,
        pixel_clock_khz: 148500,
        horizontal_total: 2020,
        vertical_total: 1130,
        flags: 0x80000000,
        preferred: true,
        name: "Mode".into(),
    }
}
fn hardware() -> native::HardwareSnapshot {
    let mode = mode();
    native::HardwareSnapshot {
        compositor_instance_id: "instance".into(),
        seat_id: "seat0".into(),
        topology_generation: 3,
        displays: vec![native::DisplaySnapshot {
            session_id: native::DisplayId::new("panel"),
            persistent_key: "edid-a".into(),
            port_key: "card/eDP-1".into(),
            connector_name: "eDP-1".into(),
            device_path: "/dev/dri/card0".into(),
            physical_size_mm: Size::new(294, 165),
            connection_type: native::DisplayConnectionType::Internal,
            capabilities: native::DisplayCapability::Scale | native::DisplayCapability::Rotation,
            edid_key: "key".into(),
            base_connector_key: "eDP".into(),
            path_topology: vec!["mst".into()],
            make: "DEL".into(),
            model: "Panel".into(),
            modes: vec![mode.clone()],
            native_mode: Some(mode.clone()),
            current_mode: Some(mode),
            ..Default::default()
        }],
    }
}
fn request(rotation: u32, scale: u32) -> wire::Configuration {
    (
        "instance".into(),
        3,
        7,
        vec![(
            "panel".into(),
            true,
            (
                1920,
                1080,
                60000,
                148500,
                2020,
                1130,
                0x80000000,
                true,
                "Mode".into(),
            ),
            scale,
            rotation,
        )],
        "panel".into(),
        vec![],
        vec![],
    )
}
#[test]
fn source_wire_signatures_are_exact_legacy_tuples() {
    assert_eq!(signature_of::<wire::Mode>().to_string(), "(iiiiiiubbs)");
    assert_eq!(
        signature_of::<wire::RequestedMode>().to_string(),
        "(iiiiiiubs)"
    );
    assert_eq!(
        signature_of::<wire::PhysicalDisplay>().to_string(),
        "(sssssssasssiiuuua(iiiiiiubbs))"
    );
    assert_eq!(
        signature_of::<wire::LogicalDisplay>().to_string(),
        "(ssasiiiiiiiiuub)"
    );
    assert_eq!(
        signature_of::<wire::DisplayRequest>().to_string(),
        "(sb(iiiiiiubs)uu)"
    );
    assert_eq!(signature_of::<wire::Placement>().to_string(), "(ssui)");
    assert_eq!(signature_of::<wire::HdrState>().to_string(), "(sbbbss)");
    assert_eq!(
        signature_of::<wire::Configuration>().to_string_no_parens(),
        "stta(sb(iiiiiiubs)uu)sa(ssui)aas"
    );
    assert_eq!(
        signature_of::<wire::State>().to_string_no_parens(),
        "sstta(sssssssasssiiuuua(iiiiiiubbs))a(ssasiiiiiiiiuub)a(ssui)st"
    );
    assert_eq!(
        signature_of::<wire::OperationFinished>().to_string_no_parens(),
        "sbbusastt"
    );
    assert_eq!(
        signature_of::<wire::PreviewChanged>().to_string_no_parens(),
        "sttt"
    );
}
#[test]
fn source_wire_unknown_discriminants_keep_validation_precedence_and_scale_fallback() {
    let hardware = hardware();
    let parsed = wire::from_wire(request(7, 0));
    assert_eq!(parsed.displays[0].scale.numerator(), 120);
    assert_eq!(parsed.displays[0].rotation.raw(), 7);
    assert_eq!(parsed.displays[0].color, None);
    assert!(!parsed.allow_mode_fallback && !parsed.restoring_preview);
    assert_eq!(
        validate_extended(&hardware, 6, &parsed).error.code,
        native::DisplayErrorCode::StaleConfiguration
    );
    let result = validate_extended(&hardware, 7, &parsed);
    assert_eq!(
        result.error.code,
        native::DisplayErrorCode::UnsupportedProperty
    );
    assert_eq!(result.error.message, "The requested rotation is unknown");
    let mut raw = request(0, 150);
    raw.5.push(("panel".into(), "panel".into(), 9, 0));
    let parsed = wire::from_wire(raw);
    assert_eq!(parsed.placements[0].edge.raw(), 9);
    assert_eq!(
        validate_extended(&hardware, 7, &parsed).error.message,
        "A placement names an unknown edge"
    );
}
#[test]
fn source_state_serializes_actual_native_manager_and_current_mode() {
    let main = MainLoop::new().unwrap();
    let hardware = hardware();
    let manager = Rc::new(DisplayManager::default());
    let native_delegate =
        CallbackNativeDisplayDelegate::new(main.event_loop(), hardware.clone(), None, None, None);
    let controller = DisplayConfigurationController::new(
        main.event_loop(),
        manager.clone(),
        native_delegate,
        DisplayPreferences::new("/tmp/nonexistent-lawn-wire-preferences.json".into()),
    );
    let empty = wire::get_state(&manager, &controller);
    assert_eq!(empty.0, "");
    assert_eq!(empty.2, 0);
    assert!(empty.4.is_empty());
    assert!(manager.install_hardware(hardware.clone(), None));
    let state = wire::get_state(&manager, &controller);
    assert_eq!(state.4[0].0, "panel");
    assert_eq!(state.4[0].14, 150);
    assert!(state.4[0].15[0].8);
    assert_eq!(state.4[0].15[0].6, 0x80000000);
    let panel = native::DisplayId::new("panel");
    let bounds = Rect::new(-100, 200, 1080, 1920);
    assert!(manager.install_applied(
        native::AppliedConfiguration {
            compositor_instance_id: "instance".into(),
            topology_generation: 3,
            revision: 7,
            physical_displays: hardware.displays.clone(),
            logical_displays: vec![native::LogicalDisplay {
                id: panel.clone(),
                destinations: vec![panel],
                wayland_name: "WL-1".into(),
                bounds,
                work_area: bounds,
                rotation: native::DisplayRotation::Rotate90,
                primary: true,
                ..Default::default()
            }],
            ..Default::default()
        },
        None
    ));
    let state = wire::get_state(&manager, &controller);
    assert_eq!((state.2, state.3), (3, 7));
    assert_eq!(state.5[0].1, "WL-1");
    assert_eq!((state.5[0].3, state.5[0].4, state.5[0].12), (-100, 200, 1));
    let message = Message::signal(
        "/ru/medusium/lawn/DisplayConfig",
        "ru.medusium.lawn.DisplayConfig1",
        "TestStateWire",
    )
    .unwrap()
    .build(&state)
    .unwrap();
    assert_eq!(
        message.body().signature().to_string_no_parens(),
        "sstta(sssssssasssiiuuua(iiiiiiubbs))a(ssasiiiiiiiiuub)a(ssui)st"
    );
    let decoded: wire::State = message.body().deserialize().unwrap();
    assert_eq!(
        (decoded.0, decoded.1, decoded.2, decoded.3),
        (state.0, state.1, state.2, state.3)
    );
    assert_eq!(decoded.4[0].0, state.4[0].0);
    assert_eq!(decoded.4[0].15, state.4[0].15);
    assert_eq!(decoded.5[0].1, state.5[0].1);
    assert_eq!(decoded.5[0].2, state.5[0].2);
    assert_eq!(
        (decoded.5[0].3, decoded.5[0].4, decoded.5[0].12),
        (state.5[0].3, state.5[0].4, state.5[0].12)
    );
    assert_eq!(
        (decoded.6, decoded.7, decoded.8),
        (state.6, state.7, state.8)
    );
    let row = wire::hdr_to_wire(
        &native::DisplayId::new("panel"),
        &HdrOutputState {
            supported: true,
            requested: true,
            active: false,
            status: HdrStatus::Requested,
            detail: "Pending".into(),
            ..Default::default()
        },
    );
    assert_eq!(
        row,
        (
            "panel".into(),
            true,
            true,
            false,
            "requested".into(),
            "Pending".into()
        )
    );
}
