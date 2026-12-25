// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/drm_framebuffer.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! The original CPU-copy framebuffer storage. Keep the allocation's actual
//! reported size (drm-rs DumbBuffer hides it) and map only with unique access.
use lawn_toolkit::base::geometry::Size;
use std::os::fd::BorrowedFd;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DumbBufferInfo {
    pub handle: u32,
    pub stride: u32,
    pub size: u64,
}
pub trait DumbBufferStorage {
    fn info(&self) -> DumbBufferInfo;
    fn with_mapping(&mut self, write: &mut dyn FnMut(&mut [u8]) -> bool) -> bool;
}

pub fn allocate_native(fd: BorrowedFd<'_>, size: Size) -> Option<Box<dyn DumbBufferStorage>> {
    native::allocate(fd, size).map(|d| Box::new(d) as Box<dyn DumbBufferStorage>)
}
/// Cursor double buffers retain their mappings until retirement, like the
/// original source. Use the same native dumb allocator and scoped slice API.
pub fn allocate_native_mapped(
    fd: BorrowedFd<'_>,
    size: Size,
) -> Option<Box<dyn DumbBufferStorage>> {
    let mut storage = native::allocate(fd, size)?;
    if !storage.retain_mapping() {
        return None;
    }
    Some(Box::new(storage))
}
#[allow(unsafe_code)]
mod native {
    use super::*;
    use rustix::mm::{MapFlags, ProtFlags};
    use std::{
        os::fd::{AsFd, OwnedFd},
        ptr::NonNull,
    };
    pub(super) struct NativeDumb {
        fd: OwnedFd,
        info: DumbBufferInfo,
        mapped: Option<Mapping>,
    }
    pub(super) fn allocate(fd: BorrowedFd<'_>, size: Size) -> Option<NativeDumb> {
        if size.is_empty() {
            return None;
        }
        // Duplicate the same DRM file description solely to ensure it
        // outlives the dumb allocation. This is not a separate GEM owner.
        let fd = fd.try_clone_to_owned().ok()?;
        let created = drm_ffi::mode::dumbbuffer::create(
            fd.as_fd(),
            size.width as u32,
            size.height as u32,
            32,
            0,
        )
        .ok()?;
        Some(NativeDumb {
            fd,
            info: DumbBufferInfo {
                handle: created.handle,
                stride: created.pitch,
                size: created.size,
            },
            mapped: None,
        })
    }
    impl Drop for NativeDumb {
        fn drop(&mut self) {
            self.mapped.take();
            let _ = drm_ffi::mode::dumbbuffer::destroy(self.fd.as_fd(), self.info.handle);
        }
    }
    struct Mapping {
        ptr: NonNull<u8>,
        len: usize,
    }
    impl Drop for Mapping {
        fn drop(&mut self) {
            // SAFETY: this is the successful mmap range, exclusively owned.
            let _ = unsafe { rustix::mm::munmap(self.ptr.as_ptr().cast(), self.len) };
        }
    }
    impl Mapping {
        fn with_slice(&mut self, write: &mut dyn FnMut(&mut [u8]) -> bool) -> bool {
            // SAFETY: mapping owns the live initialized kernel pages;
            // its scoped unique slice cannot escape the callback.
            let slice = unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) };
            write(slice)
        }
    }
    impl NativeDumb {
        fn map(&self) -> Option<Mapping> {
            let len = usize::try_from(self.info.size)
                .ok()
                .filter(|len| *len > 0 && *len <= isize::MAX as usize)?;
            let map =
                drm_ffi::mode::dumbbuffer::map(self.fd.as_fd(), self.info.handle, 0, 0).ok()?;
            // SAFETY: map the live DRM dumb allocation using its exact
            // reported size and map offset; callers exclusively own storage.
            let ptr = unsafe {
                rustix::mm::mmap(
                    std::ptr::null_mut(),
                    len,
                    ProtFlags::READ | ProtFlags::WRITE,
                    MapFlags::SHARED,
                    self.fd.as_fd(),
                    map.offset,
                )
            }
            .ok()?;
            let Some(ptr) = NonNull::new(ptr.cast::<u8>()) else {
                let _ = unsafe { rustix::mm::munmap(ptr, len) };
                return None;
            };
            Some(Mapping { ptr, len })
        }
        pub(super) fn retain_mapping(&mut self) -> bool {
            if self.mapped.is_none() {
                self.mapped = self.map();
            }
            self.mapped.is_some()
        }
    }
    impl DumbBufferStorage for NativeDumb {
        fn info(&self) -> DumbBufferInfo {
            self.info
        }
        fn with_mapping(&mut self, write: &mut dyn FnMut(&mut [u8]) -> bool) -> bool {
            if let Some(mapping) = &mut self.mapped {
                return mapping.with_slice(write);
            }
            self.map()
                .is_some_and(|mut mapping| mapping.with_slice(write))
        }
    }
}
