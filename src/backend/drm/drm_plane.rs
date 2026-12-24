// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/hardware_display_plane.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Plane capabilities and native enumeration from the original DRM backend.
use super::drm_properties::DrmPropertyMap;
use drm_ffi::{DRM_MODE_OBJECT_PLANE, mode};
use smithay::{backend::allocator::Modifier, reexports::drm::control::Device};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default)]
pub struct DrmPlane {
    pub id: u32,
    pub plane_type: u32,
    pub possible_crtcs: u32,
    pub properties: DrmPropertyMap,
    /// An empty list is the legacy implicit-modifier list.
    pub formats: BTreeMap<u32, Vec<u64>>,
}

impl DrmPlane {
    pub fn can_use_for_crtc(&self, index: i32) -> bool {
        (0..32).contains(&index) && self.possible_crtcs & (1 << index) != 0
    }
    pub fn supports_format(&self, format: u32, modifier: u64) -> bool {
        let Some(list) = self.formats.get(&format) else {
            return false;
        };
        let invalid = u64::from(Modifier::Invalid);
        let linear = u64::from(Modifier::Linear);
        if list.is_empty() {
            return modifier == invalid || modifier == linear;
        }
        // An implicit layout is left to the atomic test.
        modifier == invalid || list.contains(&modifier)
    }
    pub const REQUIRED_PROPERTIES: &'static [&'static str] = &[
        "type", "FB_ID", "CRTC_ID", "SRC_X", "SRC_Y", "SRC_W", "SRC_H", "CRTC_X", "CRTC_Y",
        "CRTC_W", "CRTC_H",
    ];
}

/// Merge the IN_FORMATS blob into the legacy raw FourCC list. Unlike
/// Smithay's typed FormatSet, this must retain unknown FourCC and the
/// distinction between explicit and legacy-only format entries. Use checked
/// native-endian decoding rather than casting unaligned kernel blob bytes.
pub fn read_plane_formats(legacy: &[u32], blob: Option<&[u8]>) -> BTreeMap<u32, Vec<u64>> {
    let mut result: BTreeMap<_, Vec<_>> = legacy.iter().map(|&code| (code, Vec::new())).collect();
    let Some(data) = blob else { return result };
    let u32_at = |offset: usize| {
        data.get(offset..offset.checked_add(4)?)
            .and_then(|b| b.try_into().ok())
            .map(u32::from_ne_bytes)
    };
    let u64_at = |offset: usize| {
        data.get(offset..offset.checked_add(8)?)
            .and_then(|b| b.try_into().ok())
            .map(u64::from_ne_bytes)
    };
    // UAPI drm_format_modifier_blob is six u32 fields.
    let Some((formats_count, formats_offset, modifiers_count, modifiers_offset)) = u32_at(8)
        .zip(u32_at(12))
        .zip(u32_at(16).zip(u32_at(20)))
        .map(|((fc, fo), (mc, mo))| (fc as usize, fo as usize, mc as usize, mo as usize))
    else {
        return result;
    };
    // UAPI drm_format_modifier is u64 formats, u32 offset, u32 padding, u64 modifier.
    let valid_span = |offset: usize, count: usize, stride: usize| {
        count
            .checked_mul(stride)
            .and_then(|len| offset.checked_add(len))
            .is_some_and(|end| end <= data.len())
    };
    if !valid_span(formats_offset, formats_count, 4)
        || !valid_span(modifiers_offset, modifiers_count, 24)
    {
        return result;
    }
    for m in 0..modifiers_count {
        let entry = modifiers_offset + m * 24;
        let mask = u64_at(entry).expect("validated span");
        let base = u32_at(entry + 8).expect("validated span") as usize;
        let modifier = u64_at(entry + 16).expect("validated span");
        for bit in 0..64 {
            if (mask & (1 << bit)) == 0 {
                continue;
            }
            let Some(index) = base.checked_add(bit).filter(|&index| index < formats_count) else {
                continue;
            };
            let code = u32_at(formats_offset + index * 4).expect("validated span");
            result.entry(code).or_default().push(modifier);
        }
    }
    result
}

/// Works directly with Smithay's DrmDeviceFd (which implements Device).
/// Keep the source's complete per-object property map and CRTC index mask;
/// drm-rs handles the plane enumeration and blob retrieval, drm-ffi the
/// raw plane details that the typed API hides.
pub fn enumerate_planes(device: &impl Device) -> Vec<DrmPlane> {
    let Ok(handles) = device.plane_handles() else {
        return Vec::new();
    };
    let mut planes = Vec::new();
    for handle in handles {
        let id = u32::from(handle);
        let mut legacy = Vec::new();
        let Ok(info) = mode::get_plane(device.as_fd(), id, Some(&mut legacy)) else {
            continue;
        };
        let properties = DrmPropertyMap::from_object(device.as_fd(), id, DRM_MODE_OBJECT_PLANE);
        if !properties.missing(DrmPlane::REQUIRED_PROPERTIES).is_empty() {
            continue;
        }
        let blob = properties.value("IN_FORMATS");
        let data = (blob != 0)
            .then(|| device.get_property_blob(blob).ok())
            .flatten();
        planes.push(DrmPlane {
            id,
            plane_type: properties.value("type") as u32,
            possible_crtcs: info.possible_crtcs,
            properties,
            formats: read_plane_formats(&legacy, data.as_deref()),
        });
    }
    planes.sort_by_key(|plane| plane.id);
    planes
}
