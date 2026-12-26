// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Backend-independent capture ownership. The existing protocol manager owns
//! session authorization, topology epochs, source selection and delivery. A
//! renderer owns actual private readback/destination writes and their proof;
//! no render backend may satisfy a capture with an unproved completion.
use super::{
    dmabuf::DmaBufFormats, egl_renderer::EglRenderer, gl_render_pass::GlPendingImage,
    output_render_context::OutputRenderContext, renderer::Renderer,
};
use crate::compositor::surface::SurfaceBuffer;
use lawn_toolkit::{base::geometry::Size, ui::bitmap::Bitmap};
use std::rc::Rc;

/// A private compositor-owned readback, not a client buffer or protocol
/// authority. `take` must return a null bitmap unless the issuing backend
/// can prove the pixels are complete; no event-loop or client dispatch here.
pub(crate) trait PendingCapturePixels {
    fn take(&self) -> Bitmap<'static>;
}
impl PendingCapturePixels for GlPendingImage {
    fn take(&self) -> Bitmap<'static> {
        GlPendingImage::take(self)
    }
}
#[derive(Clone, Default)]
pub(crate) struct CaptureReadback {
    pub(crate) later: Option<Rc<dyn PendingCapturePixels>>,
    pub(crate) image: Bitmap<'static>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaptureWriteOutcome {
    Complete,
    Rejected,
    Revoked,
    /// Actual GPU destination ownership may still be held. The renderer must
    /// retain destination resources and call the supplied retirement hook only
    /// after positive completion, not on a timeout or guessed fence signal.
    Unproven,
}

/// Private GPU source recorded into the exact output command. Delivery is
/// deferred to the manager's matching presentation generation, and still
/// requires actual producer proof plus fresh authorization of the write.
/// This object never owns protocol authority or a presented KMS image.
pub(crate) trait PendingCaptureWrite {
    fn write(
        &self,
        buffer: &Rc<dyn SurfaceBuffer>,
        authorize_write: &dyn Fn() -> bool,
        failed_after_proof: Box<dyn FnOnce()>,
    ) -> CaptureWriteOutcome;
}
pub(crate) enum CaptureWriteResult {
    Immediate(CaptureWriteOutcome),
    Deferred(Rc<dyn PendingCaptureWrite>),
}

pub(crate) trait CaptureRenderer: Renderer + Sized {
    fn capture_dma_buf_formats(&self) -> &DmaBufFormats;
    fn capture_dma_buf_device(&self) -> libc::dev_t;
    fn supports_managed_sdr_capture(&mut self) -> bool;
    /// True only when the current output's exact pixels can be reused in the
    /// isolated capture pass. Otherwise the shared privacy-filtered painter
    /// renders the actual allowed scene, never an arbitrary stale target.
    fn copy_output_frame(&self, size: Size) -> bool;
    fn capture_pixels(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        explicit: bool,
        paint: impl FnMut(&mut Self),
    ) -> CaptureReadback;
    /// Own an actual client destination until positive completion. The
    /// authorization predicate must be rechecked immediately before the first
    /// destination write; painting a private intermediate is not permission
    /// to publish it. The protocol manager remains the unique authority.
    fn capture_to_buffer(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        buffer: &Rc<dyn SurfaceBuffer>,
        paint: impl FnOnce(&mut Self),
        authorize_write: impl FnOnce() -> bool,
        failed_after_proof: impl FnOnce() + 'static,
    ) -> CaptureWriteResult;
}
impl CaptureRenderer for EglRenderer {
    fn capture_dma_buf_formats(&self) -> &DmaBufFormats {
        EglRenderer::capture_dma_buf_formats(self)
    }
    fn capture_dma_buf_device(&self) -> libc::dev_t {
        EglRenderer::capture_dma_buf_device(self)
    }
    fn supports_managed_sdr_capture(&mut self) -> bool {
        EglRenderer::supports_managed_sdr_capture(self)
    }
    fn copy_output_frame(&self, size: Size) -> bool {
        EglRenderer::copy_output_frame(self, size)
    }
    fn capture_pixels(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        explicit: bool,
        mut paint: impl FnMut(&mut Self),
    ) -> CaptureReadback {
        // Exact source EGL delayed-readback path, including its synchronous
        // fallback when a native pixel-pack buffer is unavailable.
        let later = if explicit {
            self.capture_image_later(output, size, &mut paint)
        } else {
            self.capture_frame_later(&mut paint)
        };
        let image = if later.is_some() {
            Bitmap::default()
        } else if explicit {
            self.capture_image(output, size, &mut paint)
        } else {
            self.capture_frame(&mut paint)
        };
        CaptureReadback {
            later: later.map(|pixels| pixels as Rc<dyn PendingCapturePixels>),
            image,
        }
    }
    fn capture_to_buffer(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        buffer: &Rc<dyn SurfaceBuffer>,
        paint: impl FnOnce(&mut Self),
        authorize_write: impl FnOnce() -> bool,
        failed_after_proof: impl FnOnce() + 'static,
    ) -> CaptureWriteResult {
        CaptureWriteResult::Immediate(EglRenderer::capture_to_buffer(
            self,
            output,
            size,
            buffer,
            paint,
            authorize_write,
            failed_after_proof,
        ))
    }
}

// Native Vulkan uses the same authorization, topology and presentation gate
// in ImageCaptureManager. Private readback and deferred private GPU sources
// retain the real output submission proof independently.
#[cfg(feature = "vulkan")]
impl PendingCapturePixels for super::vulkan_renderer::VulkanPendingCapture {
    fn take(&self) -> Bitmap<'static> {
        super::vulkan_renderer::VulkanPendingCapture::take(self)
    }
}
#[cfg(feature = "vulkan")]
impl CaptureRenderer for super::vulkan_renderer::VulkanRenderer {
    fn capture_dma_buf_formats(&self) -> &DmaBufFormats {
        self.capture_destination_formats()
    }
    fn capture_dma_buf_device(&self) -> libc::dev_t {
        self.capture_destination_device()
    }
    fn supports_managed_sdr_capture(&mut self) -> bool {
        false
    }
    fn copy_output_frame(&self, _size: Size) -> bool {
        false
    }
    fn capture_pixels(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        explicit: bool,
        paint: impl FnMut(&mut Self),
    ) -> CaptureReadback {
        CaptureReadback {
            later: self
                .capture_owned_image_later(output, size, explicit, paint)
                .map(|pixels| pixels as Rc<dyn PendingCapturePixels>),
            image: Bitmap::default(),
        }
    }
    fn capture_to_buffer(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        buffer: &Rc<dyn SurfaceBuffer>,
        paint: impl FnOnce(&mut Self),
        authorize_write: impl FnOnce() -> bool,
        _failed_after_proof: impl FnOnce() + 'static,
    ) -> CaptureWriteResult {
        // No destination write at recording time. The actual target is
        // revalidated at matching presentation and before queue submit.
        if !self.valid_capture_destination(buffer, size) {
            return CaptureWriteResult::Immediate(CaptureWriteOutcome::Rejected);
        }
        match self.record_capture_write(output, size, paint) {
            Ok(write) if authorize_write() => CaptureWriteResult::Deferred(write),
            Ok(_) => CaptureWriteResult::Immediate(CaptureWriteOutcome::Revoked),
            Err(_) => CaptureWriteResult::Immediate(CaptureWriteOutcome::Rejected),
        }
    }
}
