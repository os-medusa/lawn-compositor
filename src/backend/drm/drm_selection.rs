// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original desktop connector, mode, CRTC and device order policy, using
//! the actual drm-rs native Mode and connector interface names.
use drm_ffi::{
    DRM_MODE_FLAG_DBLSCAN, DRM_MODE_FLAG_INTERLACE, DRM_MODE_TYPE_PREFERRED, drm_mode_modeinfo,
};
use smithay::reexports::drm::control::{
    Mode,
    connector::{Interface, State},
};

#[derive(Clone, Debug)]
pub struct ConnectorInfo {
    pub id: u32,
    pub interface: Interface,
    pub type_id: u32,
    pub connection: State,
    pub mode_count: usize,
    pub non_desktop: bool,
}
pub fn is_desktop_output(connector: &ConnectorInfo) -> bool {
    connector.connection == State::Connected && connector.mode_count > 0 && !connector.non_desktop
}
pub fn select_connector(connectors: &[ConnectorInfo]) -> Option<usize> {
    connectors.iter().position(is_desktop_output)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrmDeviceCandidate {
    pub path: String,
    pub driver: String,
    pub boot_vga: bool,
}
pub fn order_display_devices(candidates: &[DrmDeviceCandidate]) -> Vec<String> {
    let mut ordered = candidates.iter().collect::<Vec<_>>();
    let preferred = ["i915", "amdgpu", "virtio_gpu"];
    ordered.sort_by_key(|candidate| {
        (
            !candidate.boot_vga,
            preferred
                .iter()
                .position(|d| *d == candidate.driver)
                .unwrap_or(preferred.len()),
        )
    });
    ordered.into_iter().map(|d| d.path.clone()).collect()
}
pub fn refresh_rate(mode: Mode) -> f64 {
    let raw: drm_mode_modeinfo = mode.into();
    if raw.htotal == 0 || raw.vtotal == 0 {
        return 0.;
    }
    let mut total = f64::from(raw.htotal) * f64::from(raw.vtotal);
    if raw.flags & DRM_MODE_FLAG_INTERLACE != 0 {
        total /= 2.;
    }
    if raw.flags & DRM_MODE_FLAG_DBLSCAN != 0 {
        total *= 2.;
    }
    if raw.vscan > 1 {
        total *= f64::from(raw.vscan);
    }
    f64::from(raw.clock) * 1000. / total
}
pub fn select_mode(modes: &[Mode]) -> Option<Mode> {
    let mut best: Option<Mode> = None;
    for &mode in modes {
        let raw: drm_mode_modeinfo = mode.into();
        if raw.type_ & DRM_MODE_TYPE_PREFERRED != 0 {
            return Some(mode);
        }
        let Some(current) = best else {
            best = Some(mode);
            continue;
        };
        let other: drm_mode_modeinfo = current.into();
        let interlaced = raw.flags & DRM_MODE_FLAG_INTERLACE != 0;
        let old_interlaced = other.flags & DRM_MODE_FLAG_INTERLACE != 0;
        if interlaced != old_interlaced {
            if !interlaced {
                best = Some(mode);
            }
            continue;
        }
        let area = u64::from(raw.hdisplay) * u64::from(raw.vdisplay);
        let old_area = u64::from(other.hdisplay) * u64::from(other.vdisplay);
        if area > old_area || (area == old_area && refresh_rate(mode) > refresh_rate(current)) {
            best = Some(mode);
        }
    }
    best
}
pub fn distinct_modes(modes: &[Mode]) -> Vec<Mode> {
    let mut result: Vec<Mode> = Vec::new();
    for &mode in modes {
        let raw: drm_mode_modeinfo = mode.into();
        let key = |m: drm_mode_modeinfo| {
            (
                m.hdisplay, m.vdisplay, m.clock, m.htotal, m.vtotal, m.vscan, m.flags,
            )
        };
        if let Some(kept) = result.iter_mut().find(|m| key((**m).into()) == key(raw)) {
            let old: drm_mode_modeinfo = (*kept).into();
            if raw.type_ & DRM_MODE_TYPE_PREFERRED != 0 && old.type_ & DRM_MODE_TYPE_PREFERRED == 0
            {
                *kept = mode;
            }
        } else {
            result.push(mode);
        }
    }
    result
}
pub fn select_crtc(
    possible_crtcs: u32,
    crtc_ids: &[u32],
    used_mask: u32,
    current_crtc_id: u32,
) -> u32 {
    let mut first = 0;
    for (i, &id) in crtc_ids.iter().take(32).enumerate() {
        let bit = 1u32 << i;
        if possible_crtcs & bit == 0 || used_mask & bit != 0 {
            continue;
        }
        if id == current_crtc_id && current_crtc_id != 0 {
            return id;
        }
        if first == 0 {
            first = id;
        }
    }
    first
}
pub fn connector_name(interface: Interface, type_id: u32) -> String {
    format!("{}-{type_id}", interface.as_str())
}
