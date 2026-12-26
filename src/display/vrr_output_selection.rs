// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Exact startup VRR selection by source persistent physical identity.
//! DisplayId identifies a current session, not the next compositor launch.
use super::display_types::{DisplayConnectionType, DisplayId, HardwareSnapshot};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VrrOutputSelection {
    keys: BTreeSet<String>,
}
impl VrrOutputSelection {
    pub fn from_keys(keys: &[String]) -> Result<Self, &'static str> {
        if keys.iter().any(|key| !valid_persistent_physical_key(key)) {
            return Err(
                "Invalid --vrr-output; expected an exact persistent physical edid: or port: display key",
            );
        }
        Ok(Self {
            keys: keys.iter().cloned().collect(),
        })
    }
    pub fn keys(&self) -> &BTreeSet<String> {
        &self.keys
    }
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
    /// Resolve the selection again against the current validated physical
    /// snapshot. A missing/unplugged or ambiguous key stays unselected.
    /// This proves only identity, not VRR capability, active topology,
    /// unmirrored layout, secure state or KMS acceptance.
    pub fn matches(&self, hardware: &HardwareSnapshot, id: &DisplayId) -> bool {
        if self.is_empty() || !hardware.is_valid() {
            return false;
        }
        let Some(display) = hardware
            .displays
            .iter()
            .find(|display| &display.session_id == id)
        else {
            return false;
        };
        matches!(
            display.connection_type,
            DisplayConnectionType::Internal | DisplayConnectionType::External
        ) && self.keys.contains(&display.persistent_key)
            && hardware
                .displays
                .iter()
                .filter(|other| other.persistent_key == display.persistent_key)
                .count()
                == 1
    }
}

fn valid_persistent_physical_key(key: &str) -> bool {
    if key.trim() != key || key.chars().any(char::is_control) || key.contains(['*', '?']) {
        return false;
    }
    // Source port_key has device_key/port_path. This is a literal saved
    // identity, not the connector's short name or a path lookup.
    let port = |value: &str| {
        value
            .rsplit_once('/')
            .is_some_and(|(device, path)| !device.is_empty() && !path.is_empty())
    };
    if let Some(value) = key.strip_prefix("port:") {
        return port(value);
    }
    let Some(value) = key.strip_prefix("edid:") else {
        return false;
    };
    let (digest, qualifier) = value
        .split_once('@')
        .map_or((value, None), |(digest, path)| (digest, Some(path)));
    // Source Edid::key is SHA256; duplicate monitors append the exact
    // current port key. Do not strip that qualifier or normalize case.
    digest.len() == 64
        && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        && qualifier.is_none_or(port)
}
