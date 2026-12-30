// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/drm_framebuffer.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original renderer GBM BO user data. Reuse gbm's typed userdata (no global
//! cache), including on a front buffer returned to its GBM surface pool.
use super::{
    drm_device_api::FramebufferParams, drm_framebuffer::DrmFramebuffer,
    submitted_frame::CompositedFrameStorage,
};
use crate::render::dmabuf::{DmaBufAttributes, DmaBufPlane, MAX_DMABUF_PLANES};
use lawn_toolkit::base::geometry::Size;
use smithay::reexports::gbm;

/// Provenance of a surface's successful GBM allocation request.
/// A modifier-list allocation that admits INVALID can legitimately report
/// an unknown modifier, but cannot downgrade a known explicit result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GbmAllocationLayout {
    Implicit,
    Explicit,
    ExplicitOrImplicit,
}

/// A renderer BO carries exactly one framebuffer user-data slot. The native
/// implementation uses the already-pinned GBM crate; the source cache policy
/// lives in DrmFramebufferImporter.
pub trait RendererBo {
    fn size(&self) -> Size;
    fn format(&self) -> u32;
    fn native_params(&self) -> Option<FramebufferParams>;
    fn export_dma_buf(&self) -> Option<DmaBufAttributes>;
    fn framebuffer(&self) -> Option<&DrmFramebuffer>;
    fn framebuffer_mut(&mut self) -> Option<&mut DrmFramebuffer>;
    fn keep(&mut self, framebuffer: DrmFramebuffer);
}

impl RendererBo for gbm::BufferObject<DrmFramebuffer> {
    fn size(&self) -> Size {
        Size::new(self.width() as i32, self.height() as i32)
    }
    fn format(&self) -> u32 {
        native::raw_format(self)
    }
    fn native_params(&self) -> Option<FramebufferParams> {
        let count = self.plane_count() as usize;
        if !(1..=MAX_DMABUF_PLANES).contains(&count) {
            return None;
        }
        let mut params = FramebufferParams {
            width: self.width(),
            height: self.height(),
            format: RendererBo::format(self),
            modifier: self.modifier().into(),
            plane_count: count,
            ..Default::default()
        };
        for i in 0..count {
            params.handles[i] = native::raw_handle(self, i);
            params.strides[i] = self.stride_for_plane(i as i32);
            params.offsets[i] = self.offset(i as i32);
        }
        Some(params)
    }
    fn export_dma_buf(&self) -> Option<DmaBufAttributes> {
        let count = self.plane_count() as usize;
        if !(1..=MAX_DMABUF_PLANES).contains(&count) {
            return None;
        }
        let mut planes = Vec::with_capacity(count);
        for i in 0..count {
            // The actual gbm crate owns the exported descriptor; does not
            // transfer or close the originating renderer BO's native handle.
            planes.push(DmaBufPlane {
                fd: self.fd_for_plane(i as i32).ok()?,
                offset: self.offset(i as i32),
                stride: self.stride_for_plane(i as i32),
            });
        }
        Some(DmaBufAttributes::new(
            RendererBo::size(self),
            RendererBo::format(self),
            self.modifier().into(),
            false,
            planes,
        ))
    }
    fn framebuffer(&self) -> Option<&DrmFramebuffer> {
        self.userdata()
    }
    fn framebuffer_mut(&mut self) -> Option<&mut DrmFramebuffer> {
        self.userdata_mut()
    }
    fn keep(&mut self, framebuffer: DrmFramebuffer) {
        drop(self.take_userdata());
        self.set_userdata(framebuffer);
    }
}

/// A locked front BO returned by gbm::Surface<DrmFramebuffer> can be held
/// by SubmittedFrame directly; its RAII Drop releases the front-buffer lock,
/// and the slot lives on the actual BO until the GBM surface destroys it.
impl CompositedFrameStorage for gbm::BufferObject<DrmFramebuffer> {}

#[allow(unsafe_code)]
mod native {
    use super::*;
    use gbm::AsRaw;
    pub(super) fn raw_format(bo: &gbm::BufferObject<DrmFramebuffer>) -> u32 {
        // The typed gbm::format() panics on FourCCs unknown to drm-fourcc.
        // SAFETY: live native BO; only read the original raw format.
        unsafe { gbm_sys::gbm_bo_get_format(bo.as_raw().cast_mut()) }
    }
    pub(super) fn raw_handle(bo: &gbm::BufferObject<DrmFramebuffer>, plane: usize) -> u32 {
        // SAFETY: caller limits plane to actual count. Linux GEM handle
        // occupies the u32 union member, exactly as the source forBuffer.
        unsafe { bo.handle_for_plane(plane as i32).u32_ }
    }
}
