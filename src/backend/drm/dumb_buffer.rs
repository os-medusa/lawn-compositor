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
        })
    }
    impl Drop for NativeDumb {
        fn drop(&mut self) {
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
    impl DumbBufferStorage for NativeDumb {
        fn info(&self) -> DumbBufferInfo {
            self.info
        }
        fn with_mapping(&mut self, write: &mut dyn FnMut(&mut [u8]) -> bool) -> bool {
            let Some(len) = usize::try_from(self.info.size)
                .ok()
                .filter(|len| *len > 0 && *len <= isize::MAX as usize)
            else {
                return false;
            };
            let Ok(map) = drm_ffi::mode::dumbbuffer::map(self.fd.as_fd(), self.info.handle, 0, 0)
            else {
                return false;
            };
            // SAFETY: map the live DRM dumb allocation using its exact
            // returned size and map offset; &mut self prevents aliasing
            // simultaneous Rust mappings of this uniquely owned allocation.
            let Ok(ptr) = (unsafe {
                rustix::mm::mmap(
                    std::ptr::null_mut(),
                    len,
                    ProtFlags::READ | ProtFlags::WRITE,
                    MapFlags::SHARED,
                    self.fd.as_fd(),
                    map.offset,
                )
            }) else {
                return false;
            };
            let Some(ptr) = NonNull::new(ptr.cast::<u8>()) else {
                // A zero-address mapping cannot be represented as a Rust
                // slice. Unmap that successful mapping instead.
                let _ = unsafe { rustix::mm::munmap(ptr, len) };
                return false;
            };
            let mapping = Mapping { ptr, len };
            // SAFETY: mapping owns the live initialized kernel pages;
            // its scoped unique slice cannot escape the callback.
            let slice =
                unsafe { std::slice::from_raw_parts_mut(mapping.ptr.as_ptr(), mapping.len) };
            write(slice)
        }
    }
}
