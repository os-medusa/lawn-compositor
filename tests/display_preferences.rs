// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::output_scale::OutputScale,
    core::preferences::set_config_home_for_testing,
    display::{display_preferences::DisplayPreferences, display_types::*},
};
use lawn_toolkit::base::{geometry::Size, uuid::Uuid};
use std::{fs, path::PathBuf};
struct Fixture {
    directory: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let directory =
            std::env::temp_dir().join(format!("lawn-display-preferences-{}", Uuid::generate()));
        fs::create_dir_all(&directory).unwrap();
        Self { directory }
    }
    fn path(&self) -> PathBuf {
        self.directory.join("display.json")
    }
    fn prefs(&self) -> DisplayPreferences {
        DisplayPreferences::new(self.path())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}
fn hardware() -> HardwareSnapshot {
    let mode = DisplayMode {
        pixel_size: Size::new(1920, 1080),
        refresh_millihz: 60000,
        pixel_clock_khz: 148500,
        horizontal_total: 2020,
        vertical_total: 1130,
        flags: 0,
        name: "mode".into(),
        preferred: true,
    };
    let display = DisplaySnapshot {
        session_id: DisplayId::new("output-a"),
        persistent_key: "edid-a".into(),
        port_key: "port-a".into(),
        connector_name: "eDP-1".into(),
        device_path: "/dev/dri/card0".into(),
        physical_size_mm: Size::new(300, 190),
        modes: vec![mode.clone()],
        current_mode: Some(mode),
        ..Default::default()
    };
    HardwareSnapshot {
        compositor_instance_id: "instance".into(),
        seat_id: "seat0".into(),
        topology_generation: 1,
        displays: vec![display],
    }
}
fn configuration(hardware: &HardwareSnapshot) -> DisplayConfiguration {
    let primary = DisplayId::new("output-a");
    DisplayConfiguration {
        base: DisplayConfigurationBase {
            compositor_instance_id: hardware.compositor_instance_id.clone(),
            topology_generation: hardware.topology_generation,
            applied_revision: 1,
        },
        primary: primary.clone(),
        displays: vec![DisplayRequest {
            display: primary,
            mode: hardware.displays[0].modes[0].clone(),
            scale: OutputScale::from_numerator(150).unwrap(),
            ..Default::default()
        }],
        ..Default::default()
    }
}
#[test]
fn source_saved_file_keeps_its_format() {
    let f = Fixture::new();
    let devices = hardware();
    assert!(f.prefs().save(&devices, &configuration(&devices), None));
    assert_eq!(
        fs::read_to_string(f.path()).unwrap(),
        r#"{
    "monitors": {
        "edid-a": {
            "mode": {
                "flags": 0,
                "height": 1080,
                "horizontalTotal": 2020,
                "name": "mode",
                "pixelClockKHz": 148500,
                "refreshMilliHz": 60000,
                "verticalTotal": 1130,
                "width": 1920
            },
            "preferredPort": "port-a",
            "rotation": 0,
            "scale120": 150
        }
    },
    "topologies": {
        "edid-a": {
            "enabled": [
                "edid-a"
            ],
            "mirrorGroups": [
            ],
            "placements": [
            ],
            "primary": "edid-a"
        }
    },
    "version": 2
}
"#
    );
}
#[test]
fn source_restores_what_it_saved() {
    let f = Fixture::new();
    let devices = hardware();
    assert!(f.prefs().save(&devices, &configuration(&devices), None));
    let restored = f.prefs().restore(&devices, 4, None).unwrap();
    assert_eq!(restored.displays.len(), 1);
    assert_eq!(restored.displays[0].scale.numerator(), 150);
    assert_eq!(restored.primary, DisplayId::new("output-a"));
    assert_eq!(restored.base.applied_revision, 4);
    assert_eq!(f.prefs().persistent_keys(), vec!["edid-a"]);
}
// Scope the same default path used by startup and the native controller
// without consulting or modifying the real user's config directory.
#[test]
fn default_lawn_preferences_ignore_cutefish_and_restore_after_restart() {
    let f = Fixture::new();
    set_config_home_for_testing(f.directory.clone());
    struct ResetConfigHome;
    impl Drop for ResetConfigHome {
        fn drop(&mut self) {
            set_config_home_for_testing(PathBuf::new());
        }
    }
    let _reset = ResetConfigHome;
    let legacy = f.directory.join("cutefish/display.json");
    let lawn = f
        .directory
        .join("medusium/ru.medusium.lawn.DisplayConfig.json");
    let devices = hardware();
    let mut request = configuration(&devices);
    request.displays[0].scale = OutputScale::from_numerator(180).unwrap();
    assert!(DisplayPreferences::new(legacy.clone()).save(&devices, &request, None));
    let legacy_bytes = fs::read(&legacy).unwrap();

    let defaults = DisplayPreferences::new(PathBuf::new());
    assert!(defaults.persistent_keys().is_empty());
    assert!(defaults.restore(&devices, 2, None).is_none());
    assert!(!lawn.exists());

    request.displays[0].scale = OutputScale::from_numerator(150).unwrap();
    assert!(defaults.save(&devices, &request, None));
    drop(defaults);
    assert!(lawn.is_file());
    let restarted = DisplayPreferences::new(PathBuf::new());
    assert_eq!(restarted.persistent_keys(), vec!["edid-a"]);
    let restored = restarted.restore(&devices, 4, None).unwrap();
    assert_eq!(restored.displays[0].scale.numerator(), 150);
    assert_eq!(restored.primary, DisplayId::new("output-a"));
    assert_eq!(restored.base.applied_revision, 4);
    assert_eq!(fs::read(legacy).unwrap(), legacy_bytes);
}
#[test]
fn source_fractional_numbers_fall_back() {
    let f = Fixture::new();
    fs::write(
        f.path(),
        r#"{"version": 2.0,
        "monitors": {"edid-a": {"scale120": 150.5, "rotation": 1}},
        "topologies": {"edid-a": {"enabled": ["edid-a"], "primary": "edid-a"}}}"#,
    )
    .unwrap();
    let restored = f.prefs().restore(&hardware(), 1, None).unwrap();
    assert_eq!(restored.displays.len(), 1);
    assert_eq!(restored.displays[0].scale.numerator(), 180);
    assert_eq!(restored.displays[0].rotation, DisplayRotation::Rotate90);
}
#[test]
fn source_legacy_layout_write_preserves_color_for_same_monitor() {
    let f = Fixture::new();
    let mut devices = hardware();
    let mut request = configuration(&devices);
    request.displays[0].color = Some(OutputColorSettings {
        hdr: true,
        reference_white: 300,
    });
    assert!(f.prefs().save(&devices, &request, None));
    request.displays[0].color = None;
    assert!(f.prefs().save(&devices, &request, None));
    devices.displays[0].session_id = DisplayId::new("after-replug");
    let restored = f.prefs().restore(&devices, 2, None).unwrap();
    let output = &restored.displays[0];
    assert_eq!(output.display.value(), "after-replug");
    assert_eq!(
        output.color,
        Some(OutputColorSettings {
            hdr: true,
            reference_white: 300
        })
    );
}
#[test]
fn source_invalid_color_does_not_discard_geometry_or_request_hdr() {
    let f = Fixture::new();
    fs::write(f.path(),r#"{"version":2,"monitors":{"edid-a":{"color":{"hdr":true,"referenceWhite":220.5},"scale120":180}},"topologies":{"edid-a":{"enabled":["edid-a"],"primary":"edid-a"}}}"#).unwrap();
    let restored = f.prefs().restore(&hardware(), 1, None).unwrap();
    assert_eq!(restored.displays.len(), 1);
    assert_eq!(restored.displays[0].scale.numerator(), 180);
    assert!(restored.displays[0].color.is_none());
}
#[test]
fn source_new_monitor_pair_inherits_only_known_confirmed_color() {
    let f = Fixture::new();
    let mut devices = hardware();
    let mut request = configuration(&devices);
    request.displays[0].color = Some(OutputColorSettings {
        hdr: true,
        reference_white: 254,
    });
    assert!(f.prefs().save(&devices, &request, None));
    let other = DisplaySnapshot {
        session_id: DisplayId::new("output-b"),
        persistent_key: "edid-b".into(),
        port_key: "port-b".into(),
        ..devices.displays[0].clone()
    };
    devices.displays.push(other.clone());
    assert!(f.prefs().restore(&devices, 5, None).is_none());
    request.displays[0].color = None;
    request.displays.push(DisplayRequest {
        display: other.session_id,
        ..request.displays[0].clone()
    });
    f.prefs().restore_known_colors(&devices, &mut request);
    assert_eq!(
        request.displays[0].color,
        Some(OutputColorSettings {
            hdr: true,
            reference_white: 254
        })
    );
    assert!(request.displays[1].color.is_none());
    request.displays[0].color = Some(OutputColorSettings::default());
    f.prefs().restore_known_colors(&devices, &mut request);
    assert_eq!(
        request.displays[0].color,
        Some(OutputColorSettings::default())
    );
}
#[test]
fn source_legacy_device_path_and_session_alias_profiles_restore_current_identity() {
    let f = Fixture::new();
    let mut devices = hardware();
    devices.displays[0].persistent_key = "port:stable-card/DP-1".into();
    devices.displays[0].port_key = "stable-card/DP-1".into();
    fs::write(f.path(),r#"{"version":2,"monitors":{"port:/dev/dri/card0/DP-1":{"scale120":210,"rotation":2}},"topologies":{"port:/dev/dri/card0/DP-1":{"enabled":["port:/dev/dri/card0/DP-1"],"primary":"port:/dev/dri/card0/DP-1"}}}"#).unwrap();
    let restored = f.prefs().restore(&devices, 2, None).unwrap();
    assert_eq!(restored.primary, DisplayId::new("output-a"));
    assert!(restored.displays[0].enabled);
    assert_eq!(restored.displays[0].scale.numerator(), 210);
    fs::write(f.path(),r#"{"version":2,"monitors":{"session:eDP-1":{"scale120":240,"rotation":3}},"topologies":{"session:eDP-1@port:eDP-1":{"enabled":["session:eDP-1"],"primary":"session:eDP-1"}}}"#).unwrap();
    let restored = f.prefs().restore(&devices, 2, None).unwrap();
    assert_eq!(restored.primary, DisplayId::new("output-a"));
    assert_eq!(restored.displays[0].scale.numerator(), 240);
    assert_eq!(restored.displays[0].rotation, DisplayRotation::Rotate270);
}
#[test]
fn source_preferences_reject_unsupported_schema_and_oversized_file() {
    let f = Fixture::new();
    fs::write(f.path(), r#"{"version":3}"#).unwrap();
    let mut error = DisplayError::default();
    assert!(
        f.prefs()
            .restore(&hardware(), 1, Some(&mut error))
            .is_none()
    );
    assert_eq!(error.code, DisplayErrorCode::PersistenceFailed);
    assert_eq!(
        error.message,
        "Display preferences have an unsupported schema"
    );
    fs::write(f.path(), vec![b' '; 1024 * 1024 + 1]).unwrap();
    assert!(
        f.prefs()
            .restore(&hardware(), 1, Some(&mut error))
            .is_none()
    );
    assert_eq!(error.message, "Display preferences cannot be read safely");
}
