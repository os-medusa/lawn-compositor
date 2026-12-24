// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/common/drm_wrapper.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original atomic property collection. Convert to the tested drm-rs builder
//! used by Smithay for native requests without a page-flip user-data token.
use smithay::reexports::drm::control::{atomic::AtomicModeReq, from_u32};
use std::{io, num::NonZeroU32};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AtomicProperty {
    pub object_id: u32,
    pub property_id: u32,
    pub value: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AtomicRequest {
    pub properties: Vec<AtomicProperty>,
}

impl AtomicRequest {
    pub fn add(&mut self, object_id: u32, property_id: u32, value: u64) {
        // Optional properties absent from the driver are never submitted.
        if property_id != 0 {
            self.properties.push(AtomicProperty {
                object_id,
                property_id,
                value,
            });
        }
    }

    /// drm-rs sorts object/property IDs and replaces duplicate assignments.
    /// The original ordered property list is retained above. No custom kernel array
    /// construction or raw pointer manipulation is needed for this path.
    ///
    /// The backend must still validate flags and handle pointer-valued
    /// properties (OUT_FENCE_PTR), release fences and event queue ownership.
    pub fn to_native(&self) -> io::Result<AtomicModeReq> {
        let mut native = AtomicModeReq::new();
        for property in &self.properties {
            let object = NonZeroU32::new(property.object_id)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "zero DRM object ID"))?;
            let id = from_u32(property.property_id).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "zero DRM property ID")
            })?;
            native.add_raw_property(object, id, property.value);
        }
        Ok(native)
    }
}

/// TEST_ONLY requests from the controller contain only value properties and
/// borrowed acquire-fence descriptor numbers. No OUT_FENCE_PTR or event token.
pub struct AtomicTestRequest<'a> {
    request: &'a AtomicRequest,
}
impl<'a> AtomicTestRequest<'a> {
    pub(super) fn new(request: &'a AtomicRequest) -> Self {
        Self { request }
    }
    pub fn properties(&self) -> &[AtomicProperty] {
        &self.request.properties
    }
    fn to_native(&self) -> io::Result<AtomicModeReq> {
        self.request.to_native()
    }
}

/// Raw AddFB2 parameters, preserving the driver's FourCC and per-plane values.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FramebufferParams {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub modifier: u64,
    pub plane_count: usize,
    pub handles: [u32; 4],
    pub strides: [u32; 4],
    pub offsets: [u32; 4],
}

impl FramebufferParams {
    pub fn modifier_arguments(&self) -> ([u64; 4], u32) {
        let mut modifiers = [0; 4];
        let mut flags = 0;
        if self.modifier != u64::from(smithay::backend::allocator::Modifier::Invalid) {
            modifiers[..self.plane_count.min(4)].fill(self.modifier);
            flags = drm_ffi::DRM_MODE_FB_MODIFIERS;
        }
        (modifiers, flags)
    }
}

/// The non-GBM-shared file's native GEM/FB operations. The GBM-shared path
/// requires a separate import that lets Mesa keep ownership of its handles.
pub trait PrimeFramebufferDevice {
    fn prime_fd_to_handle(&self, fd: std::os::fd::BorrowedFd<'_>) -> Option<u32>;
    fn close_handle(&self, handle: u32) -> bool;
    fn add_framebuffer(&self, params: &FramebufferParams) -> Option<u32>;
    fn remove_framebuffer(&self, framebuffer_id: u32) -> bool;
    fn test_atomic(&self, _request: AtomicTestRequest<'_>) -> bool {
        false
    }
}

/// Uses the actual Smithay DRM reexport and accepts a Smithay DrmDeviceFd.
/// Construct only for a DRM file that does NOT share GEM handles with Mesa/GBM.
pub struct NativePrimeDevice<D: smithay::reexports::drm::control::Device> {
    device: D,
}
impl<D: smithay::reexports::drm::control::Device> NativePrimeDevice<D> {
    pub fn new_unshared(device: D) -> Self {
        Self { device }
    }
}
impl<D: smithay::reexports::drm::control::Device> PrimeFramebufferDevice for NativePrimeDevice<D> {
    fn prime_fd_to_handle(&self, fd: std::os::fd::BorrowedFd<'_>) -> Option<u32> {
        self.device.prime_fd_to_buffer(fd).ok().map(u32::from)
    }
    fn close_handle(&self, handle: u32) -> bool {
        from_u32(handle).is_some_and(|handle| self.device.close_buffer(handle).is_ok())
    }
    fn add_framebuffer(&self, params: &FramebufferParams) -> Option<u32> {
        let (modifiers, flags) = params.modifier_arguments();
        let add = |modifiers: &[u64; 4], flags| {
            drm_ffi::mode::add_fb2(
                self.device.as_fd(),
                params.width,
                params.height,
                params.format,
                &params.handles,
                &params.strides,
                &params.offsets,
                modifiers,
                flags,
            )
            .ok()
            .map(|fb| fb.fb_id)
        };
        // The same buffer may register without the modifier flag on an
        // older driver. Preserve the original declared metadata.
        add(&modifiers, flags).or_else(|| if flags != 0 { add(&[0; 4], 0) } else { None })
    }
    fn test_atomic(&self, request: AtomicTestRequest<'_>) -> bool {
        request.to_native().is_ok_and(|req| {
            self.device
                .atomic_commit(
                    smithay::reexports::drm::control::AtomicCommitFlags::TEST_ONLY,
                    req,
                )
                .is_ok()
        })
    }
    fn remove_framebuffer(&self, framebuffer_id: u32) -> bool {
        if framebuffer_id == 0 {
            return true;
        }
        // CLOSEFB leaves the last frame visible. drm-rs 0.14.1 only exposes
        // RMFB, which may switch off the plane; use the exact missing ioctl.
        native::close_framebuffer(self.device.as_fd(), framebuffer_id)
            || from_u32(framebuffer_id)
                .is_some_and(|handle| self.device.destroy_framebuffer(handle).is_ok())
    }
}

#[allow(unsafe_code)]
mod native {
    use std::{
        io,
        os::fd::{AsRawFd, BorrowedFd},
    };
    #[repr(C)]
    struct DrmModeCloseFb {
        fb_id: u32,
        pad: u32,
    }
    // Linux drm.h: DRM_IOWR(0xD0, struct drm_mode_closefb), available
    // from Linux 6.8. Kept narrowly scoped because drm-ffi has no wrapper.
    const CLOSEFB: libc::Ioctl = libc::_IOWR::<DrmModeCloseFb>(b'd' as u32, 0xd0);
    const _: () = assert!(std::mem::size_of::<DrmModeCloseFb>() == 8);
    pub fn close_framebuffer(fd: BorrowedFd<'_>, framebuffer_id: u32) -> bool {
        let mut request = DrmModeCloseFb {
            fb_id: framebuffer_id,
            pad: 0,
        };
        // SAFETY: the owned file is borrowed for the synchronous ioctl and
        // request has the exact Linux UAPI layout and zero reserved field.
        loop {
            if unsafe { libc::ioctl(fd.as_raw_fd(), CLOSEFB, &mut request) } == 0 {
                return true;
            }
            if !matches!(
                io::Error::last_os_error().raw_os_error(),
                Some(libc::EINTR | libc::EAGAIN)
            ) {
                return false;
            }
        }
    }
}
