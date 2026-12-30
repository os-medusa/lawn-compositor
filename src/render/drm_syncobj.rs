// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Original syncobj timeline operations via the existing drm-ffi dependency.
//! The DRM file description is retained, without acquiring another DRM master.
use super::sync_fence::SyncFence;
use crate::compositor::buffer::TimelineId;
use rustix::event::{EventfdFlags, eventfd};
use std::{
    os::fd::{AsFd, OwnedFd},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_TIMELINE: AtomicU64 = AtomicU64::new(1);
pub fn new_timeline_id() -> TimelineId {
    loop {
        let old = NEXT_TIMELINE.load(Ordering::Relaxed);
        let next = old.checked_add(1).expect("syncobj identity exhaustion");
        if NEXT_TIMELINE
            .compare_exchange_weak(old, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            return TimelineId::new(old);
        }
    }
}

/// Failure to deliver a previously committed release. Neither case permits
/// storage reuse. Only Unconfirmed issued an ioctl against the release point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseFailure {
    NotIssued,
    Unconfirmed,
}

/// One imported timeline, shared by protocol resources, pending commits and
/// release points. The eventfd waits for signal even before materialization.
pub trait SyncobjTimeline {
    fn id(&self) -> TimelineId;
    fn signal_event_fd(&self, point: u64) -> Option<OwnedFd>;
    fn export_fence(&self, point: u64) -> SyncFence;
    /// Success means a completed use was signalled or its covering fence was
    /// installed, NOT that an installed fence has completed.
    fn signal(&self, point: u64, fence: &SyncFence) -> Result<(), ReleaseFailure>;
    /// Nonblocking positive completion proof; mere fence availability does not count.
    fn is_signaled(&self, point: u64) -> bool;
}
pub trait SyncobjDevice {
    fn supports_timeline_wait_signal(&self) -> bool;
    fn import_timeline(&self, fd: OwnedFd) -> Option<Rc<dyn SyncobjTimeline>>;
}

pub struct DrmSyncobjDevice {
    fd: Rc<dyn AsFd>,
}
impl DrmSyncobjDevice {
    pub fn new(fd: OwnedFd) -> Self {
        Self::from_shared_fd(Rc::new(fd))
    }
    /// Source native backend retains the exact seat file owner through all
    /// imported syncobj timelines, without creating another master file.
    pub fn from_shared_fd(fd: Rc<dyn AsFd>) -> Self {
        Self { fd }
    }
    pub fn create(&self) -> Option<Rc<DrmSyncobj>> {
        Some(Rc::new(DrmSyncobj {
            native: Handle::create(self.fd.clone())?,
            id: new_timeline_id(),
        }))
    }
    pub fn import(&self, fd: OwnedFd) -> Option<Rc<DrmSyncobj>> {
        let handle = drm_ffi::syncobj::fd_to_handle(self.fd.as_fd(), fd.as_fd(), false)
            .ok()?
            .handle;
        if handle == 0 {
            return None;
        }
        Some(Rc::new(DrmSyncobj {
            native: Handle {
                fd: self.fd.clone(),
                handle,
            },
            id: new_timeline_id(),
        }))
    }
}
impl SyncobjDevice for DrmSyncobjDevice {
    fn supports_timeline_wait_signal(&self) -> bool {
        let Some(timeline) = self.create() else {
            return false;
        };
        let Some(_wait) = timeline.signal_event_fd(1) else {
            return false;
        };
        timeline.signal(1, &SyncFence::default()).is_ok()
    }
    fn import_timeline(&self, fd: OwnedFd) -> Option<Rc<dyn SyncobjTimeline>> {
        self.import(fd).map(|t| t as Rc<dyn SyncobjTimeline>)
    }
}
struct Handle {
    fd: Rc<dyn AsFd>,
    handle: u32,
}
impl Handle {
    fn create(fd: Rc<dyn AsFd>) -> Option<Self> {
        let handle = drm_ffi::syncobj::create(fd.as_fd(), false).ok()?.handle;
        (handle != 0).then_some(Self { fd, handle })
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        let _ = drm_ffi::syncobj::destroy(self.fd.as_fd(), self.handle);
    }
}
pub struct DrmSyncobj {
    native: Handle,
    id: TimelineId,
}
impl DrmSyncobj {
    pub fn is_materialized(&self, point: u64) -> bool {
        drm_ffi::syncobj::timeline_wait(
            self.native.fd.as_fd(),
            &[self.native.handle],
            &[point],
            0,
            false,
            false,
            true,
        )
        .is_ok()
    }
}
impl SyncobjTimeline for DrmSyncobj {
    fn id(&self) -> TimelineId {
        self.id
    }
    fn signal_event_fd(&self, point: u64) -> Option<OwnedFd> {
        let event = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).ok()?;
        drm_ffi::syncobj::eventfd(
            self.native.fd.as_fd(),
            self.native.handle,
            point,
            event.as_fd(),
            false,
        )
        .ok()?;
        Some(event)
    }
    fn export_fence(&self, point: u64) -> SyncFence {
        let export = || {
            if !self.is_materialized(point) {
                return None;
            }
            let binary = Handle::create(self.native.fd.clone())?;
            drm_ffi::syncobj::transfer(
                binary.fd.as_fd(),
                self.native.handle,
                binary.handle,
                point,
                0,
            )
            .ok()?;
            let raw = drm_ffi::syncobj::handle_to_fd(binary.fd.as_fd(), binary.handle, true)
                .ok()?
                .fd;
            native::owned_export(raw).map(SyncFence::new)
        };
        export().unwrap_or_else(SyncFence::uncertain)
    }
    fn signal(&self, point: u64, fence: &SyncFence) -> Result<(), ReleaseFailure> {
        let Some(fd) = fence.fd() else {
            if !fence.is_signaled() {
                return Err(ReleaseFailure::NotIssued);
            }
            return drm_ffi::syncobj::timeline_signal(
                self.native.fd.as_fd(),
                &[self.native.handle],
                &[point],
            )
            .map(|_| ())
            .map_err(|_| ReleaseFailure::Unconfirmed);
        };
        // Private staging errors cannot affect the destination. Once a target
        // ioctl was issued its error alone is not a proof of non-delivery.
        let binary = Handle::create(self.native.fd.clone()).ok_or(ReleaseFailure::NotIssued)?;
        if !native::import_sync_file(binary.fd.as_fd(), binary.handle, fd) {
            return Err(ReleaseFailure::NotIssued);
        }
        drm_ffi::syncobj::transfer(
            binary.fd.as_fd(),
            binary.handle,
            self.native.handle,
            0,
            point,
        )
        .map(|_| ())
        .map_err(|_| ReleaseFailure::Unconfirmed)
    }
    fn is_signaled(&self, point: u64) -> bool {
        // Same absolute zero timeout as is_materialized(), but *without*
        // WAIT_AVAILABLE. A pending fence is not a signalled release.
        drm_ffi::syncobj::timeline_wait(
            self.native.fd.as_fd(),
            &[self.native.handle],
            &[point],
            0,
            false,
            false,
            false,
        )
        .is_ok()
    }
}
#[allow(unsafe_code)]
mod native {
    use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
    pub fn owned_export(fd: RawFd) -> Option<OwnedFd> {
        // SAFETY: a successful DRM handle-to-fd export transfers exactly one new descriptor.
        (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
    }
    pub fn import_sync_file(drm: BorrowedFd<'_>, handle: u32, sync_file: BorrowedFd<'_>) -> bool {
        // drm-ffi's fd_to_handle takes handle=0, while the kernel requires an
        // existing binary handle for IMPORT_SYNC_FILE. Use the same UAPI struct.
        let mut arg = drm_ffi::drm_syncobj_handle {
            handle,
            flags: drm_ffi::DRM_SYNCOBJ_FD_TO_HANDLE_FLAGS_IMPORT_SYNC_FILE,
            fd: sync_file.as_raw_fd(),
            pad: 0,
            point: 0,
        };
        const REQUEST: libc::Ioctl = libc::_IOWR::<drm_ffi::drm_syncobj_handle>(b'd' as u32, 0xc2);
        // SAFETY: both descriptors, handle and the exact initialized UAPI struct are live.
        unsafe { libc::ioctl(drm.as_raw_fd(), REQUEST, &mut arg) == 0 }
    }
}
