// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original per-object property IDs and raw driver-provided values.
//! Use the Smithay DRM stack's safe low-level API for exact flag/range
//! semantics: drm-rs's typed ValueType conflates some property flags.
use drm_ffi::{DRM_MODE_PROP_ENUM, DRM_MODE_PROP_RANGE, mode};
use std::{
    collections::{BTreeMap, HashMap},
    os::fd::BorrowedFd,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Property {
    pub id: u32,
    pub value: u64,
    pub flags: u32,
    pub range: Option<(u64, u64)>,
    pub enums: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Default)]
pub struct DrmPropertyMap {
    properties: HashMap<String, Property>,
}

fn property_name(name: &[std::ffi::c_char]) -> String {
    let bytes: Vec<u8> = name
        .iter()
        .take_while(|&&ch| ch != 0)
        .map(|&ch| ch as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

impl DrmPropertyMap {
    /// Empty on failure; an unreadable single property is skipped as in the
    /// original. drm-ffi owns the ioctl buffers and retains raw UAPI flags.
    pub fn from_object(fd: BorrowedFd<'_>, object_id: u32, object_type: u32) -> Self {
        let mut map = Self::default();
        let mut ids = Vec::new();
        let mut values = Vec::new();
        if mode::get_properties(
            fd,
            object_id,
            object_type,
            Some(&mut ids),
            Some(&mut values),
        )
        .is_err()
        {
            return map;
        }
        for (id, value) in ids.into_iter().zip(values) {
            let mut ranges = Vec::new();
            let mut enums = Vec::new();
            let Ok(info) = mode::get_property(fd, id, Some(&mut ranges), Some(&mut enums)) else {
                continue;
            };
            let details = Property {
                id: info.prop_id,
                value,
                flags: info.flags,
                range: (info.flags & DRM_MODE_PROP_RANGE != 0 && ranges.len() == 2)
                    .then(|| (ranges[0], ranges[1])),
                enums: if info.flags & DRM_MODE_PROP_ENUM != 0 {
                    let mut entries = BTreeMap::new();
                    for entry in enums {
                        entries
                            .entry(property_name(&entry.name))
                            .or_insert(entry.value);
                    }
                    entries
                } else {
                    BTreeMap::new()
                },
            };
            map.insert_property(property_name(&info.name), details);
        }
        map
    }

    pub fn insert(&mut self, name: impl Into<String>, id: u32, value: u64) {
        self.insert_property(
            name,
            Property {
                id,
                value,
                ..Default::default()
            },
        );
    }
    pub fn insert_property(&mut self, name: impl Into<String>, property: Property) {
        self.properties.insert(name.into(), property);
    }
    pub fn contains(&self, name: &str) -> bool {
        self.properties.contains_key(name)
    }
    pub fn find(&self, name: &str) -> Option<&Property> {
        self.properties.get(name)
    }
    pub fn id(&self, name: &str) -> u32 {
        self.find(name).map_or(0, |p| p.id)
    }
    pub fn value(&self, name: &str) -> u64 {
        self.value_or(name, 0)
    }
    pub fn value_or(&self, name: &str, fallback: u64) -> u64 {
        self.find(name).map_or(fallback, |p| p.value)
    }
    pub fn missing<'a>(&self, required: &[&'a str]) -> Vec<&'a str> {
        required
            .iter()
            .copied()
            .filter(|name| !self.contains(name))
            .collect()
    }
    pub fn len(&self) -> usize {
        self.properties.len()
    }
    pub fn is_empty(&self) -> bool {
        self.properties.is_empty()
    }
}

use super::drm_device_api::AtomicRequest;
use crate::render::refresh_mode::RefreshMode;
use drm_ffi::{DRM_MODE_PROP_BLOB, DRM_MODE_PROP_IMMUTABLE};

/// Native atomic VRR is a property of the actual CRTC. The connector's
/// capability is separate; it never proves that VRR has been enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrmVrrProperties {
    enabled_property: u32,
    pub inherited_mode: RefreshMode,
}
impl DrmVrrProperties {
    fn boolean(property: &Property) -> bool {
        property.id != 0
            && property.flags
                & (drm_ffi::DRM_MODE_PROP_LEGACY_TYPE | drm_ffi::DRM_MODE_PROP_EXTENDED_TYPE)
                == DRM_MODE_PROP_RANGE
            && property.range == Some((0, 1))
            && property.value <= 1
    }
    /// Even a connector that cannot use VRR may need an inherited CRTC
    /// enable cleared. Validate the writable boolean independently.
    pub fn from_crtc(properties: &DrmPropertyMap) -> Option<Self> {
        let enabled = properties.find("VRR_ENABLED")?;
        if !Self::boolean(enabled) || enabled.flags & DRM_MODE_PROP_IMMUTABLE != 0 {
            return None;
        }
        Some(Self {
            enabled_property: enabled.id,
            inherited_mode: if enabled.value == 1 {
                RefreshMode::Variable
            } else {
                RefreshMode::Fixed
            },
        })
    }
    pub fn connector_capable(properties: &DrmPropertyMap) -> bool {
        properties
            .find("vrr_capable")
            .is_some_and(|property| Self::boolean(property) && property.value == 1)
    }
    pub(super) fn add_to(self, request: &mut AtomicRequest, crtc: u32, mode: RefreshMode) {
        request.add(
            crtc,
            self.enabled_property,
            u64::from(mode == RefreshMode::Variable),
        );
    }
}

/// RGB HDR10 signaling is possible only with all three mutable driver
/// properties and their original expected value types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrmHdrProperties {
    pub metadata_property: u32,
    pub colorspace_property: u32,
    pub max_bpc_property: u32,
    pub default_colorspace: u64,
    pub bt2020_colorspace: u64,
    pub previous_max_bpc: u64,
}

impl DrmHdrProperties {
    pub fn from_connector(properties: &DrmPropertyMap) -> Option<Self> {
        let metadata = properties.find("HDR_OUTPUT_METADATA")?;
        let color = properties.find("Colorspace")?;
        let bpc = properties.find("max bpc")?;
        let writable = |p: &Property, flag| {
            p.id != 0 && p.flags & flag != 0 && p.flags & DRM_MODE_PROP_IMMUTABLE == 0
        };
        let (min, max) = bpc.range?;
        if !writable(metadata, DRM_MODE_PROP_BLOB)
            || !writable(color, DRM_MODE_PROP_ENUM)
            || !writable(bpc, DRM_MODE_PROP_RANGE)
            || max < 10
            || bpc.value < min
            || bpc.value > max
        {
            return None;
        }
        Some(Self {
            metadata_property: metadata.id,
            colorspace_property: color.id,
            max_bpc_property: bpc.id,
            default_colorspace: *color.enums.get("Default")?,
            bt2020_colorspace: *color.enums.get("BT2020_RGB")?,
            previous_max_bpc: bpc.value,
        })
    }

    pub fn needs_sdr_reset(properties: &DrmPropertyMap) -> bool {
        if properties
            .find("HDR_OUTPUT_METADATA")
            .is_some_and(|metadata| {
                metadata.value != 0
                    && metadata.flags & DRM_MODE_PROP_BLOB != 0
                    && metadata.flags & DRM_MODE_PROP_IMMUTABLE == 0
            })
        {
            return true;
        }
        let Some(color) = properties.find("Colorspace") else {
            return false;
        };
        if color.flags & DRM_MODE_PROP_ENUM == 0
            || color.flags & DRM_MODE_PROP_IMMUTABLE != 0
            || !color.enums.contains_key("Default")
        {
            return false;
        }
        ["BT2020_RGB", "BT2020_YCC", "BT2020_CYCC"]
            .iter()
            .any(|name| {
                color
                    .enums
                    .get(*name)
                    .is_some_and(|value| *value == color.value)
            })
    }

    /// A previous master may leave HDR signaling even on a partially capable
    /// connector. Clear only the mutable metadata and known default color
    /// properties; do not change a bpc cap we never altered.
    pub fn clear_for_sdr(request: &mut AtomicRequest, connector: u32, properties: &DrmPropertyMap) {
        if let Some(metadata) = properties.find("HDR_OUTPUT_METADATA") {
            if metadata.flags & DRM_MODE_PROP_BLOB != 0
                && metadata.flags & DRM_MODE_PROP_IMMUTABLE == 0
            {
                request.add(connector, metadata.id, 0);
            }
        }
        if let Some(color) = properties.find("Colorspace") {
            if color.flags & DRM_MODE_PROP_ENUM != 0 && color.flags & DRM_MODE_PROP_IMMUTABLE == 0 {
                if let Some(default) = color.enums.get("Default") {
                    request.add(connector, color.id, *default);
                }
            }
        }
    }

    pub fn add_to(&self, request: &mut AtomicRequest, connector: u32, metadata_blob: u32) {
        let hdr = metadata_blob != 0;
        request.add(connector, self.metadata_property, u64::from(metadata_blob));
        request.add(
            connector,
            self.colorspace_property,
            if hdr {
                self.bt2020_colorspace
            } else {
                self.default_colorspace
            },
        );
        request.add(
            connector,
            self.max_bpc_property,
            if hdr {
                10.max(self.previous_max_bpc)
            } else {
                self.previous_max_bpc
            },
        );
    }
}

/// Exact CTA static metadata Type 1, ST 2084, BT.2020 / D65. Serialize
/// native-endian UAPI bytes with all unused fields and tail padding zero.
/// drm-sys exposes this ABI as a union, so do not read arbitrary struct
/// padding through a raw pointer when creating the property blob.
pub const HDR_METADATA_SIZE: usize = std::mem::size_of::<drm_ffi::hdr_output_metadata>();
const INFO: usize = std::mem::offset_of!(drm_ffi::hdr_output_metadata, __bindgen_anon_1);
const _: () = {
    assert!(HDR_METADATA_SIZE == 32);
    assert!(INFO == 4);
    assert!(std::mem::size_of::<drm_ffi::hdr_metadata_infoframe>() == 26);
    assert!(std::mem::offset_of!(drm_ffi::hdr_metadata_infoframe, display_primaries) == 2);
    assert!(std::mem::offset_of!(drm_ffi::hdr_metadata_infoframe, white_point) == 14);
    assert!(
        std::mem::offset_of!(
            drm_ffi::hdr_metadata_infoframe,
            max_display_mastering_luminance
        ) == 18
    );
};
pub fn make_hdr10_metadata(mastering_peak_nits: u16) -> [u8; HDR_METADATA_SIZE] {
    let mut result = [0; HDR_METADATA_SIZE];
    result[INFO] = 2; // ST 2084 (PQ)
    for (i, value) in [
        35400u16,
        14600,
        8500,
        39850,
        6550,
        2300,
        15635,
        16450,
        mastering_peak_nits,
    ]
    .into_iter()
    .enumerate()
    {
        let offset = INFO + 2 + i * 2;
        result[offset..offset + 2].copy_from_slice(&value.to_ne_bytes());
    }
    // No per-frame MaxCLL or MaxFALL measurements are available.
    result
}
