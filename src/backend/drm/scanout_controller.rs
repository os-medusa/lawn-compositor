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
//! Native commit and active-plane state; TEST_ONLY never changes the display.
//! Native CRTC color transform and driver rejection fallback.
#[cfg(feature = "vulkan")]
use super::drm_framebuffer::{FramebufferInfo, NativeGemAlias};
use super::{
    drm_device_api::{AtomicCommitRequest, AtomicRequest, AtomicTestRequest},
    drm_framebuffer::{DrmFramebufferImporter, PropertyBlob},
    drm_plane::DrmPlane,
    drm_properties::{DrmHdrProperties, DrmPropertyMap, DrmVrrProperties},
    plane_assignment::{PlaneRequest, assign_planes},
    primary_damage::{PrimaryDamage, QualifiedPrimaryDamage},
};
#[cfg(feature = "vulkan")]
use crate::render::{
    dmabuf::DmaBufAttributes,
    foreign_storage::{
        ForeignPlaneClaim, ForeignPlaneRoute, ForeignStorageClaims, ForeignStorageKey,
    },
    vulkan_sync_fd::{ReservationAccess, reservation_dependencies},
};
use crate::{
    compositor::surface::SurfaceBuffer,
    render::{
        color_transform::ColorTransform,
        dmabuf_color_formats::is_unconverted_sdr_scanout_format,
        output_scheduler::{Time, monotonic_now},
        presentation::PresentationContent,
        refresh_mode::RefreshMode,
        sync_fence::{FenceStatus, SyncFence},
    },
    scene::{
        node::NodeRef,
        overlay_candidate::{OverlayCandidate, OverlayPlan},
        surface_node::SurfaceNode,
    },
};
use drm_ffi::{
    DRM_MODE_ATOMIC_ALLOW_MODESET, DRM_MODE_ATOMIC_NONBLOCK, DRM_MODE_PAGE_FLIP_EVENT,
    DRM_MODE_ROTATE_0, DRM_PLANE_TYPE_CURSOR, DRM_PLANE_TYPE_OVERLAY, DRM_PLANE_TYPE_PRIMARY,
};
use lawn_toolkit::base::geometry::{Rect, Size};
#[cfg(feature = "vulkan")]
use std::rc::Weak;
use std::{cell::Cell, rc::Rc};

/// A validated candidate can survive compositor callbacks before submission.
/// Retain the client's storage, not just its Rust object/fds; snapshot feedback
/// while this exact scene generation is still applied. This is a reservation,
/// not proof of a real KMS commit or presentation.
pub struct PlaneReservation {
    // Present only during validation. The accepted frame carries a separate
    // client scanout count, as before, and an independent storage receipt.
    buffer: Option<Rc<dyn SurfaceBuffer>>,
    presentation: Option<Rc<PresentationContent>>,
    #[cfg(feature = "vulkan")]
    foreign_storage: Option<Rc<ForeignPlaneClaim>>,
    #[cfg(feature = "vulkan")]
    foreign_source: Option<Weak<dyn SurfaceBuffer>>,
    #[cfg(feature = "vulkan")]
    foreign_gem: Option<NativeGemAlias>,
}
impl PlaneReservation {
    fn reserve(candidate: &OverlayCandidate) -> Self {
        let buffer = candidate.buffer.clone();
        buffer.buffer().on_scanout_acquired();
        let presentation = candidate
            .node
            .with(|n| {
                n.behavior::<SurfaceNode>()
                    .and_then(|surface| surface.presentation_content())
            })
            .flatten();
        Self {
            buffer: Some(buffer),
            presentation,
            #[cfg(feature = "vulkan")]
            foreign_storage: None,
            #[cfg(feature = "vulkan")]
            foreign_source: None,
            #[cfg(feature = "vulkan")]
            foreign_gem: None,
        }
    }
    #[cfg(feature = "vulkan")]
    fn with_foreign_storage(mut self, claim: ForeignPlaneClaim, gem: NativeGemAlias) -> Self {
        // Inode identity excludes exact-object concurrent GPU access, but
        // cannot authenticate a substitute wl_buffer/acquire descriptor.
        // Retain the exact source identity without a second scanout count.
        self.foreign_source = self.buffer.as_ref().map(Rc::downgrade);
        self.foreign_storage = Some(Rc::new(claim));
        self.foreign_gem = Some(gem);
        self
    }
    /// Accepted native planes retain only their exact existing arbiter
    /// receipt. Keep no extra provisional buffer count or presentation
    /// snapshot; the current SubmittedFrame owns these independently.
    pub(super) fn accepted_receipt(&self) -> Option<Rc<Self>> {
        #[cfg(feature = "vulkan")]
        if let Some(claim) = &self.foreign_storage {
            return Some(Rc::new(Self {
                buffer: None,
                presentation: None,
                foreign_storage: Some(claim.clone()),
                foreign_source: self.foreign_source.clone(),
                foreign_gem: self.foreign_gem.clone(),
            }));
        }
        None
    }
    #[cfg(all(test, feature = "vulkan"))]
    pub(super) fn test_foreign_receipt(claim: ForeignPlaneClaim) -> Rc<Self> {
        // Controlled lifetime fixture, no DMA-BUF import or native KMS proof.
        Rc::new(Self {
            buffer: None,
            presentation: None,
            foreign_storage: Some(Rc::new(claim)),
            // This fixture owns a kernel identity only, never actual native
            // source admission. It cannot satisfy foreign_plane_ready.
            foreign_source: None,
            foreign_gem: None,
        })
    }
    #[cfg(all(test, feature = "vulkan"))]
    pub(super) fn test_foreign_gem_receipt(
        claim: ForeignPlaneClaim,
        gem: NativeGemAlias,
    ) -> Rc<Self> {
        // Controlled resolved importer/ledger fixture, not real DMA-BUF
        // admission. No native source so it still cannot commit a plane.
        Rc::new(Self {
            buffer: None,
            presentation: None,
            foreign_storage: Some(Rc::new(claim)),
            foreign_source: None,
            foreign_gem: Some(gem),
        })
    }
}
impl Drop for PlaneReservation {
    fn drop(&mut self) {
        // TEST_ONLY/rejected planes never submitted a read. If handed off,
        // the accepted frame already owns a separate KMS buffer count and
        // holds the very same foreign-storage lifetime until retirement.
        if let Some(buffer) = &self.buffer {
            buffer.buffer().on_scanout_released(SyncFence::default());
        }
    }
}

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
    /// Opaque owner, shared by copies of this validated plan.
    pub reservation: Option<Rc<PlaneReservation>>,
    pub primary_damage: Option<PrimaryDamage>,
}
impl PlaneContent {
    pub fn prepared_presentation(&self) -> Option<Rc<PresentationContent>> {
        self.reservation.as_ref()?.presentation.clone()
    }
    pub fn is_direct_scanout(&self) -> bool {
        self.buffer.is_some()
    }
    pub fn acquire_fence_fd(&self) -> i32 {
        self.acquire_fence.as_ref().map_or(-1, |f| f.get())
    }
}

#[derive(Clone, Default)]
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

// The UAPI CTM entries use S31.32 sign magnitude. Original gains are
// nonnegative and applied to encoded values.
const _: () = assert!(std::mem::size_of::<drm_ffi::drm_color_ctm>() == 72);
const _: () = assert!(std::mem::size_of::<drm_ffi::drm_color_lut>() == 8);
fn ctm_blob(transform: ColorTransform) -> [u8; 72] {
    let mut blob = [0; 72];
    for (i, gain) in [transform.red, transform.green, transform.blue]
        .into_iter()
        .enumerate()
    {
        let fixed = ((gain.max(0.) * ((1u64 << 32) as f32)) as u64) & !(1u64 << 63);
        let offset = i * 4 * 8;
        blob[offset..offset + 8].copy_from_slice(&fixed.to_ne_bytes());
    }
    blob
}
fn gamma_blob(transform: ColorTransform, size: usize) -> Option<Vec<u8>> {
    if size <= 1 {
        return None;
    }
    let mut data = Vec::new();
    data.try_reserve_exact(size.checked_mul(8)?).ok()?;
    let lut_value = |x: f64| (x.clamp(0., 1.) * 65535.).round() as u16;
    for i in 0..size {
        let x = i as f64 / (size - 1) as f64;
        for gain in [transform.red, transform.green, transform.blue] {
            data.extend(lut_value(x * f64::from(gain)).to_ne_bytes());
        }
        data.extend(0u16.to_ne_bytes()); // reserved
    }
    Some(data)
}
struct ColorBlobUnavailable;

#[derive(Default)]
struct ColorPipeline {
    transform: ColorTransform,
    ctm: Option<PropertyBlob>,
    gamma: Option<PropertyBlob>,
}

pub struct ScanoutController {
    importer: DrmFramebufferImporter,
    config: ScanoutConfig,
    #[cfg(feature = "vulkan")]
    foreign_storage: Option<Rc<ForeignStorageClaims>>,
    primary_plane: Option<u32>,
    overlay_planes: Vec<u32>,
    cursor_planes: Vec<u32>,
    hardware_cursor: bool,
    active_planes: Vec<u32>,
    color: ColorPipeline,
    color_pending: bool,
    color_rejected: bool,
    damage_clips_rejected: bool,
    damage_clips_accepted: u64,
    test_failures: u64,
    import_failures: u64,
}
impl ScanoutController {
    pub fn new(importer: DrmFramebufferImporter, config: ScanoutConfig) -> Self {
        let mut primary_plane = None;
        let mut overlay_planes = Vec::new();
        let mut cursor_planes = Vec::new();
        for plane in &config.planes {
            if !plane.can_use_for_crtc(config.crtc_index) {
                continue;
            }
            if plane.plane_type == DRM_PLANE_TYPE_PRIMARY && primary_plane.is_none() {
                primary_plane = Some(plane.id);
            } else if plane.plane_type == DRM_PLANE_TYPE_OVERLAY {
                overlay_planes.push(plane.id);
            } else if plane.plane_type == DRM_PLANE_TYPE_CURSOR {
                cursor_planes.push(plane.id);
            }
        }
        Self {
            importer,
            config,
            #[cfg(feature = "vulkan")]
            foreign_storage: None,
            primary_plane,
            overlay_planes,
            cursor_planes,
            hardware_cursor: false,
            active_planes: Vec::new(),
            color: ColorPipeline::default(),
            color_pending: false,
            color_rejected: false,
            damage_clips_rejected: false,
            damage_clips_accepted: 0,
            test_failures: 0,
            import_failures: 0,
        }
    }
    /// Exact shared Vulkan owner across every native controller on this
    /// DRM device. This only adds a safety prerequisite; the backend still
    /// disables client planes until alias coverage and demotion qualify.
    #[cfg(feature = "vulkan")]
    pub(crate) fn with_foreign_storage_claims(mut self, claims: Rc<ForeignStorageClaims>) -> Self {
        self.foreign_storage = Some(claims);
        self
    }
    #[cfg(feature = "vulkan")]
    fn foreign_plane_route(&self) -> ForeignPlaneRoute {
        ForeignPlaneRoute::new(self.importer.device_id(), self.config.crtc_id)
    }
    /// Initially accept only validated packed explicit, one-memory-plane
    /// DMA-BUF identity; this is not a universal physical alias proof.
    #[cfg(feature = "vulkan")]
    fn foreign_plane_key(attrs: &DmaBufAttributes) -> Option<ForeignStorageKey> {
        use smithay::backend::allocator::Modifier;
        if attrs.plane_count() != 1
            || attrs.modifier() == u64::from(Modifier::Invalid)
            || attrs.y_inverted()
            || !is_unconverted_sdr_scanout_format(attrs.format())
        {
            return None;
        }
        ForeignStorageKey::validated_dma_buf(attrs.planes().next()?.fd).ok()
    }
    #[cfg(feature = "vulkan")]
    fn foreign_plane_ready(&self, plane: &PlaneContent, claims: &Rc<ForeignStorageClaims>) -> bool {
        let Some(source) = plane.buffer.as_ref() else {
            return false;
        };
        let Some(scanout) = source.scanout_buffer() else {
            return false;
        };
        let attrs = scanout.scanout_attributes();
        let Some(key) = Self::foreign_plane_key(attrs) else {
            return false;
        };
        let Some(reservation) = plane.reservation.as_ref() else {
            return false;
        };
        // The exact resolved buffer, not another wrapper around the same
        // kernel object, owns the validated acquire and native import.
        if !reservation
            .foreign_source
            .as_ref()
            .and_then(Weak::upgrade)
            .is_some_and(|original| Rc::ptr_eq(&original, source))
        {
            return false;
        }
        // Revalidate both the exact cached framebuffer and the still-pinned
        // per-file GEM receipt. A raw handle number or alternate import
        // cannot supply permission by itself. Never PRIME-import here.
        let Some(gem) = reservation.foreign_gem.as_ref() else {
            return false;
        };
        let Some(cached) = self.importer.cached_native_gem_alias(
            scanout,
            FramebufferInfo {
                id: plane.framebuffer_id,
                size: attrs.size(),
                format: plane.format,
                modifier: plane.modifier,
            },
        ) else {
            return false;
        };
        gem.same_receipt(&cached)
            && reservation.foreign_storage.as_ref().is_some_and(|claim| {
                claim.matches(claims, key, self.foreign_plane_route(), Some(cached.key()))
            })
            && attrs.format() == plane.format
            && attrs.modifier() == plane.modifier
            && self
                .plane_by_id(plane.plane_id)
                .and_then(|native| native.formats.get(&plane.format))
                .is_some_and(|modifiers| modifiers.contains(&plane.modifier))
            && plane
                .acquire_fence
                .as_ref()
                .is_none_or(|fence| fence.is_signaled())
            && reservation_dependencies(attrs, ReservationAccess::Read)
                .is_ok_and(|fence| fence.is_signaled())
    }
    /// Source mode blob uses the native drmModeModeInfo ABI. Serialize the
    /// typed drm-rs mode with all raw flags and name bytes, without an unsafe
    /// struct-to-byte cast or loss of unknown bits.
    pub(super) fn create_mode_blob(
        &self,
        mode: smithay::reexports::drm::control::Mode,
    ) -> Option<super::drm_framebuffer::PropertyBlob> {
        let raw: drm_ffi::drm_mode_modeinfo = mode.into();
        let mut bytes = Vec::with_capacity(std::mem::size_of_val(&raw));
        bytes.extend(raw.clock.to_ne_bytes());
        for field in [
            raw.hdisplay,
            raw.hsync_start,
            raw.hsync_end,
            raw.htotal,
            raw.hskew,
            raw.vdisplay,
            raw.vsync_start,
            raw.vsync_end,
            raw.vtotal,
            raw.vscan,
        ] {
            bytes.extend(field.to_ne_bytes());
        }
        for field in [raw.vrefresh, raw.flags, raw.type_] {
            bytes.extend(field.to_ne_bytes());
        }
        bytes.extend(raw.name.map(|c| c as u8));
        debug_assert_eq!(bytes.len(), std::mem::size_of_val(&raw));
        self.importer.create_property_blob(&mut bytes)
    }
    pub(crate) fn configuration_identity(&self) -> (DrmFramebufferImporter, u32, u32, u32) {
        (
            self.importer.clone(),
            self.config.connector_id,
            self.config.crtc_id,
            self.primary_plane.unwrap_or(0),
        )
    }
    pub(super) fn crtc_id(&self) -> u32 {
        self.config.crtc_id
    }
    pub(super) fn mode_size(&self) -> Size {
        self.config.mode_size
    }
    pub(super) fn damage_clips_accepted(&self) -> u64 {
        self.damage_clips_accepted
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
    fn resolve_primary(&mut self, candidate: &OverlayCandidate) -> Option<PlaneContent> {
        // Unlike native BOs, imported client framebuffers keep their declared
        // layout. Rule out impossible assignments before touching client storage.
        let attrs = candidate.buffer.scanout_attributes()?;
        let request = PlaneRequest {
            format: attrs.format(),
            modifier: attrs.modifier(),
            is_primary: true,
        };
        self.config
            .planes
            .iter()
            .any(|plane| request.fits_plane(plane, self.config.crtc_index))
            .then_some(())?;
        self.resolve(candidate)
    }
    fn resolve(&mut self, candidate: &OverlayCandidate) -> Option<PlaneContent> {
        if !candidate.opaque {
            return None;
        }
        let buffer = candidate.buffer.scanout_buffer()?;
        if !is_unconverted_sdr_scanout_format(buffer.scanout_attributes().format()) {
            return None;
        }
        let acquire_fence = match candidate.acquire_fence.status() {
            FenceStatus::Signaled => None,
            FenceStatus::Pending if candidate.acquire_fence.fd().is_some() => {
                let fence = candidate.acquire_fence.duplicate();
                fence.fd()?;
                Some(Rc::new(fence))
            }
            // A failed fence (even one with an fd), or a pending group that
            // cannot fit the single IN_FENCE_FD property, cannot be promoted.
            _ => return None,
        };
        let reservation = PlaneReservation::reserve(candidate);
        #[cfg(feature = "vulkan")]
        let foreign_claim = if let Some(claims) = &self.foreign_storage {
            let attrs = buffer.scanout_attributes();
            let key = Self::foreign_plane_key(attrs)?;
            // Pin the shared storage before PRIME/TEST_ONLY and before any
            // deferred callback. Deny rather than wait while KMS owns the
            // same key. Promotion itself remains disabled by the backend.
            let claim = claims.acquire_plane(key, self.foreign_plane_route()).ok()?;
            if !candidate.acquire_fence.is_signaled()
                || !reservation_dependencies(attrs, ReservationAccess::Read)
                    .is_ok_and(|fence| fence.is_signaled())
            {
                return None;
            }
            Some(claim)
        } else {
            None
        };
        let previous = self.importer.import_failures();
        let imported = self.importer.framebuffer_for(buffer);
        self.import_failures += self.importer.import_failures() - previous;
        let fb = imported?;
        #[cfg(feature = "vulkan")]
        let reservation = if let Some(mut claim) = foreign_claim {
            // The inode claim was held during import. Before test/actual
            // KMS admission, bind the same arbiter lease to the existing
            // cached GEM guard as one atomic alias extension. No second
            // PRIME call or separate storage ledger; conflict falls back.
            let gem = self.importer.cached_native_gem_alias(buffer, fb)?;
            claim.bind_gem(gem.key()).ok()?;
            reservation.with_foreign_storage(claim, gem)
        } else {
            reservation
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
            reservation: Some(Rc::new(reservation)),
            primary_damage: None,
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
            let Some(content) = self.resolve_primary(primary) else {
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
        self.validate_resolved(contents, fallback)
    }
    fn validate_resolved(
        &mut self,
        mut contents: Vec<PlaneContent>,
        fallback: Vec<PlaneContent>,
    ) -> Vec<PlaneContent> {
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
                    #[cfg(feature = "vulkan")]
                    if self.foreign_storage.is_some()
                        && c.is_direct_scanout()
                        && !plane
                            .formats
                            .get(&c.format)
                            .is_some_and(|modifiers| modifiers.contains(&c.modifier))
                    {
                        compatible = false;
                    }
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
                let request = self.build_request(&contents, false, 0, false, false, None);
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
        damage_blob: u32,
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
        // Damage is relative to the preceding plane update, not sticky
        // framebuffer state. Every alternate/modeset/disable path clears it.
        request.add(
            plane.id,
            props.id("FB_DAMAGE_CLIPS"),
            u64::from(if off { 0 } else { damage_blob }),
        );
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
    pub fn needs_sdr_reset(&self) -> bool {
        DrmHdrProperties::needs_sdr_reset(&self.config.connector_properties)
    }
    /// Capability of this exact assigned native connector/CRTC, not proof
    /// of current hardware mode or permission to activate VRR.
    pub fn supports_vrr_route(&self) -> bool {
        self.config.crtc_id != 0
            && self.config.connector_id != 0
            && self.has_primary_plane()
            && DrmVrrProperties::from_crtc(&self.config.crtc_properties).is_some()
            && DrmVrrProperties::connector_capable(&self.config.connector_properties)
    }
    /// A successful fixed modeset either acknowledged an explicit zero or
    /// is on a legacy CRTC without that property. A malformed advertised
    /// control is not proof of its actual value.
    pub(crate) fn has_vrr_control(&self) -> bool {
        DrmVrrProperties::from_crtc(&self.config.crtc_properties).is_some()
    }
    pub(crate) fn fixed_refresh_after_modeset(&self) -> Option<RefreshMode> {
        (!self.config.crtc_properties.contains("VRR_ENABLED")
            || DrmVrrProperties::from_crtc(&self.config.crtc_properties).is_some())
        .then_some(RefreshMode::Fixed)
    }
    pub fn supports_color_transform(&self) -> bool {
        let props = &self.config.crtc_properties;
        !self.color_rejected
            && (props.id("CTM") != 0
                || (props.id("GAMMA_LUT") != 0 && props.value("GAMMA_LUT_SIZE") > 1))
    }
    /// KMS-only users have no shader replacement. Keep their previous
    /// staged transform if the replacement blob cannot be prepared.
    pub fn set_color_transform(&mut self, transform: ColorTransform) -> bool {
        self.stage_color_transform(transform).unwrap_or(false)
    }
    /// The compositor can paint the desired gains itself. Downgrade this
    /// controller on an actual preparation failure, not merely an unchanged
    /// setting. The previously *installed* blob remains kernel-owned until
    /// the same real commit which scans out the replacement clears the KMS
    /// color properties. A refused clear stays pending; never double-tint.
    pub(super) fn stage_composited_output_color(&mut self, transform: ColorTransform) -> bool {
        self.stage_color_transform(transform)
            .unwrap_or_else(|ColorBlobUnavailable| {
                self.color = ColorPipeline::default();
                self.color_pending = true;
                self.color_rejected = true;
                true
            })
    }
    fn stage_color_transform(
        &mut self,
        transform: ColorTransform,
    ) -> Result<bool, ColorBlobUnavailable> {
        if transform == self.color.transform || !self.supports_color_transform() {
            return Ok(false);
        }
        let mut color = ColorPipeline {
            transform,
            ..Default::default()
        };
        if !transform.is_identity() {
            let props = &self.config.crtc_properties;
            if props.id("CTM") != 0 {
                color.ctm = Some(
                    self.importer
                        .create_property_blob(&mut ctm_blob(transform))
                        .ok_or(ColorBlobUnavailable)?,
                );
            } else {
                let mut bytes = usize::try_from(props.value("GAMMA_LUT_SIZE"))
                    .ok()
                    .and_then(|size| gamma_blob(transform, size))
                    .ok_or(ColorBlobUnavailable)?;
                color.gamma = Some(
                    self.importer
                        .create_property_blob(&mut bytes)
                        .ok_or(ColorBlobUnavailable)?,
                );
            }
        }
        // PropertyBlob drops the previous controller reference; the kernel
        // keeps the currently installed blob alive until the next commit.
        self.color = color;
        self.color_pending = true;
        Ok(true)
    }
    pub fn set_hardware_cursor(&mut self, owned: bool) {
        self.hardware_cursor = owned;
    }
    pub(crate) fn configuration_applied(&mut self, size: Option<Size>) {
        self.active_planes.clear();
        if let Some(size) = size {
            self.config.mode_size = size;
            self.active_planes.extend(self.primary_plane);
            self.color_pending = false;
        }
    }
    pub fn active_planes(&self) -> &[u32] {
        &self.active_planes
    }

    pub(crate) fn build_request(
        &self,
        contents: &[PlaneContent],
        modeset: bool,
        mode_blob_id: u32,
        off: bool,
        secure: bool,
        hdr_metadata: Option<u32>,
    ) -> AtomicRequest {
        self.build_request_for_refresh(
            contents,
            modeset,
            mode_blob_id,
            off,
            secure,
            hdr_metadata,
            None,
            None,
        )
        .expect("fixed mode request needs no optional VRR capability")
    }

    /// Build the optional property in the existing atomic request, never a
    /// separate ioctl or a second DrmSurface. The default modeset path
    /// explicitly clears known writable VRR_ENABLED, including inherited
    /// enablement. Normal fixed flips need no repeated property write.
    /// Variable is admitted only on a tested, independent native modeset
    /// with an authoritative per-output request owner.
    pub(crate) fn build_request_for_refresh(
        &self,
        contents: &[PlaneContent],
        modeset: bool,
        mode_blob_id: u32,
        off: bool,
        secure: bool,
        hdr_metadata: Option<u32>,
        refresh: Option<RefreshMode>,
        damage_blob: Option<(u32, u32)>,
    ) -> Option<AtomicRequest> {
        let refresh = refresh.or(modeset.then_some(RefreshMode::Fixed));
        if refresh == Some(RefreshMode::Variable)
            && (!modeset
                || off
                || secure
                || hdr_metadata.unwrap_or(0) != 0
                || !self.supports_vrr_route())
        {
            return None;
        }
        let mut request = AtomicRequest::default();
        let crtc = &self.config.crtc_properties;
        let connector = &self.config.connector_properties;
        let crtc_id = self.config.crtc_id;
        let connector_id = self.config.connector_id;
        if modeset {
            request.add(
                connector_id,
                connector.id("CRTC_ID"),
                if off { 0 } else { u64::from(crtc_id) },
            );
            request.add(
                crtc_id,
                crtc.id("MODE_ID"),
                if off { 0 } else { u64::from(mode_blob_id) },
            );
            request.add(crtc_id, crtc.id("ACTIVE"), if off { 0 } else { 1 });
            if let Some(metadata) = hdr_metadata {
                if let Some(props) = DrmHdrProperties::from_connector(connector) {
                    props.add_to(&mut request, connector_id, if off { 0 } else { metadata });
                } else if off || metadata == 0 {
                    DrmHdrProperties::clear_for_sdr(&mut request, connector_id, connector);
                }
            }
        }
        if let Some(mode) = refresh
            && let Some(properties) = DrmVrrProperties::from_crtc(crtc)
        {
            properties.add_to(
                &mut request,
                crtc_id,
                if off { RefreshMode::Fixed } else { mode },
            );
        }
        let hdr = hdr_metadata.unwrap_or(0) != 0;
        if !off && (modeset || self.color_pending) {
            request.add(
                crtc_id,
                crtc.id("CTM"),
                if hdr {
                    0
                } else {
                    self.color.ctm.as_ref().map_or(0, |b| u64::from(b.id()))
                },
            );
            request.add(
                crtc_id,
                crtc.id("GAMMA_LUT"),
                if hdr {
                    0
                } else {
                    self.color.gamma.as_ref().map_or(0, |b| u64::from(b.id()))
                },
            );
        }
        if modeset && !off {
            request.add(crtc_id, crtc.id("DEGAMMA_LUT"), 0);
        }
        let mut used = Vec::new();
        for c in contents {
            if let Some(plane) = self.plane_by_id(c.plane_id) {
                let clip = damage_blob
                    .filter(|(id, _)| *id == c.plane_id)
                    .map_or(0, |(_, blob)| blob);
                self.add_plane_properties(&mut request, plane, c, off, clip);
                used.push(plane.id);
            }
        }
        let clear: Vec<u32> = if secure || (modeset && !off) {
            let mut all = self
                .primary_plane
                .into_iter()
                .chain(self.overlay_planes.iter().copied())
                .collect::<Vec<_>>();
            if !self.hardware_cursor || hdr {
                all.extend_from_slice(&self.cursor_planes);
            }
            all
        } else {
            self.active_planes.clone()
        };
        for id in clear {
            if used.contains(&id) {
                continue;
            }
            if let Some(plane) = self.plane_by_id(id) {
                self.add_plane_properties(&mut request, plane, &PlaneContent::default(), true, 0);
            }
        }
        Some(request)
    }

    /// Source modesets block; a nonzero completion token requests an
    /// event even on the initial blocking modeset. Ordinary flips are nonblocking.
    pub fn commit(
        &mut self,
        planes: &[PlaneContent],
        modeset: bool,
        event_token: Option<u64>,
        mode_blob_id: u32,
        release_fence: Option<&mut SyncFence>,
        secure: bool,
        hdr_metadata: Option<u32>,
    ) -> bool {
        self.commit_for_refresh(
            planes,
            modeset,
            event_token,
            mode_blob_id,
            release_fence,
            secure,
            hdr_metadata,
            None,
            None,
            &monotonic_now,
            || true,
        )
        .is_some()
    }

    /// One atomic request and its exact event cookie. An explicit refresh
    /// transition is tested with the very same plane/mode request; validate
    /// the shared policy again after TEST_ONLY and before the real ioctl.
    pub(super) fn commit_for_refresh(
        &mut self,
        planes: &[PlaneContent],
        modeset: bool,
        event_token: Option<u64>,
        mode_blob_id: u32,
        release_fence: Option<&mut SyncFence>,
        secure: bool,
        hdr_metadata: Option<u32>,
        refresh: Option<RefreshMode>,
        damage: Option<&QualifiedPrimaryDamage>,
        clock: &dyn Fn() -> Time,
        valid: impl Fn() -> bool,
    ) -> Option<Time> {
        #[cfg(feature = "vulkan")]
        if let Some(claims) = &self.foreign_storage
            && planes.iter().any(|plane| {
                plane.is_direct_scanout()
                    && (secure
                        || hdr_metadata.unwrap_or(0) != 0
                        || !self.foreign_plane_ready(plane, claims))
            })
        {
            return None;
        }
        if planes.iter().any(|plane| {
            plane
                .acquire_fence
                .as_ref()
                .is_some_and(|fence| match fence.status() {
                    FenceStatus::Failed => true,
                    FenceStatus::Pending => {
                        fence.fd().is_none()
                            || self
                                .plane_by_id(plane.plane_id)
                                .is_none_or(|p| p.properties.id("IN_FENCE_FD") == 0)
                    }
                    FenceStatus::Signaled => false,
                })
        }) {
            return None;
        }
        let token = event_token.unwrap_or(0);
        let flags = if modeset {
            DRM_MODE_ATOMIC_ALLOW_MODESET
                | if token != 0 {
                    DRM_MODE_PAGE_FLIP_EVENT
                } else {
                    0
                }
        } else {
            DRM_MODE_PAGE_FLIP_EVENT | DRM_MODE_ATOMIC_NONBLOCK
        };
        let fence_property = self.config.crtc_properties.id("OUT_FENCE_PTR");
        let out_fence = (release_fence.is_some() && fence_property != 0)
            .then_some((self.config.crtc_id, fence_property));
        let damage_blob = damage
            .filter(|hint| {
                !modeset
                    && !secure
                    && hdr_metadata.is_none()
                    && refresh.is_none()
                    && !self.color_pending
                    && self.color.transform.is_identity()
                    && !self.damage_clips_rejected
                    && self.primary_plane == Some(hint.plane)
                    && self.active_planes == [hint.plane]
                    && planes.len() == 1
                    && planes[0].plane_id == hint.plane
                    && !planes[0].is_direct_scanout()
                    && self
                        .plane_by_id(hint.plane)
                        .is_some_and(|plane| plane.properties.id("FB_DAMAGE_CLIPS") != 0)
                    && valid()
            })
            .and_then(|hint| {
                self.importer
                    .create_property_blob(&mut hint.bytes.clone())
                    .map(|blob| (hint.plane, blob))
            });
        let clip = damage_blob
            .as_ref()
            .map(|(plane, blob)| (*plane, blob.id()));
        let hinted_issue = Cell::new(false);
        let attempt = |controller: &Self, clip: Option<(u32, u32)>| {
            if !valid() {
                return None;
            }
            let request = controller.build_request_for_refresh(
                planes,
                modeset,
                mode_blob_id,
                false,
                secure,
                hdr_metadata,
                refresh,
                clip,
            )?;
            if modeset
                && (hdr_metadata.is_some() || refresh.is_some())
                && !controller
                    .importer
                    .test_atomic(AtomicTestRequest::with_modeset(&request))
            {
                return None;
            }
            if !valid() {
                return None;
            }
            if clip.is_some() {
                hinted_issue.set(true);
            }
            controller.importer.commit_atomic(
                AtomicCommitRequest::new(&request, flags, token, out_fence).with_clock(clock),
            )
        };
        let accepted = if let Some(receipt) = attempt(self, clip) {
            if clip.is_some() {
                self.damage_clips_accepted = self.damage_clips_accepted.saturating_add(1);
            }
            receipt
        } else if clip.is_some() && hinted_issue.get() {
            // A hint is optional. Retry the *same prepared planes, existing
            // acquire fences and event cookie* once with a full update. Only
            // an accepted full retry disables hints on this controller.
            let receipt = attempt(self, None)?;
            self.damage_clips_rejected = true;
            receipt
        } else {
            if refresh == Some(RefreshMode::Variable)
                || hdr_metadata.unwrap_or(0) != 0
                || !(modeset || self.color_pending)
                || self.color.transform.is_identity()
            {
                return None;
            }
            // The driver can reject an advertised CTM/LUT; preserve a frame
            // by trying identity, and disable future hardware tint only when
            // that retry succeeds. A failed retry retains the current tint.
            let color = std::mem::take(&mut self.color);
            let pending = std::mem::replace(&mut self.color_pending, true);
            let Some(receipt) = attempt(self, None) else {
                self.color = color;
                self.color_pending = pending;
                return None;
            };
            drop(color);
            self.color_rejected = true;
            receipt
        };
        drop(damage_blob);
        self.color_pending = false;
        if let Some(target) = release_fence {
            if accepted.fence.is_valid() {
                *target = accepted.fence;
            }
        }
        self.active_planes = planes
            .iter()
            .filter_map(|c| (c.plane_id != 0).then_some(c.plane_id))
            .collect();
        Some(accepted.issued_at)
    }

    /// Source retireForReprobe: one blocking, tokenless modeset. A connector
    /// removed from drmModeRes must not be named in the atomic request.
    pub fn retire_for_reprobe(
        &mut self,
        connector_exists: bool,
        hdr_metadata: Option<u32>,
    ) -> bool {
        let mut request = self.build_request(&[], true, 0, true, false, hdr_metadata);
        if !connector_exists {
            request
                .properties
                .retain(|property| property.object_id != self.config.connector_id);
        }
        if self
            .importer
            .commit_atomic(AtomicCommitRequest::new(
                &request,
                DRM_MODE_ATOMIC_ALLOW_MODESET,
                0,
                None,
            ))
            .is_none()
        {
            return false;
        }
        self.active_planes.clear();
        true
    }
    pub fn disable(&mut self, hdr_metadata: Option<u32>) -> bool {
        self.disable_while(hdr_metadata, || true)
    }

    pub(super) fn disable_while(
        &mut self,
        hdr_metadata: Option<u32>,
        authorized: impl Fn() -> bool,
    ) -> bool {
        if !authorized() {
            return false;
        }
        let planes = self
            .primary_plane
            .map(|id| PlaneContent {
                plane_id: id,
                ..Default::default()
            })
            .into_iter()
            .collect::<Vec<_>>();
        let request = self.build_request(&planes, true, 0, true, false, hdr_metadata);
        if hdr_metadata.is_some()
            && !self
                .importer
                .test_atomic(AtomicTestRequest::with_modeset(&request))
        {
            return false;
        }
        if !authorized() {
            return false;
        }
        if self
            .importer
            .commit_atomic(AtomicCommitRequest::new(
                &request,
                DRM_MODE_ATOMIC_ALLOW_MODESET,
                0,
                None,
            ))
            .is_none()
        {
            return false;
        }
        self.active_planes.clear();
        true
    }
}

#[cfg(all(test, feature = "vulkan"))]
mod foreign_storage_tests {
    use super::*;
    use crate::{
        backend::drm::drm_device_api::{DrmFramebufferDevice, FramebufferParams},
        compositor::shm_pool::ShmPool,
        render::texture::PixelFormat,
    };
    use smithay::backend::allocator::{Fourcc, Modifier};
    use std::{cell::Cell, os::fd::AsFd};

    struct RejectPlane {
        storage: Rc<ForeignStorageClaims>,
        key: ForeignStorageKey,
        called: Cell<u32>,
    }
    impl DrmFramebufferDevice for RejectPlane {
        fn prime_fd_to_handle(&self, _: std::os::fd::BorrowedFd<'_>) -> Option<u32> {
            None
        }
        fn close_handle(&self, _: u32) -> bool {
            true
        }
        fn add_framebuffer(&self, _: &FramebufferParams) -> Option<u32> {
            None
        }
        fn remove_framebuffer(&self, _: u32) -> bool {
            true
        }
        fn commit_atomic(
            &self,
            _: AtomicCommitRequest<'_>,
        ) -> Option<crate::backend::drm::drm_device_api::AtomicCommitReceipt> {
            panic!("unproved native client plane reached real commit");
        }
        fn test_atomic(&self, _: AtomicTestRequest<'_>) -> bool {
            // The actual controller calls TEST_ONLY with its provisional
            // frame reservation still alive. The GPU cannot take its key.
            assert!(self.storage.acquire(self.key).is_err());
            self.called.set(self.called.get() + 1);
            false
        }
    }

    #[test]
    fn rejected_test_only_plane_returns_exact_provisional_storage_receipt() {
        // Controlled resolved-plane fixture: a local SHM buffer and real
        // kernel inode stand in for a candidate ALREADY resolved by an
        // importer. Production foreign_plane_key rejects this descriptor;
        // this test exercises actual plane assignment/TEST_ONLY/drop logic,
        // not a fake successful DRM import or a new native capability.
        let fd =
            rustix::fs::memfd_create("plane-rejection", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::fs::ftruncate(&fd, 4).unwrap();
        let key = ForeignStorageKey::from_fd(fd.as_fd()).unwrap();
        assert!(ForeignStorageKey::validated_dma_buf(fd.as_fd()).is_err());
        let pool = ShmPool::create(fd, 4).unwrap();
        let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
            pool.create_buffer(Size::new(1, 1), 0, 4, PixelFormat::Bgra8888)
                .unwrap(),
        );
        let storage = Rc::new(ForeignStorageClaims::default());
        let device = Rc::new(RejectPlane {
            storage: storage.clone(),
            key,
            called: Cell::new(0),
        });
        let format = Fourcc::Xrgb8888 as u32;
        let modifier = u64::from(Modifier::Linear);
        let config = ScanoutConfig {
            crtc_id: 7,
            crtc_index: 0,
            planes: vec![DrmPlane {
                id: 5,
                plane_type: DRM_PLANE_TYPE_PRIMARY,
                possible_crtcs: 1,
                formats: [(format, vec![modifier])].into(),
                ..Default::default()
            }],
            mode_size: Size::new(1, 1),
            ..Default::default()
        };
        let mut controller =
            ScanoutController::new(DrmFramebufferImporter::new(device.clone()), config)
                .with_foreign_storage_claims(storage.clone());
        let route = controller.foreign_plane_route();
        let claim = storage.acquire_plane(key, route).unwrap();
        let content = PlaneContent {
            framebuffer_id: 42,
            format,
            modifier,
            buffer: Some(buffer),
            display_rect: Rect::new(0, 0, 1, 1),
            source_rect: Rect::new(0, 0, 1, 1),
            reservation: Some(PlaneReservation::test_foreign_receipt(claim)),
            ..Default::default()
        };
        let fallback = PlaneContent {
            plane_id: 5,
            framebuffer_id: 55,
            format,
            modifier,
            ..Default::default()
        };
        assert!(storage.acquire(key).is_err());
        // A typed receipt cannot turn synthetic SHM into native KMS
        // admission. Exercise the real normal/queued commit boundary first.
        assert!(!controller.commit(
            std::slice::from_ref(&content),
            false,
            Some(123),
            0,
            None,
            false,
            None,
        ));
        assert_eq!(device.called.get(), 0);
        assert!(storage.acquire(key).is_err());
        let tested = controller.validate_resolved(vec![content], vec![fallback]);
        assert_eq!(device.called.get(), 1);
        assert_eq!(controller.test_failures(), 1);
        assert_eq!(tested.len(), 1);
        assert_eq!(tested[0].framebuffer_id, 55);
        assert!(tested[0].reservation.is_none());
        assert!(storage.acquire(key).is_ok());
    }
}
