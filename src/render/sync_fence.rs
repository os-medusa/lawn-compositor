// SPDX-FileCopyrightText: 2018 The Chromium Authors
// SPDX-License-Identifier: BSD-3-Clause
// See LICENSE.chromium.
// Original upstream: chromium/src/ui/gfx/gpu_fence_handle.{h,cc}
// and chromium/src/ui/ozone/platform/drm/gpu/hardware_display_plane_manager_atomic.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Source-faithful Linux sync_file fence port.

use std::{
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd},
    sync::Arc,
    time::{Duration, Instant},
};

/// Signaled is positive completion evidence, not merely fd readability.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FenceStatus {
    Signaled,
    Pending,
    Failed,
}

/// The empty default explicitly denotes no outstanding access. A failed
/// export/unknown completion and an unmerged set are distinct from that marker.
/// The set owns every dependency until it has actually signaled.
#[derive(Debug, Default)]
pub struct SyncFence {
    fds: Vec<Arc<OwnedFd>>,
    uncertain: bool,
}

impl SyncFence {
    pub fn new(fd: OwnedFd) -> Self {
        Self {
            fds: vec![Arc::new(fd)],
            uncertain: false,
        }
    }

    /// No completion proof was obtained. It must not authorize a read or reuse.
    pub fn uncertain() -> Self {
        Self {
            fds: Vec::new(),
            uncertain: true,
        }
    }

    /// Compatibility with APIs accepting exactly one native sync_file fd.
    /// False is not synonymous with completion; consult status()/is_signaled().
    pub fn is_valid(&self) -> bool {
        self.fd().is_some()
    }

    pub fn is_empty(&self) -> bool {
        !self.uncertain && self.fds.is_empty()
    }

    /// Only export when one descriptor represents the entire dependency set.
    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        if !self.uncertain && self.fds.len() == 1 {
            Some(self.fds[0].as_fd())
        } else {
            None
        }
    }

    /// Legacy integer borrowed-fd accessor. No native fd is -1, not a proof
    /// of completion. Native clients must separately test is_signaled().
    pub fn get(&self) -> RawFd {
        self.fd().map_or(-1, |fd| fd.as_raw_fd())
    }

    /// For native APIs consuming ownership (e.g. EGL). Never hand out an fd
    /// that represents only one reader of a multi-reader completion.
    pub fn try_clone_fd(&self) -> io::Result<OwnedFd> {
        self.fd()
            .ok_or(io::ErrorKind::InvalidInput)?
            .try_clone_to_owned()
    }

    /// Explicit, fallible transfer. On failure the original dependencies remain.
    pub fn release(&mut self) -> io::Result<OwnedFd> {
        let fd = self.try_clone_fd()?;
        self.reset();
        Ok(fd)
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// A local duplicate must preserve the proof even if EMFILE/ENFILE
    /// prevents duplicating its descriptor. Sharing ownership is safe for
    /// borrowed kernel calls; consuming calls use try_clone_fd().
    pub fn duplicate(&self) -> Self {
        self.duplicate_with(|fd| fd.try_clone())
    }

    fn duplicate_with(&self, clone_fd: impl Fn(&OwnedFd) -> io::Result<OwnedFd>) -> Self {
        Self {
            fds: self
                .fds
                .iter()
                .map(|fd| clone_fd(fd).map(Arc::new).unwrap_or_else(|_| fd.clone()))
                .collect(),
            uncertain: self.uncertain,
        }
    }

    pub fn status(&self) -> FenceStatus {
        if self.uncertain {
            return FenceStatus::Failed;
        }
        let mut status = FenceStatus::Signaled;
        for fd in &self.fds {
            match native::wait(fd, 0) {
                FenceStatus::Failed => return FenceStatus::Failed,
                FenceStatus::Pending => status = FenceStatus::Pending,
                FenceStatus::Signaled => {}
            }
        }
        status
    }

    /// Consume positive completion evidence only on a private wait copy.
    /// The fence retained for native transfer or timestamps is unchanged.
    pub(crate) fn retire_signaled(&mut self) -> FenceStatus {
        self.fds.retain(|fd| {
            if self.uncertain {
                return true;
            }
            match native::wait(fd, 0) {
                FenceStatus::Signaled => false,
                FenceStatus::Pending => true,
                FenceStatus::Failed => {
                    self.uncertain = true;
                    true
                }
            }
        });
        if self.uncertain {
            FenceStatus::Failed
        } else if self.fds.is_empty() {
            FenceStatus::Signaled
        } else {
            FenceStatus::Pending
        }
    }

    pub fn is_signaled(&self) -> bool {
        self.status() == FenceStatus::Signaled
    }

    /// Stable dependencies for an external watcher which tracks completion
    /// separately from registration (including the readiness race).
    pub fn watch_fds(&self) -> impl Iterator<Item = BorrowedFd<'_>> {
        self.fds.iter().map(|fd| fd.as_fd())
    }

    /// For the compositor's one-shot completion watches. Failed fd readiness
    /// is never an event to rearm continuously.
    pub fn pending_fds(&self) -> impl Iterator<Item = BorrowedFd<'_>> {
        self.fds
            .iter()
            .filter(|fd| native::wait(fd, 0) == FenceStatus::Pending)
            .map(|fd| fd.as_fd())
    }

    pub fn signal_time_ns(&self) -> Option<i64> {
        if self.uncertain || self.fds.is_empty() {
            return None;
        }
        let mut latest = 0;
        for fd in &self.fds {
            latest = latest.max(native::signal_time_ns(fd)?);
        }
        Some(latest)
    }

    /// All dependencies must complete successfully. A bounded timeout is
    /// shared by the group, not multiplied by the number of reader fences.
    pub fn wait(&self, timeout_ms: i32) -> bool {
        if self.uncertain {
            return false;
        }
        let deadline =
            (timeout_ms >= 0).then(|| Instant::now() + Duration::from_millis(timeout_ms as u64));
        self.fds
            .iter()
            .all(|fd| native::wait(fd, remaining_ms(deadline)) == FenceStatus::Signaled)
    }

    /// Kernel merge is the fast path. If unsupported or it fails, keep all
    /// pending dependencies; no timeout, fd error or failed ioctl completes a read.
    pub fn merge(fences: Vec<Self>) -> Self {
        let mut merged = Self::default();
        for fence in fences {
            merged.uncertain |= fence.uncertain;
            for fd in fence.fds {
                if native::wait(&fd, 0) == FenceStatus::Signaled {
                    continue;
                }
                if let Some(first) = merged.fds.first_mut() {
                    if let Some(combined) = native::merge(first, &fd) {
                        *first = Arc::new(combined);
                        continue;
                    }
                }
                merged.fds.push(fd);
            }
        }
        merged
    }
}

fn remaining_ms(deadline: Option<Instant>) -> i32 {
    deadline.map_or(-1, |deadline| {
        let left = deadline.saturating_duration_since(Instant::now());
        // Round up: a nonzero sub-millisecond remainder still permits waiting.
        left.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32
    })
}

// Only the Linux syscall boundary requires unsafe. ioctl request numbers
// come from linux-raw-sys and the C layouts are the fixed Linux sync_file UAPI.
#[allow(unsafe_code)]
mod native {
    use super::{FenceStatus, remaining_ms};
    use std::{
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        time::{Duration, Instant},
    };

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

    pub fn wait(fd: &OwnedFd, timeout_ms: i32) -> FenceStatus {
        let deadline =
            (timeout_ms >= 0).then(|| Instant::now() + Duration::from_millis(timeout_ms as u64));
        let mut entry = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            entry.revents = 0;
            // SAFETY: entry is a valid writable pollfd; fd stays owned.
            let result = unsafe { libc::poll(&mut entry, 1, remaining_ms(deadline)) };
            if result < 0 {
                if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    if deadline.is_some_and(|d| Instant::now() >= d) {
                        return FenceStatus::Pending;
                    }
                    continue;
                }
                return FenceStatus::Failed;
            }
            if result == 0 {
                return FenceStatus::Pending;
            }
            if entry.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                return FenceStatus::Failed;
            }
            return if entry.revents & libc::POLLIN != 0 {
                // Linux sync_file poll reports readiness even if its
                // dma_fence completed with a negative status. Ask the native
                // object for a successful completion. Eventfds (timeline
                // notification) and private synthetic fixtures have no
                // sync_file ioctl and use strict poll readiness instead.
                let mut info = SyncFileInfo::default();
                let result = unsafe {
                    libc::ioctl(
                        fd.as_raw_fd(),
                        linux_raw_sys::ioctl::SYNC_IOC_FILE_INFO as _,
                        &mut info,
                    )
                };
                if result == 0 {
                    match info.status {
                        1 => FenceStatus::Signaled,
                        // Readable but active is inconsistent; avoid
                        // rearming an always-ready notification endlessly.
                        _ => FenceStatus::Failed,
                    }
                } else if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOTTY) {
                    FenceStatus::Signaled
                } else {
                    FenceStatus::Failed
                }
            } else {
                FenceStatus::Failed
            };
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::Write, os::unix::net::UnixStream};

    #[test]
    fn fd_exhaustion_retains_original_completion_identity() {
        let (reader, mut writer) = UnixStream::pair().unwrap();
        let fence = SyncFence::new(reader.into());
        let shared = fence.duplicate_with(|_| Err(io::Error::from_raw_os_error(libc::EMFILE)));
        assert_eq!(shared.get(), fence.get());
        assert_eq!(shared.status(), FenceStatus::Pending);
        drop(fence);
        writer.write_all(&[1]).unwrap();
        assert_eq!(shared.status(), FenceStatus::Signaled);
    }
}
