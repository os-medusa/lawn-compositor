// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original DrmOutput::acquireComposited transfer path. The source tries
//! direct registration on its own GPU, import then bounded CPU copy on a
//! foreign GPU; it does not invent a separate GPU copy renderer.
use super::{
    drm_framebuffer::{DrmFramebuffer, DrmFramebufferImporter, FramebufferInfo},
    drm_multi_device_planner::{CrossGpuCapabilities, CrossGpuTransfer, choose_cross_gpu_transfer},
    renderer_bo::{GbmAllocationLayout, RendererBo},
    scanout_controller::PlaneContent,
    submitted_frame::CompositedFrameStorage,
};
use lawn_toolkit::base::geometry::Rect;
use smithay::{backend::allocator::Fourcc, reexports::gbm};

/// Primary plane description plus the front-buffer lock retained by the
/// submitted/queued/current frame until the source retires that frame.
pub struct CompositedBuffer {
    pub primary: PlaneContent,
    pub storage: Box<dyn CompositedFrameStorage>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompositedBufferOrigin {
    Local(GbmAllocationLayout),
    Foreign,
}

#[derive(Default)]
pub struct CompositedTransferState {
    last_route: Option<CrossGpuTransfer>,
    unavailable: bool,
}
impl CompositedTransferState {
    pub fn last_route(&self) -> Option<CrossGpuTransfer> {
        self.last_route
    }
    pub fn transfer_unavailable(&self) -> bool {
        self.unavailable
    }
    pub(super) fn begin_acquisition(&mut self) {
        self.unavailable = false;
    }
    /// Called with an actual locked GBM object by DrmGbmSurface. The callback
    /// is only used after a foreign DMA-BUF import failed, and must finish
    /// the current rendering context before reading the pixels.
    pub fn transfer<B: RendererBo>(
        &mut self,
        bo: &mut B,
        importer: &DrmFramebufferImporter,
        primary_plane: u32,
        origin: CompositedBufferOrigin,
        finish_and_copy: impl FnOnce(&mut B, &DrmFramebufferImporter) -> Option<FramebufferInfo>,
    ) -> Option<PlaneContent> {
        self.begin_acquisition();
        let foreign = origin == CompositedBufferOrigin::Foreign;
        let size = bo.size();
        let frame_pixels = i64::from(size.width) * i64::from(size.height);
        let mut route = choose_cross_gpu_transfer(&CrossGpuCapabilities {
            same_device: !foreign,
            dma_buf_import: true,
            frame_pixels,
            ..Default::default()
        });
        let result = match route {
            CrossGpuTransfer::Direct => {
                let CompositedBufferOrigin::Local(allocation) = origin else {
                    return None;
                };
                importer.for_buffer(bo, allocation)
            }
            CrossGpuTransfer::DmaBufImport => {
                let imported = importer.import_for_buffer(bo);
                if imported.is_some() {
                    imported
                } else {
                    route = choose_cross_gpu_transfer(&CrossGpuCapabilities {
                        cpu_mappable: !size.is_empty()
                            && matches!(
                                Fourcc::try_from(bo.format()),
                                Ok(Fourcc::Xrgb8888 | Fourcc::Argb8888)
                            ),
                        frame_pixels,
                        ..Default::default()
                    });
                    if route == CrossGpuTransfer::CpuCopy {
                        finish_and_copy(bo, importer)
                    } else {
                        None
                    }
                }
            }
            _ => unreachable!("initial transfer is direct or DMA-BUF import"),
        };
        let Some(info) = result else {
            self.unavailable = foreign;
            return None;
        };
        self.last_route = Some(route);
        Some(PlaneContent {
            plane_id: primary_plane,
            framebuffer_id: info.id,
            format: info.format,
            modifier: info.modifier,
            display_rect: Rect::from(size),
            source_rect: Rect::from(size),
            ..Default::default()
        })
    }
}

/// Native mapped read without an extra full-frame copy. Mesa owns the BO;
/// its typed framebuffer slot is temporarily moved out and always restored
/// (or replaced only after successful copy), preserving original reuse.
pub(super) fn copy_mapped_gbm(
    bo: &mut gbm::BufferObject<DrmFramebuffer>,
    importer: &DrmFramebufferImporter,
) -> Option<FramebufferInfo> {
    let size = RendererBo::size(bo);
    let format = RendererBo::format(bo);
    let mut previous = bo.take_userdata();
    let result = bo
        .map(0, 0, size.width as u32, size.height as u32, |mapped| {
            importer.copy_for_buffer_slot(
                previous.as_mut(),
                size,
                format,
                mapped.buffer(),
                mapped.stride(),
            )
        })
        .ok()
        .flatten();
    let info = if let Some((info, replacement)) = result {
        if let Some(fb) = replacement {
            previous = Some(fb);
        }
        Some(info)
    } else {
        None
    };
    if let Some(fb) = previous {
        bo.set_userdata(fb);
    }
    info
}
