// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/
//               hardware_display_plane_manager.cc
//               (HardwareDisplayPlaneManager::IsCompatible / AssignOverlayPlanes)
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original ordered physical plane assignment, before driver atomic testing.
use super::drm_plane::DrmPlane;
use drm_ffi::{DRM_PLANE_TYPE_CURSOR, DRM_PLANE_TYPE_PRIMARY};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlaneRequest {
    pub format: u32,
    pub modifier: u64,
    pub is_primary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaneAssignment {
    pub request_index: usize,
    pub plane_id: u32,
}

impl PlaneRequest {
    pub(super) fn fits_plane(&self, plane: &DrmPlane, crtc: i32) -> bool {
        plane.plane_type != DRM_PLANE_TYPE_CURSOR
            && plane.can_use_for_crtc(crtc)
            && self.is_primary == (plane.plane_type == DRM_PLANE_TYPE_PRIMARY)
            && plane.supports_format(self.format, self.modifier)
    }
}

/// Planes must be supplied in ascending ID order (as enumerate_planes does).
/// A failed assignment is empty, including when only one request fails.
/// Do not swap out a lower overlay after a higher one is placed.
pub fn assign_planes(
    planes: &[DrmPlane],
    crtc: i32,
    requests: &[PlaneRequest],
) -> Vec<PlaneAssignment> {
    let mut assignments = Vec::with_capacity(requests.len());
    let mut used = Vec::new();
    for (i, request) in requests
        .iter()
        .enumerate()
        .filter(|(_, req)| req.is_primary)
    {
        let Some(plane) = planes
            .iter()
            .find(|plane| !used.contains(&plane.id) && request.fits_plane(plane, crtc))
        else {
            return Vec::new();
        };
        assignments.push(PlaneAssignment {
            request_index: i,
            plane_id: plane.id,
        });
        used.push(plane.id);
    }
    let mut planes = planes.iter();
    for (i, request) in requests
        .iter()
        .enumerate()
        .filter(|(_, req)| !req.is_primary)
    {
        let Some(plane) =
            planes.find(|plane| !used.contains(&plane.id) && request.fits_plane(plane, crtc))
        else {
            return Vec::new();
        };
        assignments.push(PlaneAssignment {
            request_index: i,
            plane_id: plane.id,
        });
        used.push(plane.id);
    }
    assignments.sort_by_key(|assignment| assignment.request_index);
    assignments
}
