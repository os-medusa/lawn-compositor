// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/
//               hardware_display_plane_manager_atomic.cc (Commit
//                   AddOutFencePtrProperties AddAllPendingCrtcProperties)
//               hardware_display_plane_manager.cc (UpdatePendingCrtcState)
//               hardware_display_plane_atomic.cc (AssignPlaneProps, SetPlaneProps)
//               drm_overlay_validator.cc (TestPageFlip)
//               drm_gpu_util.cc (CreateCTMBlob CreateLutBlob)
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original hardware plane validation, not a replacement compositor.
//! Real flip submission, color-pipeline state and active-plane retirement
//! follow separately; TEST_ONLY never changes the display.
use super::{
    drm_device_api::{AtomicRequest, AtomicTestRequest},
    drm_framebuffer::PrimeFramebufferImporter,
    drm_plane::DrmPlane,
    drm_properties::DrmPropertyMap,
    plane_assignment::{PlaneRequest, assign_planes},
};
use crate::{
    compositor::surface::SurfaceBuffer,
    render::{dmabuf_color_formats::is_unconverted_sdr_scanout_format, sync_fence::SyncFence},
    scene::{
        node::NodeRef,
        overlay_candidate::{OverlayCandidate, OverlayPlan},
    },
};
use drm_ffi::{DRM_MODE_ROTATE_0, DRM_PLANE_TYPE_OVERLAY, DRM_PLANE_TYPE_PRIMARY};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::rc::Rc;

#[derive(Clone, Default)]
pub struct PlaneContent {
    pub plane_id: u32,
    pub framebuffer_id: u32,
    pub format: u32,
    pub modifier: u64,
    pub display_rect: Rect,
    pub source_rect: Rect,
    /// Retained between commits; KMS duplicates the fd on each real commit.
    pub acquire_fence: Option<Rc<SyncFence>>,
    pub buffer: Option<Rc<dyn SurfaceBuffer>>,
    pub node: Option<NodeRef>,
}
impl PlaneContent {
    pub fn is_direct_scanout(&self) -> bool {
        self.buffer.is_some()
    }
    pub fn acquire_fence_fd(&self) -> i32 {
        self.acquire_fence.as_ref().map_or(-1, |f| f.get())
    }
}

#[derive(Default)]
pub struct ScanoutConfig {
    pub crtc_id: u32,
    pub crtc_index: i32,
    pub connector_id: u32,
    pub crtc_properties: DrmPropertyMap,
    pub connector_properties: DrmPropertyMap,
    /// Native enumerate_planes provides ascending plane IDs.
    pub planes: Vec<DrmPlane>,
    pub mode_size: Size,
}

pub struct ScanoutController {
    importer: PrimeFramebufferImporter,
    config: ScanoutConfig,
    primary_plane: Option<u32>,
    overlay_planes: Vec<u32>,
    test_failures: u64,
    import_failures: u64,
}
impl ScanoutController {
    pub fn new(importer: PrimeFramebufferImporter, config: ScanoutConfig) -> Self {
        let mut primary_plane = None;
        let mut overlay_planes = Vec::new();
        for plane in &config.planes {
            if !plane.can_use_for_crtc(config.crtc_index) {
                continue;
            }
            if plane.plane_type == DRM_PLANE_TYPE_PRIMARY && primary_plane.is_none() {
                primary_plane = Some(plane.id);
            } else if plane.plane_type == DRM_PLANE_TYPE_OVERLAY {
                overlay_planes.push(plane.id);
            }
        }
        Self {
            importer,
            config,
            primary_plane,
            overlay_planes,
            test_failures: 0,
            import_failures: 0,
        }
    }
    pub fn has_primary_plane(&self) -> bool {
        self.primary_plane.is_some()
    }
    pub fn max_overlays(&self) -> usize {
        self.overlay_planes.len()
    }
    pub fn test_failures(&self) -> u64 {
        self.test_failures
    }
    pub fn import_failures(&self) -> u64 {
        self.import_failures
    }
    fn plane_by_id(&self, id: u32) -> Option<&DrmPlane> {
        self.config.planes.iter().find(|plane| plane.id == id)
    }
    fn resolve(&mut self, candidate: &OverlayCandidate) -> Option<PlaneContent> {
        if !candidate.opaque {
            return None;
        }
        let buffer = candidate.buffer.scanout_buffer()?;
        if !is_unconverted_sdr_scanout_format(buffer.scanout_attributes().format()) {
            return None;
        }
        let previous = self.importer.import_failures();
        let imported = self.importer.framebuffer_for(buffer);
        // Keep original per-controller failure accounting while the cache
        // itself belongs to the common DRM-file importer.
        self.import_failures += self.importer.import_failures() - previous;
        let fb = imported?;
        let acquire_fence = if candidate.acquire_fence.is_valid() {
            let fence = candidate.acquire_fence.duplicate();
            if !fence.is_valid() {
                return None;
            }
            Some(Rc::new(fence))
        } else {
            None
        };
        Some(PlaneContent {
            plane_id: 0,
            framebuffer_id: fb.id,
            format: fb.format,
            modifier: fb.modifier,
            display_rect: candidate.display_rect,
            source_rect: candidate.source_rect,
            acquire_fence,
            buffer: Some(candidate.buffer.clone()),
            node: Some(candidate.node.clone()),
        })
    }
    /// Validate only; if no native assignment succeeds, return the exact
    /// supplied composited framebuffer (or empty if it was unavailable).
    pub fn validate(
        &mut self,
        plan: &OverlayPlan,
        composited: &PlaneContent,
        _mode_blob_id: u32,
    ) -> Vec<PlaneContent> {
        let fallback = if composited.framebuffer_id != 0 {
            vec![composited.clone()]
        } else {
            Vec::new()
        };
        if !self.has_primary_plane() || plan.is_empty() {
            return fallback;
        }
        let mut contents = Vec::new();
        if let Some(primary) = &plan.primary {
            let Some(content) = self.resolve(primary) else {
                return fallback;
            };
            contents.push(content);
        } else {
            if composited.framebuffer_id == 0 {
                return fallback;
            }
            contents.push(composited.clone());
        }
        contents.extend(plan.overlays.iter().filter_map(|c| self.resolve(c)));
        while contents.len() > 1 || (contents.len() == 1 && contents[0].is_direct_scanout()) {
            let requests = contents
                .iter()
                .enumerate()
                .map(|(i, c)| PlaneRequest {
                    format: c.format,
                    modifier: c.modifier,
                    is_primary: i == 0,
                })
                .collect::<Vec<_>>();
            let assignments = assign_planes(&self.config.planes, self.config.crtc_index, &requests);
            if !assignments.is_empty() {
                for a in assignments {
                    contents[a.request_index].plane_id = a.plane_id;
                }
                let mut compatible = true;
                let mut previous_z = 0;
                for (i, c) in contents.iter().enumerate() {
                    let Some(plane) = self.plane_by_id(c.plane_id) else {
                        compatible = false;
                        continue;
                    };
                    let props = &plane.properties;
                    if c.acquire_fence_fd() >= 0 && props.id("IN_FENCE_FD") == 0 {
                        compatible = false;
                    }
                    if props.value_or("rotation", u64::from(DRM_MODE_ROTATE_0))
                        != u64::from(DRM_MODE_ROTATE_0)
                        || props.value_or("alpha", 0xffff) != 0xffff
                    {
                        compatible = false;
                    }
                    if contents.len() > 1 {
                        let z = props.find("zpos");
                        if z.is_none_or(|z| i != 0 && z.value <= previous_z) {
                            compatible = false;
                        }
                        if let Some(z) = z {
                            previous_z = z.value;
                        }
                    }
                }
                let request = self.build_test_request(&contents);
                if compatible && self.importer.test_atomic(AtomicTestRequest::new(&request)) {
                    return contents;
                }
                self.test_failures += 1;
            }
            // Dropping a lower plane instead would put composited content
            // under a surviving overlay. Always remove the top first.
            contents.pop();
        }
        fallback
    }
    fn add_plane_properties(
        &self,
        request: &mut AtomicRequest,
        plane: &DrmPlane,
        content: &PlaneContent,
        off: bool,
    ) {
        let props = &plane.properties;
        let fixed16 = |v: i32| (v as u64) << 16;
        for (name, value) in [
            ("FB_ID", u64::from(content.framebuffer_id)),
            ("CRTC_ID", u64::from(self.config.crtc_id)),
            ("SRC_X", fixed16(content.source_rect.left())),
            ("SRC_Y", fixed16(content.source_rect.top())),
            ("SRC_W", fixed16(content.source_rect.width())),
            ("SRC_H", fixed16(content.source_rect.height())),
            ("CRTC_X", content.display_rect.left() as u64),
            ("CRTC_Y", content.display_rect.top() as u64),
            ("CRTC_W", content.display_rect.width() as u64),
            ("CRTC_H", content.display_rect.height() as u64),
        ] {
            request.add(plane.id, props.id(name), if off { 0 } else { value });
        }
        if !off {
            request.add(plane.id, props.id("rotation"), u64::from(DRM_MODE_ROTATE_0));
            if content.acquire_fence_fd() >= 0 {
                request.add(
                    plane.id,
                    props.id("IN_FENCE_FD"),
                    content.acquire_fence_fd() as u64,
                );
            }
        }
    }
    fn build_test_request(&self, contents: &[PlaneContent]) -> AtomicRequest {
        let mut request = AtomicRequest::default();
        for c in contents {
            if let Some(plane) = self.plane_by_id(c.plane_id) {
                self.add_plane_properties(&mut request, plane, c, false);
            }
        }
        request
    }
}
