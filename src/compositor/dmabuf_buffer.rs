// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/buffer.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original retained-client GPU buffer lifetime, using Smithay-owned DMA-BUF
//! attributes where representable and the existing original Buffer state.
use super::{buffer::Buffer, surface::SurfaceBuffer};
use crate::render::{
    dmabuf::{DmaBufAttributes, DmaBufDevice},
    scanout::{ScanoutBuffer, ScanoutImports},
    sync_fence::SyncFence,
    texture::{PixelFormat, Texture},
};
use lawn_toolkit::base::geometry::Size;
use std::rc::Rc;

/// Texture ownership and the client plane lifetime travel together. The
/// texture is dropped before the plane descriptors, even if the buffer
/// resource itself was destroyed while a renderer still holds this handle.
pub struct ImportedTexture {
    texture: Box<dyn Texture>,
    attributes: DmaBufAttributes,
}

impl ImportedTexture {
    pub fn texture(&self) -> &dyn Texture {
        self.texture.as_ref()
    }
    pub fn attributes(&self) -> &DmaBufAttributes {
        &self.attributes
    }
}

pub struct DmaBufBuffer {
    // Native scanout imports must be destroyed before the client plane owner.
    scanout_imports: ScanoutImports,
    imported: Rc<ImportedTexture>,
    format: PixelFormat,
    buffer: Buffer,
}

impl DmaBufBuffer {
    /// Import once, before creating the wl_buffer. On every failure Rust
    /// drops the transferred plane handles as in the original.
    pub fn create(
        device: Option<&mut dyn DmaBufDevice>,
        attributes: DmaBufAttributes,
    ) -> Option<Self> {
        let device = device?;
        let texture = device.import_dma_buf(&attributes)?;
        let format = texture.format();
        Some(Self {
            scanout_imports: ScanoutImports::default(),
            imported: Rc::new(ImportedTexture {
                texture,
                attributes,
            }),
            format,
            buffer: Buffer::new(true),
        })
    }

    pub fn buffer(&self) -> &Buffer {
        &self.buffer
    }
    pub fn attributes(&self) -> &DmaBufAttributes {
        self.imported.attributes()
    }
    pub fn texture(&self) -> Rc<ImportedTexture> {
        self.imported.clone()
    }
    pub fn size(&self) -> Size {
        self.attributes().size()
    }
    pub fn format(&self) -> PixelFormat {
        self.format
    }
    pub fn stride(&self) -> i32 {
        self.attributes()
            .planes()
            .next()
            .map_or(0, |plane| plane.stride as i32)
    }
    pub fn implicit_fences(&self) -> Vec<SyncFence> {
        self.attributes()
            .planes()
            .filter_map(|plane| native::export_read_fence(plane.fd))
            .collect()
    }
    pub fn on_scanout_acquired(&self) {
        self.buffer.on_scanout_acquired();
    }
    pub fn on_scanout_released(&self, fence: SyncFence) {
        self.buffer.on_scanout_released(fence);
    }
}

impl SurfaceBuffer for DmaBufBuffer {
    fn buffer(&self) -> &Buffer {
        self.buffer()
    }
    fn size(&self) -> Size {
        self.size()
    }
    fn format(&self) -> PixelFormat {
        self.format()
    }
    fn stride(&self) -> i32 {
        self.stride()
    }
    fn with_pixel_access(&self, _: &mut dyn FnMut(*const u8, usize)) -> Option<bool> {
        None
    }
    fn implicit_fences(&self) -> Vec<SyncFence> {
        self.implicit_fences()
    }
    fn supports_explicit_sync(&self) -> bool {
        true
    }
    fn imported_texture(&self) -> Option<Rc<ImportedTexture>> {
        Some(self.texture())
    }
    fn scanout_buffer(&self) -> Option<&dyn ScanoutBuffer> {
        Some(self)
    }
}

impl ScanoutBuffer for DmaBufBuffer {
    fn scanout_attributes(&self) -> &DmaBufAttributes {
        self.attributes()
    }
    fn scanout_imports(&self) -> &ScanoutImports {
        &self.scanout_imports
    }
    fn on_scanout_acquired(&self) {
        DmaBufBuffer::on_scanout_acquired(self);
    }
    fn on_scanout_released(&self, fence: SyncFence) {
        DmaBufBuffer::on_scanout_released(self, fence);
    }
}

#[allow(unsafe_code)]
mod native {
    use super::SyncFence;
    use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

    #[repr(C)]
    struct DmaBufExportSyncFile {
        flags: u32,
        fd: i32,
    }
    const _: () = assert!(std::mem::size_of::<DmaBufExportSyncFile>() == 8);
    const DMA_BUF_SYNC_READ: u32 = 1;
    const DMA_BUF_IOCTL_EXPORT_SYNC_FILE: libc::Ioctl =
        libc::_IOWR::<DmaBufExportSyncFile>(b'b' as u32, 2);

    pub fn export_read_fence(fd: BorrowedFd<'_>) -> Option<SyncFence> {
        let mut request = DmaBufExportSyncFile {
            flags: DMA_BUF_SYNC_READ,
            fd: -1,
        };
        loop {
            // SAFETY: fd is borrowed from owned storage, and the request has
            // the exact Linux dma_buf_export_sync_file layout.
            let result = unsafe {
                libc::ioctl(fd.as_raw_fd(), DMA_BUF_IOCTL_EXPORT_SYNC_FILE, &mut request)
            };
            if result == 0 && request.fd >= 0 {
                // SAFETY: this successful kernel ioctl transfers a fresh fd.
                return Some(SyncFence::new(unsafe { OwnedFd::from_raw_fd(request.fd) }));
            }
            if result != 0
                && matches!(
                    std::io::Error::last_os_error().raw_os_error(),
                    Some(libc::EINTR | libc::EAGAIN)
                )
            {
                continue;
            }
            return None;
        }
    }
}
