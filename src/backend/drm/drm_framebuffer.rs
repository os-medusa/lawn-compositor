// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/drm_framebuffer.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original framebuffer import for both GBM-shared and unshared DRM files.
//! Preserve separate ownership paths; never close Mesa's handles through PRIME.
use super::drm_device_api::{
    AtomicCommitRequest, AtomicTestRequest, DrmFramebufferDevice, FramebufferParams,
};
use super::gbm_import::SharedGbmBuffer;
use crate::render::{
    dmabuf::{DmaBufAttributes, MAX_DMABUF_PLANES},
    scanout::{ScanoutBuffer, ScanoutDeviceId, ScanoutImport},
};
use lawn_toolkit::base::geometry::Size;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    os::fd::BorrowedFd,
    rc::{Rc, Weak},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FramebufferInfo {
    pub id: u32,
    pub size: Size,
    pub format: u32,
    pub modifier: u64,
}

struct Importer {
    device: Rc<dyn DrmFramebufferDevice>,
    id: ScanoutDeviceId,
    // drmPrimeFDToHandle reuses the same GEM handle for the same buffer.
    // A weak registry plus Rc guards implements the original per-device refcount.
    handles: RefCell<HashMap<u32, Weak<GemHandle>>>,
    import_failures: Cell<u64>,
}

struct GemHandle {
    handle: u32,
    owner: Rc<Importer>,
}
impl Drop for GemHandle {
    fn drop(&mut self) {
        self.owner.handles.borrow_mut().remove(&self.handle);
        self.owner.device.close_handle(self.handle);
    }
}
impl Importer {
    fn retain(self: &Rc<Self>, fd: BorrowedFd<'_>) -> Option<Rc<GemHandle>> {
        let handle = self.device.prime_fd_to_handle(fd)?;
        let mut handles = self.handles.borrow_mut();
        if let Some(existing) = handles.get(&handle).and_then(Weak::upgrade) {
            return Some(existing);
        }
        let owned = Rc::new(GemHandle {
            handle,
            owner: self.clone(),
        });
        handles.insert(handle, Rc::downgrade(&owned));
        Some(owned)
    }
}

/// KMS framebuffer is dropped before the last GEM handle; the device lives
/// as long as any cached framebuffer or GEM handle references it.
pub struct DrmFramebuffer {
    info: FramebufferInfo,
    _handles: Vec<Rc<GemHandle>>,
    _shared_bo: Option<Box<dyn SharedGbmBuffer>>,
    // Drop last: typed gbm BufferObject keeps a GBM pointer, not the DRM fd owner.
    owner: Rc<Importer>,
}
impl DrmFramebuffer {
    pub fn info(&self) -> FramebufferInfo {
        self.info
    }
}
impl ScanoutImport for DrmFramebuffer {}
impl Drop for DrmFramebuffer {
    fn drop(&mut self) {
        if self.info.id != 0 {
            self.owner.device.remove_framebuffer(self.info.id);
        }
        // Field drop then releases GEM references, after CLOSEFB/RMFB.
    }
}

/// Kernel property blob reference owned by a controller. The kernel also
/// holds its own reference to any blob currently installed on the CRTC.
pub(super) struct PropertyBlob {
    id: u32,
    owner: Rc<Importer>,
}
impl PropertyBlob {
    pub fn id(&self) -> u32 {
        self.id
    }
}
impl Drop for PropertyBlob {
    fn drop(&mut self) {
        self.owner.device.destroy_property_blob(self.id);
    }
}

/// Create one for each DRM file; clones share device identity and
/// imported GEM handles across all controllers using that file.
#[derive(Clone)]
pub struct DrmFramebufferImporter(Rc<Importer>);
impl DrmFramebufferImporter {
    pub fn new(device: Rc<dyn DrmFramebufferDevice>) -> Self {
        Self(Rc::new(Importer {
            device,
            id: ScanoutDeviceId::new(),
            handles: RefCell::default(),
            import_failures: Cell::new(0),
        }))
    }
    pub fn device_id(&self) -> ScanoutDeviceId {
        self.0.id
    }
    pub(super) fn create_property_blob(&self, data: &mut [u8]) -> Option<PropertyBlob> {
        let id = self
            .0
            .device
            .create_property_blob(data)
            .filter(|id| *id != 0)?;
        Some(PropertyBlob {
            id,
            owner: self.0.clone(),
        })
    }
    pub(super) fn commit_atomic(
        &self,
        request: AtomicCommitRequest<'_>,
    ) -> Option<crate::render::sync_fence::SyncFence> {
        self.0.device.commit_atomic(request)
    }
    pub(super) fn test_atomic(&self, request: AtomicTestRequest<'_>) -> bool {
        self.0.device.test_atomic(request)
    }
    pub fn import_failures(&self) -> u64 {
        self.0.import_failures.get()
    }

    pub fn from_dma_buf(&self, attrs: &DmaBufAttributes) -> Option<DrmFramebuffer> {
        let size = attrs.size();
        if size.is_empty() || !(1..=MAX_DMABUF_PLANES).contains(&attrs.plane_count()) {
            return None;
        }
        let mut params = FramebufferParams {
            width: size.width as u32,
            height: size.height as u32,
            format: attrs.format(),
            modifier: attrs.modifier(),
            plane_count: attrs.plane_count(),
            ..Default::default()
        };
        let mut handles = Vec::with_capacity(params.plane_count);
        let shared_bo = if let Some(gbm) = self.0.device.shared_gbm() {
            // Mesa owns the GEM handles on a renderer-shared file. Never
            // import through PRIME or close these handles ourselves.
            let bo = gbm.import(attrs)?;
            for (i, plane) in attrs.planes().enumerate() {
                params.handles[i] = bo.plane_handle(i)?;
                params.strides[i] = plane.stride;
                params.offsets[i] = plane.offset;
            }
            Some(bo)
        } else {
            for (i, plane) in attrs.planes().enumerate() {
                let retained = self.0.retain(plane.fd)?;
                params.handles[i] = retained.handle;
                params.strides[i] = plane.stride;
                params.offsets[i] = plane.offset;
                handles.push(retained);
            }
            None
        };
        // Partial PRIME or AddFB2 failure releases the already retained
        // handles automatically, in the same ownership scope.
        let id = self
            .0
            .device
            .add_framebuffer(&params)
            .filter(|id| *id != 0)?;
        Some(DrmFramebuffer {
            owner: self.0.clone(),
            info: FramebufferInfo {
                id,
                size,
                format: params.format,
                modifier: params.modifier,
            },
            _handles: handles,
            _shared_bo: shared_bo,
        })
    }

    /// Source ScanoutController::framebufferFor: failed imports are cached
    /// as well as successful ones, and never disturb the renderer import.
    pub fn framebuffer_for(&self, buffer: &dyn ScanoutBuffer) -> Option<FramebufferInfo> {
        let cache = buffer.scanout_imports();
        if cache.scanout_import_failed(self.device_id()) {
            return None;
        }
        if let Some(import) = cache.scanout_import(self.device_id()) {
            return import
                .downcast_ref::<DrmFramebuffer>()
                .map(DrmFramebuffer::info);
        }
        let result = self.from_dma_buf(buffer.scanout_attributes());
        if result.is_none() {
            self.0.import_failures.set(self.0.import_failures.get() + 1);
        }
        let info = result.as_ref().map(DrmFramebuffer::info);
        cache.set_scanout_import(
            self.device_id(),
            result.map(|fb| Box::new(fb) as Box<dyn ScanoutImport>),
        );
        info
    }
}
