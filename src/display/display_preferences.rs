// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/display/display_prefs.h/.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{display_types::*, recommended_scale::recommended_scale};
use crate::{compositor::output_scale::OutputScale, core::preferences::lawn_preferences_directory};
use lawn_toolkit::base::{file, geometry::Size, json::Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
const SCHEMA_VERSION: i32 = 2;
const MAXIMUM_FILE_SIZE: u64 = 1024 * 1024;
fn fail(error: Option<&mut DisplayError>, message: &str) {
    if let Some(error) = error {
        *error = DisplayError {
            code: DisplayErrorCode::PersistenceFailed,
            message: message.into(),
            affected_displays: vec![],
        };
    }
}
fn int_value(value: &Value, fallback: i32) -> i32 {
    let Value::Number(number) = value else {
        return fallback;
    };
    if !number.is_finite()
        || *number != number.trunc()
        || *number < f64::from(i32::MIN)
        || *number > f64::from(i32::MAX)
    {
        fallback
    } else {
        *number as i32
    }
}
fn text(value: impl Into<String>) -> Value {
    Value::String(value.into())
}
fn number(value: i32) -> Value {
    Value::Number(f64::from(value))
}
fn object<const N: usize>(members: [(&str, Value); N]) -> Value {
    Value::object(
        members
            .into_iter()
            .map(|(key, v)| (key.to_string(), v))
            .collect(),
    )
}
fn blank() -> Value {
    Value::object(vec![])
}
fn monitor_color(monitor: &Value) -> Option<OutputColorSettings> {
    let color = &monitor["color"];
    let white = int_value(&color["referenceWhite"], 0);
    let Value::Bool(hdr) = color["hdr"] else {
        return None;
    };
    (80..=400).contains(&white).then_some(OutputColorSettings {
        hdr,
        reference_white: white,
    })
}
fn sorted(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        Value::Object(members) => Value::object(
            members
                .iter()
                .map(|(key, member)| (key.clone(), sorted(member)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        _ => value.clone(),
    }
}
fn read_bounded(path: &Path) -> Option<String> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAXIMUM_FILE_SIZE {
        return None;
    }
    let mut text = String::new();
    file.take(MAXIMUM_FILE_SIZE + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() as u64 <= MAXIMUM_FILE_SIZE).then_some(text)
}
fn snapshot_for_id<'a>(
    hardware: &'a HardwareSnapshot,
    id: &DisplayId,
) -> Option<&'a DisplaySnapshot> {
    hardware
        .displays
        .iter()
        .find(|display| &display.session_id == id)
}
fn snapshot_for_key<'a>(hardware: &'a HardwareSnapshot, key: &str) -> Option<&'a DisplaySnapshot> {
    let mut matches = hardware
        .displays
        .iter()
        .filter(|display| display.persistent_key == key);
    let found = matches.next()?;
    matches.next().is_none().then_some(found)
}
fn mode_to_json(mode: &DisplayMode) -> Value {
    object([
        ("width", number(mode.pixel_size.width)),
        ("height", number(mode.pixel_size.height)),
        ("refreshMilliHz", number(mode.refresh_millihz)),
        ("pixelClockKHz", number(mode.pixel_clock_khz)),
        ("horizontalTotal", number(mode.horizontal_total)),
        ("verticalTotal", number(mode.vertical_total)),
        ("flags", number(mode.flags as i32)),
        ("name", text(&mode.name)),
    ])
}
fn mode_from_json(display: &DisplaySnapshot, value: &Value) -> Option<DisplayMode> {
    let request = DisplayMode {
        pixel_size: Size::new(
            int_value(&value["width"], 0),
            int_value(&value["height"], 0),
        ),
        refresh_millihz: int_value(&value["refreshMilliHz"], 0),
        pixel_clock_khz: int_value(&value["pixelClockKHz"], 0),
        horizontal_total: int_value(&value["horizontalTotal"], 0),
        vertical_total: int_value(&value["verticalTotal"], 0),
        flags: int_value(&value["flags"], 0) as u32,
        name: value["name"].as_str("").into(),
        ..Default::default()
    };
    display
        .modes
        .iter()
        .find(|mode| mode.stable_key() == request.stable_key())
        .cloned()
}
fn key_for_id(hardware: &HardwareSnapshot, id: &DisplayId) -> String {
    snapshot_for_id(hardware, id).map_or(String::new(), |display| display.persistent_key.clone())
}
fn joined(mut keys: Vec<String>) -> String {
    keys.sort();
    keys.join("|")
}
fn object_member(value: &Value, key: &str) -> Value {
    match &value[key] {
        Value::Object(_) => value[key].clone(),
        _ => blank(),
    }
}
fn translate(value: &Value, aliases: &BTreeMap<String, String>) -> Value {
    match value {
        Value::String(key) => aliases.get(key).map_or_else(|| value.clone(), text),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|member| translate(member, aliases))
                .collect(),
        ),
        Value::Object(members) => Value::object(
            members
                .iter()
                .map(|(key, member)| (key.clone(), translate(member, aliases)))
                .collect(),
        ),
        _ => value.clone(),
    }
}
pub struct DisplayPreferences {
    path: PathBuf,
}
impl DisplayPreferences {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path: if path.as_os_str().is_empty() {
                lawn_preferences_directory().join("ru.medusium.lawn.DisplayConfig.json")
            } else {
                path
            },
        }
    }
    pub fn persistent_keys(&self) -> Vec<String> {
        let Some(root) = read_bounded(&self.path).and_then(|text| Value::parse(&text)) else {
            return vec![];
        };
        if int_value(&root["version"], 0) != SCHEMA_VERSION {
            return vec![];
        }
        root["monitors"]
            .to_object()
            .iter()
            .map(|(key, _)| key.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
    pub fn restore_known_colors(
        &self,
        hardware: &HardwareSnapshot,
        configuration: &mut DisplayConfiguration,
    ) {
        let Some(root) = read_bounded(&self.path).and_then(|text| Value::parse(&text)) else {
            return;
        };
        if int_value(&root["version"], 0) != SCHEMA_VERSION {
            return;
        }
        for request in &mut configuration.displays {
            if request.color.is_none()
                && let Some(display) = snapshot_for_id(hardware, &request.display)
            {
                request.color = monitor_color(&root["monitors"][display.persistent_key.as_str()]);
            }
        }
    }
    pub fn topology_key(hardware: &HardwareSnapshot) -> String {
        joined(
            hardware
                .displays
                .iter()
                .map(|display| display.persistent_key.clone())
                .collect(),
        )
    }
    pub fn save(
        &self,
        hardware: &HardwareSnapshot,
        configuration: &DisplayConfiguration,
        error: Option<&mut DisplayError>,
    ) -> bool {
        let mut monitors = blank();
        let mut enabled = Value::Array(vec![]);
        for request in &configuration.displays {
            let Some(display) = snapshot_for_id(hardware, &request.display) else {
                continue;
            };
            let mut monitor = object([
                ("preferredPort", text(&display.port_key)),
                ("mode", mode_to_json(&request.mode)),
                ("scale120", number(request.scale.numerator() as i32)),
                ("rotation", number(request.rotation.raw() as i32)),
            ]);
            if let Some(color) = request.color {
                monitor.insert(
                    "color".into(),
                    object([
                        ("hdr", Value::Bool(color.hdr)),
                        ("referenceWhite", number(color.reference_white)),
                    ]),
                );
            }
            monitors.insert(display.persistent_key.clone(), monitor);
            if request.enabled {
                enabled.append(text(&display.persistent_key));
            }
        }
        let placements = Value::Array(
            configuration
                .placements
                .iter()
                .map(|placement| {
                    object([
                        ("display", text(key_for_id(hardware, &placement.display))),
                        ("parent", text(key_for_id(hardware, &placement.parent))),
                        ("edge", number(placement.edge.raw() as i32)),
                        ("offset", number(placement.offset)),
                    ])
                })
                .collect(),
        );
        let mirrors = Value::Array(
            configuration
                .mirror_groups
                .iter()
                .map(|group| {
                    Value::Array(
                        group
                            .iter()
                            .map(|id| text(key_for_id(hardware, id)))
                            .collect(),
                    )
                })
                .collect(),
        );
        let profile = object([
            (
                "primary",
                text(key_for_id(hardware, &configuration.primary)),
            ),
            ("enabled", enabled),
            ("placements", placements),
            ("mirrorGroups", mirrors),
        ]);
        let previous = read_bounded(&self.path)
            .and_then(|text| Value::parse(&text))
            .filter(|root| {
                matches!(root, Value::Object(_)) && int_value(&root["version"], 0) == SCHEMA_VERSION
            })
            .unwrap_or_else(blank);
        let mut merged = object_member(&previous, "monitors");
        for (key, value) in monitors.to_object() {
            let mut entry = value.clone();
            if !entry.contains("color")
                && matches!(&merged[key.as_str()]["color"], Value::Object(_))
            {
                entry.insert("color".into(), merged[key.as_str()]["color"].clone());
            }
            merged.insert(key.clone(), entry);
        }
        let mut topologies = object_member(&previous, "topologies");
        topologies.insert(Self::topology_key(hardware), profile);
        let root = object([
            ("version", number(SCHEMA_VERSION)),
            ("monitors", merged),
            ("topologies", topologies),
        ]);
        self.write_preferences(root, error)
    }
    /// A confirmed color preview edits exactly one monitor's color. It is
    /// not an instruction to persist the currently lit topology (which may
    /// be temporarily degraded), or to replace mode/scale entries elsewhere.
    pub(super) fn save_color(
        &self,
        hardware: &HardwareSnapshot,
        id: &DisplayId,
        color: OutputColorSettings,
        error: Option<&mut DisplayError>,
    ) -> bool {
        let Some(display) = snapshot_for_id(hardware, id)
            .filter(|d| snapshot_for_key(hardware, &d.persistent_key).is_some())
        else {
            fail(error, "The monitor identity is unavailable or ambiguous");
            return false;
        };
        if !color.is_valid() {
            fail(error, "Invalid monitor color");
            return false;
        }
        let previous = match read_bounded(&self.path).and_then(|text| Value::parse(&text)) {
            Some(root)
                if matches!(root, Value::Object(_))
                    && int_value(&root["version"], 0) == SCHEMA_VERSION =>
            {
                root
            }
            None if !self.path.exists() => blank(),
            _ => {
                fail(error, "Display preferences cannot be read safely");
                return false;
            }
        };
        let mut monitors = object_member(&previous, "monitors");
        let mut entry = object_member(&monitors, &display.persistent_key);
        entry.insert(
            "color".into(),
            object([
                ("hdr", Value::Bool(color.hdr)),
                ("referenceWhite", number(color.reference_white)),
            ]),
        );
        monitors.insert(display.persistent_key.clone(), entry);
        let root = object([
            ("version", number(SCHEMA_VERSION)),
            ("monitors", monitors),
            ("topologies", object_member(&previous, "topologies")),
        ]);
        self.write_preferences(root, error)
    }
    fn write_preferences(&self, root: Value, error: Option<&mut DisplayError>) -> bool {
        if std::path::absolute(&self.path)
            .and_then(|path| fs::create_dir_all(path.parent().unwrap_or(Path::new("."))))
            .is_err()
        {
            fail(error, "Could not create the display preference directory");
            return false;
        }
        if file::write_atomically(&self.path, sorted(&root).serialize(false)).is_err() {
            fail(error, "Could not atomically save display preferences");
            return false;
        }
        true
    }
    pub fn restore(
        &self,
        hardware: &HardwareSnapshot,
        applied_revision: u64,
        error: Option<&mut DisplayError>,
    ) -> Option<DisplayConfiguration> {
        if !self.path.exists() {
            return None;
        }
        let Some(text) = read_bounded(&self.path) else {
            fail(error, "Display preferences cannot be read safely");
            return None;
        };
        let Some(root) =
            Value::parse(&text).filter(|root| int_value(&root["version"], 0) == SCHEMA_VERSION)
        else {
            fail(error, "Display preferences have an unsupported schema");
            return None;
        };
        let topologies = &root["topologies"];
        let mut profile = object_member(topologies, &Self::topology_key(hardware));
        let mut monitors = object_member(&root, "monitors");
        if profile.size() == 0 {
            let mut old_topology = vec![];
            let mut aliases = BTreeMap::new();
            let mut defaults = BTreeMap::new();
            // Snapshot both migration sources before changing any canonical
            // entries. Session monitor records, when present, supersede old
            // device-path records; otherwise those path defaults still apply.
            let original = monitors.clone();
            for display in &hardware.displays {
                let old_port = format!(
                    "{}/{}",
                    display.device_path,
                    display.port_key.rsplit('/').next().unwrap_or("")
                );
                let mut old_key = display.persistent_key.clone();
                if old_key.starts_with("port:") {
                    old_key = format!("port:{old_port}");
                } else if old_key.starts_with("virtual:") {
                    old_key = format!("virtual:{old_port}");
                } else if let Some((base, _)) = old_key.split_once('@') {
                    old_key = format!("{base}@{old_port}");
                }
                aliases.insert(old_key.clone(), display.persistent_key.clone());
                old_topology.push(old_key.clone());
                if original.contains(&old_key) {
                    defaults.insert(
                        display.persistent_key.clone(),
                        object_member(&original, &old_key),
                    );
                }
            }
            profile = object_member(topologies, &joined(old_topology));
            if profile.size() == 0 {
                aliases.clear();
                let mut old_topology = vec![];
                for display in &hardware.displays {
                    let old_key = format!("session:{}", display.connector_name);
                    aliases.insert(old_key.clone(), display.persistent_key.clone());
                    old_topology.push(format!("{old_key}@port:{}", display.connector_name));
                    if original.contains(&old_key) {
                        defaults.insert(
                            display.persistent_key.clone(),
                            object_member(&original, &old_key),
                        );
                    }
                }
                profile = object_member(topologies, &joined(old_topology));
            }
            // An already saved canonical monitor field is newer than its
            // legacy alias (particularly a color-only confirmation). Missing
            // fields inherit the migration source, never the reverse.
            for (canonical, mut merged) in defaults {
                for (key, value) in object_member(&original, &canonical).to_object() {
                    merged.insert(key.clone(), value.clone());
                }
                monitors.insert(canonical, merged);
            }
            profile = translate(&profile, &aliases);
        }
        if profile.size() == 0 {
            return None;
        }
        let mut result = DisplayConfiguration {
            base: DisplayConfigurationBase {
                compositor_instance_id: hardware.compositor_instance_id.clone(),
                topology_generation: hardware.topology_generation,
                applied_revision,
            },
            ..Default::default()
        };
        let enabled: BTreeSet<_> = profile["enabled"]
            .to_array()
            .iter()
            .map(|value| value.as_str(""))
            .collect();
        for display in &hardware.displays {
            let saved = object_member(&monitors, &display.persistent_key);
            let Some(mode) = mode_from_json(display, &object_member(&saved, "mode"))
                .or_else(|| display.native_mode.clone())
                .or_else(|| display.current_mode.clone())
            else {
                continue;
            };
            let scale120 = int_value(
                &saved["scale120"],
                recommended_scale(display).numerator() as i32,
            );
            let Some(scale) = u32::try_from(scale120)
                .ok()
                .and_then(OutputScale::from_numerator)
            else {
                continue;
            };
            let rotation = DisplayRotation::try_from(int_value(&saved["rotation"], 0) as u32)
                .unwrap_or_default();
            result.displays.push(DisplayRequest {
                display: display.session_id.clone(),
                enabled: enabled.contains(display.persistent_key.as_str()),
                mode,
                scale,
                rotation,
                color: monitor_color(&saved),
            });
        }
        if let Some(primary) = snapshot_for_key(hardware, profile["primary"].as_str("")) {
            result.primary = primary.session_id.clone();
        }
        for item in profile["placements"].to_array() {
            if let (Some(display), Some(parent), Ok(edge)) = (
                snapshot_for_key(hardware, item["display"].as_str("")),
                snapshot_for_key(hardware, item["parent"].as_str("")),
                LayoutEdge::try_from(int_value(&item["edge"], 0) as u32),
            ) {
                result.placements.push(DisplayPlacement {
                    display: display.session_id.clone(),
                    parent: parent.session_id.clone(),
                    edge,
                    offset: int_value(&item["offset"], 0),
                });
            }
        }
        for value in profile["mirrorGroups"].to_array() {
            let group: Vec<_> = value
                .to_array()
                .iter()
                .filter_map(|key| {
                    snapshot_for_key(hardware, key.as_str(""))
                        .map(|display| display.session_id.clone())
                })
                .collect();
            if group.len() > 1 {
                result.mirror_groups.push(group);
            }
        }
        Some(result)
    }
}

#[cfg(test)]
mod color_delta_migration_tests {
    use super::*;
    use lawn_toolkit::base::uuid::Uuid;
    #[test]
    fn color_only_save_preserves_legacy_port_and_session_profile_metadata() {
        let root = std::env::temp_dir().join(format!("lawn-color-delta-{}", Uuid::generate()));
        fs::create_dir_all(&root).unwrap();
        let path = root.join("display.json");
        let prefs = DisplayPreferences::new(path.clone());
        let mode = DisplayMode {
            pixel_size: Size::new(1920, 1080),
            refresh_millihz: 60_000,
            pixel_clock_khz: 148500,
            horizontal_total: 2200,
            vertical_total: 1125,
            name: "mode".into(),
            ..Default::default()
        };
        let id = DisplayId::new("output-a");
        let hw = HardwareSnapshot {
            compositor_instance_id: "instance".into(),
            seat_id: "seat0".into(),
            topology_generation: 1,
            displays: vec![DisplaySnapshot {
                session_id: id.clone(),
                persistent_key: "port:stable-card/DP-1".into(),
                port_key: "stable-card/DP-1".into(),
                connector_name: "eDP-1".into(),
                device_path: "/dev/dri/card0".into(),
                native_mode: Some(mode.clone()),
                modes: vec![mode],
                physical_size_mm: Size::new(600, 340),
                ..Default::default()
            }],
        };
        for (monitor, alias, profile) in [
            (
                "port:/dev/dri/card0/DP-1",
                "port:/dev/dri/card0/DP-1",
                "port:/dev/dri/card0/DP-1",
            ),
            ("session:eDP-1", "session:eDP-1", "session:eDP-1@port:eDP-1"),
            (
                "port:/dev/dri/card0/DP-1",
                "session:eDP-1",
                "session:eDP-1@port:eDP-1",
            ),
        ] {
            fs::write(&path,format!(r#"{{"version":2,"monitors":{{"{monitor}":{{"scale120":210,"rotation":2,"color":{{"hdr":false,"referenceWhite":220}}}}}},"topologies":{{"{profile}":{{"enabled":["{alias}"],"primary":"{alias}"}}}}}}"#)).unwrap();
            let mut expected = prefs.restore(&hw, 1, None).unwrap();
            assert_eq!(expected.displays[0].scale.numerator(), 210);
            let color = OutputColorSettings {
                hdr: false,
                reference_white: 270,
            };
            assert!(prefs.save_color(&hw, &id, color, None));
            expected.displays[0].color = Some(color);
            assert_eq!(prefs.restore(&hw, 1, None).unwrap(), expected);
        }
        fs::remove_dir_all(root).unwrap();
    }
}
