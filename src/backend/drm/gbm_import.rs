// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/drm_framebuffer.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original shared-DRM-file GBM import, with Mesa-owned GEM handles.
//! Known formats use the actual gbm Device reexported by Smithay; only
//! driver FourCCs missing from drm-fourcc retain raw GBM import.
use crate::render::dmabuf::{DmaBufAttributes, MAX_DMABUF_PLANES};
use smithay::{
    backend::allocator::{Fourcc, Modifier},
    reexports::gbm,
};
use std::os::fd::AsFd;

pub trait SharedGbmBuffer {
    fn plane_handle(&self, plane: usize) -> Option<u32>;
}
pub trait SharedGbmDevice {
    fn import(&self, attributes: &DmaBufAttributes) -> Option<Box<dyn SharedGbmBuffer>>;
}

pub struct NativeSharedGbm<D: AsFd + Clone + 'static> {
    device: gbm::Device<D>,
}
impl<D: AsFd + Clone + 'static> NativeSharedGbm<D> {
    pub fn new(device: gbm::Device<D>) -> Self {
        Self { device }
    }
}
impl<D: AsFd + Clone + 'static> SharedGbmDevice for NativeSharedGbm<D> {
    fn import(&self, attrs: &DmaBufAttributes) -> Option<Box<dyn SharedGbmBuffer>> {
        let size = attrs.size();
        if size.is_empty() || !(1..=MAX_DMABUF_PLANES).contains(&attrs.plane_count()) {
            return None;
        }
        // Exactly GBM_BO_IMPORT_FD_MODIFIER + SCANOUT, even for an implicit
        // modifier. The original uses client data, not re-queried strides.
        let mut fds = [None; 4];
        let mut strides = [0; 4];
        let mut offsets = [0; 4];
        for (i, plane) in attrs.planes().enumerate() {
            fds[i] = Some(plane.fd);
            strides[i] = plane.stride as i32;
            offsets[i] = plane.offset as i32;
        }
        if let Ok(format) = Fourcc::try_from(attrs.format()) {
            let bo = self
                .device
                .import_buffer_object_from_dma_buf_with_modifiers::<()>(
                    attrs.plane_count() as u32,
                    fds,
                    size.width as u32,
                    size.height as u32,
                    format,
                    gbm::BufferObjectFlags::SCANOUT,
                    strides,
                    offsets,
                    Modifier::from(attrs.modifier()),
                )
                .ok()?;
            Some(Box::new(bo))
        } else {
            native::import_raw(&self.device, attrs)
        }
    }
}
impl SharedGbmBuffer for gbm::BufferObject<()> {
    fn plane_handle(&self, plane: usize) -> Option<u32> {
        if plane >= self.plane_count() as usize {
            return None;
        }
        native::positive_handle(self.handle_for_plane(plane as i32))
    }
}

#[allow(unsafe_code)]
mod native {
    use super::*;
    use gbm::AsRaw;
    use std::{os::fd::AsRawFd, ptr::NonNull};
    pub fn positive_handle(handle: gbm_sys::gbm_bo_handle) -> Option<u32> {
        // SAFETY: Linux GBM exposes the DRM GEM handle in the s32/u32
        // union member; the source requires s32 > 0.
        let value = unsafe { handle.s32 };
        (value > 0).then_some(value as u32)
    }
    struct RawBo<D: AsFd + Clone + 'static> {
        bo: NonNull<gbm_sys::gbm_bo>,
        _device: gbm::Device<D>,
    }
    impl<D: AsFd + Clone + 'static> SharedGbmBuffer for RawBo<D> {
        fn plane_handle(&self, plane: usize) -> Option<u32> {
            // SAFETY: the BO stays live; check the reported plane count.
            let count = unsafe { gbm_sys::gbm_bo_get_plane_count(self.bo.as_ptr()) };
            if count <= 0 || plane >= count as usize {
                return None;
            }
            positive_handle(unsafe {
                gbm_sys::gbm_bo_get_handle_for_plane(self.bo.as_ptr(), plane as i32)
            })
        }
    }
    impl<D: AsFd + Clone + 'static> Drop for RawBo<D> {
        fn drop(&mut self) {
            // SAFETY: import transferred unique BO ownership.
            unsafe {
                gbm_sys::gbm_bo_destroy(self.bo.as_ptr());
            }
        }
    }
    pub(super) fn import_raw<D: AsFd + Clone + 'static>(
        device: &gbm::Device<D>,
        attrs: &DmaBufAttributes,
    ) -> Option<Box<dyn SharedGbmBuffer>> {
        let mut data = gbm_sys::gbm_import_fd_modifier_data {
            width: attrs.size().width as u32,
            height: attrs.size().height as u32,
            format: attrs.format(),
            num_fds: attrs.plane_count() as u32,
            fds: [-1; 4],
            strides: [0; 4],
            offsets: [0; 4],
            modifier: attrs.modifier(),
        };
        for (i, plane) in attrs.planes().enumerate() {
            data.fds[i] = plane.fd.as_raw_fd();
            data.strides[i] = plane.stride as i32;
            data.offsets[i] = plane.offset as i32;
        }
        // SAFETY: descriptor borrows and exact import structure are live,
        // device comes from the actual GBM owner, and the API transfers the BO.
        let bo = NonNull::new(unsafe {
            gbm_sys::gbm_bo_import(
                device.as_raw().cast_mut(),
                gbm_sys::GBM_BO_IMPORT_FD_MODIFIER,
                (&mut data as *mut gbm_sys::gbm_import_fd_modifier_data).cast(),
                gbm_sys::gbm_bo_flags::GBM_BO_USE_SCANOUT,
            )
        })?;
        Some(Box::new(RawBo {
            bo,
            _device: device.clone(),
        }))
    }
    #[test]
    fn linux_gem_union_preserves_positive_signed_handle_rule() {
        for val in [-1, 0, 1, i32::MAX] {
            assert_eq!(
                positive_handle(gbm_sys::gbm_bo_handle { s32: val }),
                (val > 0).then_some(val as u32)
            );
        }
    }
}
