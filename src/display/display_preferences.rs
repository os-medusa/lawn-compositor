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
                if monitors.contains(&old_key) {
                    monitors.insert(
                        display.persistent_key.clone(),
                        monitors[old_key.as_str()].clone(),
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
                    if monitors.contains(&old_key) {
                        monitors.insert(
                            display.persistent_key.clone(),
                            monitors[old_key.as_str()].clone(),
                        );
                    }
                }
                profile = object_member(topologies, &joined(old_topology));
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
