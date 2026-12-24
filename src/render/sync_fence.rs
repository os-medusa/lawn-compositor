// SPDX-FileCopyrightText: 2018 The Chromium Authors
// SPDX-License-Identifier: BSD-3-Clause
// See LICENSE.chromium.
// Original upstream: chromium/src/ui/gfx/gpu_fence_handle.{h,cc}
// and chromium/src/ui/ozone/platform/drm/gpu/hardware_display_plane_manager_atomic.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Source-faithful Linux sync_file fence port.

use std::os::fd::{AsFd, AsRawFd, BorrowedFd, IntoRawFd, OwnedFd, RawFd};

// Bounded so a wedged client cannot stall the compositor.
const MERGE_FALLBACK_WAIT_MS: i32 = 100;

/// No underlying descriptor means nothing to wait for and counts as signalled.
#[derive(Debug, Default)]
pub struct SyncFence {
    fd: Option<OwnedFd>,
}

impl SyncFence {
    pub fn new(fd: OwnedFd) -> Self {
        Self { fd: Some(fd) }
    }

    pub fn is_valid(&self) -> bool {
        self.fd.is_some()
    }

    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.fd.as_ref().map(AsFd::as_fd)
    }

    pub fn get(&self) -> RawFd {
        self.fd.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }

    pub fn release(&mut self) -> RawFd {
        self.fd.take().map_or(-1, IntoRawFd::into_raw_fd)
    }

    pub fn reset(&mut self) {
        self.fd = None;
    }

    pub fn duplicate(&self) -> Self {
        // OwnedFd::try_clone uses a close-on-exec duplicate on Linux.
        Self {
            fd: self.fd.as_ref().and_then(|fd| fd.try_clone().ok()),
        }
    }

    pub fn is_signaled(&self) -> bool {
        self.wait(0)
    }

    pub fn signal_time_ns(&self) -> Option<i64> {
        native::signal_time_ns(self.fd.as_ref()?)
    }

    /// -1 waits forever. A bad or closed descriptor that polls as POLLNVAL
    /// is ready, mirroring Cutefish's policy not to stall the frame.
    pub fn wait(&self, timeout_ms: i32) -> bool {
        self.fd
            .as_ref()
            .is_none_or(|fd| native::wait(fd, timeout_ms))
    }

    /// Invalid inputs are skipped. The original uses the kernel merge ioctl
    /// and bounded wait fallback; a driver without merge support is not proof
    /// that hardware explicit-sync paths work.
    pub fn merge(fences: Vec<Self>) -> Self {
        let mut merged = Self::default();
        for mut fence in fences {
            if !fence.is_valid() {
                continue;
            }
            if !merged.is_valid() {
                merged = fence;
                continue;
            }
            if let Some(fd) = native::merge(
                merged.fd.as_ref().expect("valid merged fd"),
                fence.fd.as_ref().expect("valid next fd"),
            ) {
                merged = Self::new(fd);
            } else {
                // Same bounded fallback as the original.
                fence.wait(MERGE_FALLBACK_WAIT_MS);
            }
            fence.reset();
        }
        merged
    }
}

// Only the Linux syscall boundary requires unsafe. ioctl request numbers
// come from linux-raw-sys and the C layouts are the fixed Linux sync_file UAPI.
#[allow(unsafe_code)]
mod native {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    #[repr(C)]
    #[derive(Default)]
    struct SyncMergeData {
        name: [u8; 32],
        fd2: i32,
        fence: i32,
        flags: u32,
        pad: u32,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct SyncFenceInfo {
        obj_name: [u8; 32],
        driver_name: [u8; 32],
        status: i32,
        flags: u32,
        timestamp_ns: u64,
    }

    #[repr(C)]
    #[derive(Default)]
    struct SyncFileInfo {
        name: [u8; 32],
        status: i32,
        flags: u32,
        num_fences: u32,
        pad: u32,
        sync_fence_info: u64,
    }

    const _: () = assert!(std::mem::size_of::<SyncMergeData>() == 48);
    const _: () = assert!(std::mem::size_of::<SyncFenceInfo>() == 80);
    const _: () = assert!(std::mem::size_of::<SyncFileInfo>() == 56);

    pub fn wait(fd: &OwnedFd, timeout_ms: i32) -> bool {
        let mut entry = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            // SAFETY: entry is a valid writable pollfd; fd stays owned for the call.
            let result = unsafe { libc::poll(&mut entry, 1, timeout_ms) };
            if result < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return result > 0;
        }
    }

    pub fn signal_time_ns(fd: &OwnedFd) -> Option<i64> {
        let mut info = SyncFileInfo::default();
        // SAFETY: the ioctl receives the matching initialized 56-byte UAPI record.
        let result = unsafe {
            libc::ioctl(
                fd.as_raw_fd(),
                linux_raw_sys::ioctl::SYNC_IOC_FILE_INFO as _,
                &mut info,
            )
        };
        if result != 0 || info.status != 1 || info.num_fences == 0 {
            return None;
        }
        let count = info.num_fences as usize;
        let mut fences = Vec::new();
        fences.try_reserve_exact(count).ok()?;
        fences.resize(count, SyncFenceInfo::default());
        info.sync_fence_info = fences.as_mut_ptr() as usize as u64;
        // SAFETY: the pointer in info refers to count initialized writable
        // records, kept alive until the ioctl returns; the kernel reads the size
        // from num_fences. No concurrent mutation of the backing vector.
        let result = unsafe {
            libc::ioctl(
                fd.as_raw_fd(),
                linux_raw_sys::ioctl::SYNC_IOC_FILE_INFO as _,
                &mut info,
            )
        };
        if result != 0 || info.status != 1 {
            return None;
        }
        Some(
            fences
                .iter()
                .map(|fence| fence.timestamp_ns as i64)
                .fold(0, i64::max),
        )
    }

    pub fn merge(first: &OwnedFd, second: &OwnedFd) -> Option<OwnedFd> {
        let mut data = SyncMergeData {
            fd2: second.as_raw_fd(),
            fence: -1,
            ..Default::default()
        };
        data.name[..8].copy_from_slice(b"cutefish");
        // SAFETY: both descriptors are owned throughout the call, and the
        // initialized UAPI record has the kernel's exact size and layout.
        let result = unsafe {
            libc::ioctl(
                first.as_raw_fd(),
                linux_raw_sys::ioctl::SYNC_IOC_MERGE as _,
                &mut data,
            )
        };
        if result == 0 && data.fence >= 0 {
            // SAFETY: the successful ioctl transfers a fresh owned sync_file
            // descriptor to this process.
            Some(unsafe { OwnedFd::from_raw_fd(data.fence) })
        } else {
            None
        }
    }
}
