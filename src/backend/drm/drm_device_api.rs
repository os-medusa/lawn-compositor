// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/common/drm_wrapper.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original atomic property collection. Convert to the tested drm-rs builder
//! used by Smithay for native requests without a page-flip user-data token.
use super::dumb_buffer::{DumbBufferStorage, allocate_native, allocate_native_mapped};
use super::gbm_import::{NativeSharedGbm, SharedGbmDevice};
use crate::render::{
    output_scheduler::{Time, monotonic_now},
    sync_fence::SyncFence,
};
use lawn_toolkit::base::geometry::{Point, Size};
use smithay::reexports::drm::control::{atomic::AtomicModeReq, from_u32};
use std::{cell::Cell, io, num::NonZeroU32};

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
    flags: u32,
}
impl<'a> AtomicTestRequest<'a> {
    pub(super) fn new(request: &'a AtomicRequest) -> Self {
        Self {
            request,
            flags: drm_ffi::DRM_MODE_ATOMIC_TEST_ONLY,
        }
    }
    pub(super) fn with_modeset(request: &'a AtomicRequest) -> Self {
        Self {
            request,
            flags: drm_ffi::DRM_MODE_ATOMIC_TEST_ONLY | drm_ffi::DRM_MODE_ATOMIC_ALLOW_MODESET,
        }
    }
    pub(super) fn with_flags(request: &'a AtomicRequest, flags: u32) -> Self {
        Self {
            request,
            flags: (flags & !drm_ffi::DRM_MODE_PAGE_FLIP_EVENT)
                | drm_ffi::DRM_MODE_ATOMIC_TEST_ONLY,
        }
    }
    pub fn flags(&self) -> u32 {
        self.flags
    }
    pub fn allows_modeset(&self) -> bool {
        self.flags & drm_ffi::DRM_MODE_ATOMIC_ALLOW_MODESET != 0
    }
    pub fn properties(&self) -> &[AtomicProperty] {
        &self.request.properties
    }
    fn to_native(&self) -> io::Result<AtomicModeReq> {
        self.request.to_native()
    }
}

/// Real commit with an integer completion token and a requested output
/// fence. A kernel pointer is deliberately not stored in this request.
pub struct AtomicCommitRequest<'a> {
    request: &'a AtomicRequest,
    flags: u32,
    event_token: u64,
    out_fence: Option<(u32, u32)>,
    clock: &'a dyn Fn() -> Time,
}

/// Acceptance of one real ioctl, not evidence of presentation.
pub struct AtomicCommitReceipt {
    pub fence: SyncFence,
    pub(super) issued_at: Time,
}
impl<'a> AtomicCommitRequest<'a> {
    pub(super) fn new(
        request: &'a AtomicRequest,
        flags: u32,
        event_token: u64,
        out_fence: Option<(u32, u32)>,
    ) -> Self {
        Self {
            request,
            flags,
            event_token,
            out_fence,
            clock: &monotonic_now,
        }
    }
    pub(super) fn with_clock(mut self, clock: &'a dyn Fn() -> Time) -> Self {
        self.clock = clock;
        self
    }
    /// Sample immediately before one real attempt, not during TEST_ONLY,
    /// request construction, or after the driver returns.
    pub fn issue<E>(
        &self,
        attempt: impl FnOnce() -> Result<(), E>,
    ) -> Result<AtomicCommitReceipt, E> {
        let issued_at = (self.clock)();
        attempt().map(|()| AtomicCommitReceipt {
            issued_at,
            fence: SyncFence::default(),
        })
    }
    pub fn properties(&self) -> &[AtomicProperty] {
        &self.request.properties
    }
    pub fn flags(&self) -> u32 {
        self.flags
    }
    pub fn event_token(&self) -> u64 {
        self.event_token
    }
    pub fn out_fence_property(&self) -> Option<(u32, u32)> {
        self.out_fence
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

/// The original DRM device contract. Shared GBM exposes its importer,
/// and never closes Mesa-owned GEM handles through PRIME.
pub trait DrmFramebufferDevice {
    /// Source device invalidation after confirmed physical removal.
    fn invalidate(&self) {}
    fn shared_gbm(&self) -> Option<&dyn SharedGbmDevice> {
        None
    }
    fn export_crtc_framebuffer(
        &self,
        _crtc: u32,
    ) -> Option<crate::render::dmabuf::DmaBufAttributes> {
        None
    }
    fn prime_fd_to_handle(&self, fd: std::os::fd::BorrowedFd<'_>) -> Option<u32>;
    fn close_handle(&self, handle: u32) -> bool;
    fn add_framebuffer(&self, params: &FramebufferParams) -> Option<u32>;
    fn remove_framebuffer(&self, framebuffer_id: u32) -> bool;
    fn test_atomic(&self, _request: AtomicTestRequest<'_>) -> bool {
        false
    }
    /// Only an accepted real attempt returns a receipt; its fence may be absent.
    fn commit_atomic(&self, _request: AtomicCommitRequest<'_>) -> Option<AtomicCommitReceipt> {
        None
    }
    fn create_property_blob(&self, _data: &mut [u8]) -> Option<u32> {
        None
    }
    fn destroy_property_blob(&self, _id: u32) {}
    fn create_dumb_buffer(&self, _size: Size) -> Option<Box<dyn DumbBufferStorage>> {
        None
    }
}

/// The cursor subset of the source DrmDeviceApi. Native storage and
/// cursor2/legacy fallback remain with the same actual device owner.
pub trait DrmCursorDevice {
    fn max_cursor_size(&self) -> Size;
    fn cursor_waits_for_flips(&self) -> bool;
    fn create_cursor_buffer(&self, size: Size) -> Option<Box<dyn DumbBufferStorage>>;
    fn set_cursor(&self, crtc_id: u32, handle: u32, size: Size, hotspot: Point) -> bool;
    fn move_cursor(&self, crtc_id: u32, position: Point) -> bool;
}
struct CursorCapabilities {
    size: Size,
    waits_for_flips: bool,
    has_cursor2: Cell<bool>,
}
impl CursorCapabilities {
    fn query(device: &impl smithay::reexports::drm::control::Device) -> Self {
        use smithay::reexports::drm::DriverCapability;
        let width = device
            .get_driver_capability(DriverCapability::CursorWidth)
            .unwrap_or(64)
            .min(256) as i32;
        let height = device
            .get_driver_capability(DriverCapability::CursorHeight)
            .unwrap_or(64)
            .min(256) as i32;
        let waits_for_flips = device
            .get_driver()
            .is_ok_and(|driver| driver.name() == "nvidia-drm");
        Self {
            size: Size::new(width, height),
            waits_for_flips,
            has_cursor2: Cell::new(true),
        }
    }
    fn set_with_fallback(
        &self,
        mut cursor2: impl FnMut() -> io::Result<()>,
        legacy: impl FnOnce() -> io::Result<()>,
    ) -> bool {
        if self.has_cursor2.get() {
            match cursor2() {
                Ok(()) => return true,
                Err(error)
                    if matches!(
                        error.raw_os_error(),
                        Some(libc::EINVAL) | Some(libc::ENOSYS)
                    ) =>
                {
                    self.has_cursor2.set(false)
                }
                Err(_) => return false,
            }
        }
        legacy().is_ok()
    }
}

/// Uses the actual Smithay DRM reexport and accepts a Smithay DrmDeviceFd.
/// Construct for either the unshared file or the original renderer-shared GBM device.
pub struct NativeDrmDevice<D: smithay::reexports::drm::control::Device> {
    device: D,
    shared_gbm: Option<Box<dyn SharedGbmDevice>>,
    cursor: CursorCapabilities,
    valid: Cell<bool>,
}
impl<D: smithay::reexports::drm::control::Device> NativeDrmDevice<D> {
    pub fn new_unshared(device: D) -> Self {
        let cursor = CursorCapabilities::query(&device);
        Self {
            device,
            shared_gbm: None,
            cursor,
            valid: Cell::new(true),
        }
    }
}
impl<D: smithay::reexports::drm::control::Device + Clone + 'static>
    NativeDrmDevice<smithay::reexports::gbm::Device<D>>
{
    /// Both operations use the same GBM/DRM file owner. The clone retains
    /// the same native GBM device, rather than opening or duplicating a file.
    pub fn new_shared_gbm(device: smithay::reexports::gbm::Device<D>) -> Self {
        let shared_gbm =
            Some(Box::new(NativeSharedGbm::new(device.clone())) as Box<dyn SharedGbmDevice>);
        let cursor = CursorCapabilities::query(&device);
        Self {
            device,
            shared_gbm,
            cursor,
            valid: Cell::new(true),
        }
    }
}
#[allow(deprecated)] // Source uses legacy cursor2 and cursor ioctls, not an atomic plane redesign.
impl<D: smithay::reexports::drm::control::Device> DrmCursorDevice for NativeDrmDevice<D> {
    fn max_cursor_size(&self) -> Size {
        self.cursor.size
    }
    fn cursor_waits_for_flips(&self) -> bool {
        self.cursor.waits_for_flips
    }
    fn create_cursor_buffer(&self, size: Size) -> Option<Box<dyn DumbBufferStorage>> {
        if !self.valid.get() {
            return None;
        }
        allocate_native_mapped(self.device.as_fd(), size)
    }
    fn set_cursor(&self, crtc_id: u32, handle: u32, size: Size, hotspot: Point) -> bool {
        if !self.valid.get() {
            return false;
        }
        self.cursor.set_with_fallback(
            || {
                drm_ffi::mode::set_cursor2(
                    self.device.as_fd(),
                    crtc_id,
                    handle,
                    size.width as u32,
                    size.height as u32,
                    hotspot.x,
                    hotspot.y,
                )
                .map(|_| ())
            },
            || {
                drm_ffi::mode::set_cursor(
                    self.device.as_fd(),
                    crtc_id,
                    handle,
                    size.width as u32,
                    size.height as u32,
                )
                .map(|_| ())
            },
        )
    }
    fn move_cursor(&self, crtc_id: u32, position: Point) -> bool {
        if !self.valid.get() {
            return false;
        }
        drm_ffi::mode::move_cursor(self.device.as_fd(), crtc_id, position.x, position.y).is_ok()
    }
}
impl<D: smithay::reexports::drm::control::Device> DrmFramebufferDevice for NativeDrmDevice<D> {
    fn invalidate(&self) {
        self.valid.set(false);
    }
    fn shared_gbm(&self) -> Option<&dyn SharedGbmDevice> {
        if !self.valid.get() {
            return None;
        }
        self.shared_gbm.as_deref()
    }
    fn export_crtc_framebuffer(
        &self,
        crtc: u32,
    ) -> Option<crate::render::dmabuf::DmaBufAttributes> {
        if !self.valid.get() {
            return None;
        }
        let crtc = drm_ffi::mode::get_crtc(self.device.as_fd(), crtc).ok()?;
        if crtc.fb_id == 0 {
            return None;
        }
        let framebuffer = drm_ffi::mode::get_framebuffer2(self.device.as_fd(), crtc.fb_id).ok()?;
        super::crtc_framebuffer::export_framebuffer2(
            framebuffer,
            |handle| {
                self.device
                    .buffer_to_prime_fd(from_u32(handle)?, drm_ffi::DRM_CLOEXEC)
                    .ok()
            },
            |handle| {
                // GETFB2 created these handles; close even for shared GBM.
                let _ = drm_ffi::gem::close(self.device.as_fd(), handle);
            },
        )
    }
    fn prime_fd_to_handle(&self, fd: std::os::fd::BorrowedFd<'_>) -> Option<u32> {
        if !self.valid.get() || self.shared_gbm.is_some() {
            return None;
        }
        self.device.prime_fd_to_buffer(fd).ok().map(u32::from)
    }
    fn close_handle(&self, handle: u32) -> bool {
        if !self.valid.get() {
            return true;
        }
        if self.shared_gbm.is_some() {
            return false;
        }
        from_u32(handle).is_some_and(|handle| self.device.close_buffer(handle).is_ok())
    }
    fn add_framebuffer(&self, params: &FramebufferParams) -> Option<u32> {
        if !self.valid.get() {
            return None;
        }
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
        if !self.valid.get() {
            return false;
        }
        use smithay::reexports::drm::control::AtomicCommitFlags as Flags;
        let flags = Flags::from_bits_retain(request.flags());
        request
            .to_native()
            .is_ok_and(|req| self.device.atomic_commit(flags, req).is_ok())
    }
    fn commit_atomic(&self, request: AtomicCommitRequest<'_>) -> Option<AtomicCommitReceipt> {
        if !self.valid.get() {
            return None;
        }
        native::commit_atomic(&self.device, request)
    }
    fn create_property_blob(&self, data: &mut [u8]) -> Option<u32> {
        if !self.valid.get() {
            return None;
        }
        drm_ffi::mode::create_property_blob(self.device.as_fd(), data)
            .ok()
            .map(|blob| blob.blob_id)
            .filter(|id| *id != 0)
    }
    fn destroy_property_blob(&self, id: u32) {
        if !self.valid.get() {
            return;
        }
        let _ = self.device.destroy_property_blob(u64::from(id));
    }
    fn create_dumb_buffer(&self, size: Size) -> Option<Box<dyn DumbBufferStorage>> {
        if !self.valid.get() {
            return None;
        }
        allocate_native(self.device.as_fd(), size)
    }
    fn remove_framebuffer(&self, framebuffer_id: u32) -> bool {
        if !self.valid.get() || framebuffer_id == 0 {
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
    use super::{AtomicCommitReceipt, AtomicCommitRequest, AtomicRequest, SyncFence};
    use smithay::reexports::drm::control::{AtomicCommitFlags, Device};
    use std::{
        collections::BTreeMap,
        os::fd::{FromRawFd, OwnedFd},
    };
    use std::{
        io,
        os::fd::{AsRawFd, BorrowedFd},
    };

    // The pinned drm-rs/ffi builder handles tokenless requests. Only the
    // original explicit page-flip token requires the missing UAPI entry.
    const ATOMIC: libc::Ioctl = libc::_IOWR::<drm_ffi::drm_mode_atomic>(b'd' as u32, 0xbc);
    const _: () = assert!(std::mem::size_of::<drm_ffi::drm_mode_atomic>() == 56);

    #[derive(Debug, PartialEq, Eq)]
    struct Arrays {
        objects: Vec<u32>,
        counts: Vec<u32>,
        properties: Vec<u32>,
        values: Vec<u64>,
    }
    fn arrays(request: &AtomicRequest) -> Option<Arrays> {
        let mut objects: BTreeMap<u32, BTreeMap<u32, u64>> = BTreeMap::new();
        for p in &request.properties {
            if p.object_id == 0 || p.property_id == 0 {
                return None;
            }
            objects
                .entry(p.object_id)
                .or_default()
                .insert(p.property_id, p.value);
        }
        let mut result = Arrays {
            objects: Vec::new(),
            counts: Vec::new(),
            properties: Vec::new(),
            values: Vec::new(),
        };
        for (object, props) in objects {
            result.objects.push(object);
            result.counts.push(u32::try_from(props.len()).ok()?);
            for (id, value) in props {
                result.properties.push(id);
                result.values.push(value);
            }
        }
        Some(result)
    }
    fn commit_with_token(
        device: &impl Device,
        request: &AtomicRequest,
        commit: &AtomicCommitRequest<'_>,
    ) -> Option<AtomicCommitReceipt> {
        let data = arrays(request)?;
        let count = u32::try_from(data.objects.len()).ok()?;
        let mut raw = drm_ffi::drm_mode_atomic {
            flags: commit.flags,
            count_objs: count,
            objs_ptr: data.objects.as_ptr() as u64,
            count_props_ptr: data.counts.as_ptr() as u64,
            props_ptr: data.properties.as_ptr() as u64,
            prop_values_ptr: data.values.as_ptr() as u64,
            user_data: commit.event_token,
            ..Default::default()
        };
        issue_token_ioctl(commit, || {
            // SAFETY: exact kernel ABI struct and bounded arrays remain
            // live throughout the synchronous ioctl. The integer token is
            // never a Rust reference and is returned verbatim in the event.
            if unsafe { libc::ioctl(device.as_fd().as_raw_fd(), ATOMIC, &mut raw) } == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        })
    }
    fn issue_token_ioctl(
        commit: &AtomicCommitRequest<'_>,
        mut ioctl: impl FnMut() -> io::Result<()>,
    ) -> Option<AtomicCommitReceipt> {
        loop {
            match commit.issue(&mut ioctl) {
                Ok(accepted) => return Some(accepted),
                Err(err) if matches!(err.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) => (),
                Err(_) => return None,
            }
        }
    }

    pub(super) fn commit_atomic(
        device: &impl Device,
        request: AtomicCommitRequest<'_>,
    ) -> Option<AtomicCommitReceipt> {
        let mut props = request.request.clone();
        let mut out_fd: i32 = -1;
        if let Some((object, property)) = request.out_fence {
            // Only this synchronous invocation owns the OUT_FENCE_PTR,
            // and the kernel writes the fd before ioctl returns even for
            // a non-blocking flip. No pointer escapes in the public request.
            props.add(object, property, (&mut out_fd as *mut i32) as u64);
        }
        let accepted = if request.event_token == 0 {
            props.to_native().ok().and_then(|native| {
                let flags = AtomicCommitFlags::from_bits_retain(request.flags);
                request.issue(|| device.atomic_commit(flags, native)).ok()
            })
        } else {
            commit_with_token(device, &props, &request)
        };
        // SAFETY: DRM OUT_FENCE_PTR transfers ownership of the fd it writes,
        // initialized to -1. On failure it is still dropped if one was returned.
        let fence = if out_fd >= 0 {
            SyncFence::new(unsafe { OwnedFd::from_raw_fd(out_fd) })
        } else {
            SyncFence::default()
        };
        accepted.map(|mut receipt| {
            receipt.fence = fence;
            receipt
        })
    }

    #[test]
    fn token_ioctl_dates_only_the_accepted_attempt() {
        let props = AtomicRequest::default();
        let now = std::cell::Cell::new(1_000);
        let clock = || now.get();
        let request = AtomicCommitRequest::new(&props, 0, 42, None).with_clock(&clock);
        let mut replies = [Some(libc::EINTR), Some(libc::EAGAIN), None].into_iter();
        let receipt = issue_token_ioctl(&request, || {
            now.set(now.get() + 1_000);
            match replies.next().unwrap() {
                Some(error) => Err(io::Error::from_raw_os_error(error)),
                None => Ok(()),
            }
        });
        assert_eq!(receipt.map(|r| r.issued_at), Some(3_000)); // neither the first attempt nor return time
        assert!(
            issue_token_ioctl(&request, || Err(io::Error::from_raw_os_error(libc::EINVAL)))
                .is_none()
        );
    }

    #[test]
    fn token_request_arrays_sort_deduplicate_and_keep_counts() {
        let mut req = AtomicRequest::default();
        req.add(9, 15, 10);
        req.add(2, 7, 1);
        req.add(9, 14, 20);
        req.add(9, 15, 30);
        assert_eq!(
            arrays(&req),
            Some(Arrays {
                objects: vec![2, 9],
                counts: vec![1, 2],
                properties: vec![7, 14, 15],
                values: vec![1, 20, 30]
            })
        );
    }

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

#[cfg(test)]
mod cursor_capability_tests {
    use super::*;
    #[test]
    fn source_cursor2_fallback_is_sticky_only_for_einval_or_enosys() {
        for errno in [libc::EINVAL, libc::ENOSYS] {
            let cap = CursorCapabilities {
                size: Size::new(64, 64),
                waits_for_flips: false,
                has_cursor2: Cell::new(true),
            };
            let legacy = Cell::new(0);
            assert!(cap.set_with_fallback(
                || Err(io::Error::from_raw_os_error(errno)),
                || {
                    legacy.set(legacy.get() + 1);
                    Ok(())
                }
            ));
            assert!(cap.set_with_fallback(
                || panic!("cursor2 should be disabled"),
                || {
                    legacy.set(legacy.get() + 1);
                    Ok(())
                }
            ));
            assert_eq!(legacy.get(), 2);
        }
        let cap = CursorCapabilities {
            size: Size::new(64, 64),
            waits_for_flips: false,
            has_cursor2: Cell::new(true),
        };
        assert!(!cap.set_with_fallback(
            || Err(io::Error::from_raw_os_error(libc::EBUSY)),
            || panic!("other errors never fall back")
        ));
        assert!(cap.set_with_fallback(|| Ok(()), || panic!("native success no fallback")));
    }
}
