// Copyright 2026 Medusa OS contributors
// SPDX-License-Identifier: BSD-3-Clause
//! Strict Linux dma-buf / Vulkan binary SYNC_FD interoperability.
//!
//! Do not treat an unavailable, invalid or unexportable fence as successful
//! work. Vulkan imports consume only a duplicate on success. Export consumes
//! the binary semaphore payload (not the VkSemaphore object); timeline syncobj
//! points remain owned by the compositor's existing DRM timeline implementation.
//! Command batches retain these objects and all images until positive GPU proof.
#![allow(unsafe_code)]
#![forbid(unsafe_op_in_unsafe_fn)]

use super::{
    dmabuf::DmaBufAttributes,
    sync_fence::{FenceStatus, SyncFence},
    vulkan_device::VulkanDevice,
    vulkan_dmabuf::{InteropError, checked_native_vk},
};
use ash::vk;
use std::{
    cell::Cell,
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd},
    rc::Rc,
};

type Result<T> = std::result::Result<T, InteropError>;
const SYNC_FD: vk::ExternalSemaphoreHandleTypeFlags = vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD;

/// Query the exact binary SYNC_FD payload capability, not OPAQUE_FD or a
/// timeline counter. Drivers may expose external-memory FD without SYNC_FD.
pub fn check_sync_fd(device: &VulkanDevice) -> Result<()> {
    if device.is_poisoned() {
        return Err(InteropError::Poisoned);
    }
    if !device.extension_enabled(ash::khr::external_semaphore_fd::NAME) {
        return Err(InteropError::Unsupported(
            "external semaphore fd extension not enabled",
        ));
    }
    let info = vk::PhysicalDeviceExternalSemaphoreInfo::default().handle_type(SYNC_FD);
    let mut props = vk::ExternalSemaphoreProperties::default();
    // SAFETY: live device physical handle belongs to the instance; query only.
    unsafe {
        device
            .instance()
            .get_physical_device_external_semaphore_properties(
                device.physical_handle(),
                &info,
                &mut props,
            );
    }
    if !props.compatible_handle_types.contains(SYNC_FD)
        || !props.external_semaphore_features.contains(
            vk::ExternalSemaphoreFeatureFlags::IMPORTABLE
                | vk::ExternalSemaphoreFeatureFlags::EXPORTABLE,
        )
    {
        return Err(InteropError::Unsupported(
            "binary SYNC_FD import/export unsupported",
        ));
    }
    Ok(())
}

/// Linux reservation usage. READ waits writers and inserts a reader fence;
/// WRITE conflicts with every reader/writer. Vulkan FOREIGN exclusive queue
/// ownership may mutate layout/metadata even when logically sampling pixels:
/// native exclusive interop must acquire and attach WRITE, plus exclude other
/// per-storage foreign/scanout claims during the non-atomic handoff. READ is
/// only suitable for an independently proven shared-reader path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReservationAccess {
    Read,
    Write,
}
impl ReservationAccess {
    const fn flags(self) -> u32 {
        match self {
            Self::Read => 1,
            Self::Write => 2,
        }
    }
}

#[repr(C)]
struct DmaBufSyncFile {
    flags: u32,
    fd: i32,
}
const _: () = assert!(std::mem::size_of::<DmaBufSyncFile>() == 8);
const EXPORT_SYNC_FILE: libc::Ioctl = libc::_IOWR::<DmaBufSyncFile>(b'b' as u32, 2);
const IMPORT_SYNC_FILE: libc::Ioctl = libc::_IOW::<DmaBufSyncFile>(b'b' as u32, 3);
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
const _: () = assert!(std::mem::size_of::<SyncFileInfo>() == 56);

fn ioctl(fd: BorrowedFd<'_>, op: libc::Ioctl, arg: &mut DmaBufSyncFile) -> io::Result<()> {
    loop {
        // SAFETY: borrowed descriptor and exact UAPI fixed-size struct, live for call.
        if unsafe { libc::ioctl(fd.as_raw_fd(), op, &mut *arg) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}
/// Strictly prove a descriptor is a Linux sync_file. The compositor also
/// uses eventfds for native timeline wait notifications and private tests;
/// neither may be imported into Vulkan as a SYNC_FD payload.
fn native_sync_status(fd: BorrowedFd<'_>) -> io::Result<FenceStatus> {
    let mut info = SyncFileInfo::default();
    loop {
        // SAFETY: query header only (num_fences=0), exact UAPI layout.
        let rc = unsafe {
            libc::ioctl(
                fd.as_raw_fd(),
                linux_raw_sys::ioctl::SYNC_IOC_FILE_INFO as _,
                &mut info,
            )
        };
        if rc == 0 {
            return Ok(match info.status {
                0 => FenceStatus::Pending,
                1 => FenceStatus::Signaled,
                _ => FenceStatus::Failed,
            });
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}
fn owned_sync_fd(raw: i32) -> Result<OwnedFd> {
    if raw < 0 {
        return Err(InteropError::Invalid("missing sync_file descriptor"));
    }
    // SAFETY: caller provides fresh descriptor from successful kernel/Vulkan export.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let flags = rustix::io::fcntl_getfd(&fd).map_err(io::Error::from)?;
    if !flags.contains(rustix::io::FdFlags::CLOEXEC) {
        rustix::io::fcntl_setfd(&fd, flags | rustix::io::FdFlags::CLOEXEC)
            .map_err(io::Error::from)?;
    }
    if native_sync_status(fd.as_fd())? == FenceStatus::Failed {
        return Err(InteropError::Invalid("failed sync_file"));
    }
    Ok(fd)
}

/// Snapshot ALL external reservation dependencies. This deliberately differs
/// from the older EGL implicit_fences() filter_map path: one failed ioctl
/// means no complete external access proof. Do not substitute an empty fence.
/// The caller holds the corresponding per-commit Wayland buffer/storage claim
/// throughout export → submit → completion attachment and must use WRITE for
/// exclusive FOREIGN acquisition, even for logical texture sampling. The kernel's sync_file
/// export/submit/import sequence is not atomic against external consumers.
pub fn reservation_dependencies(
    attrs: &DmaBufAttributes,
    access: ReservationAccess,
) -> Result<SyncFence> {
    if attrs.plane_count() == 0 {
        return Err(InteropError::Invalid("DMA-BUF has no planes"));
    }
    collect_dependencies(attrs.planes().map(|plane| plane.fd), |fd| {
        export_reservation(fd, access)
    })
}

fn export_reservation(fd: BorrowedFd<'_>, access: ReservationAccess) -> Result<SyncFence> {
    let mut args = DmaBufSyncFile {
        flags: access.flags(),
        fd: -1,
    };
    ioctl(fd, EXPORT_SYNC_FILE, &mut args)?;
    Ok(SyncFence::new(owned_sync_fd(args.fd)?))
}

/// Native startup qualification on a freshly allocated, unpublished
/// compositor-owned output image only. Exercise both actual Linux DMA-BUF
/// reservation ioctls with its genuine already-signaled WRITE dependency.
/// This proves kernel bridge support, not image contents or a Vulkan
/// submission. Never use this helper on a client's buffer, a live scanout
/// slot or an allocation with any outstanding access.
pub(crate) fn preflight_owned_reservation(attrs: &DmaBufAttributes) -> Result<()> {
    if attrs.plane_count() == 0 {
        return Err(InteropError::Invalid("DMA-BUF has no planes"));
    }
    for plane in attrs.planes() {
        let proof = export_reservation(plane.fd, ReservationAccess::Write)?;
        let fd = proof
            .fd()
            .ok_or(InteropError::Invalid("missing native reservation proof"))?;
        if native_sync_status(fd)? != FenceStatus::Signaled {
            return Err(InteropError::Invalid(
                "new output allocation has outstanding reservation access",
            ));
        }
        let mut args = DmaBufSyncFile {
            flags: ReservationAccess::Write.flags(),
            fd: fd.as_raw_fd(),
        };
        // Import the same positively completed native reservation. The
        // probe owns this fresh allocation and introduces no GPU access.
        ioctl(plane.fd, IMPORT_SYNC_FILE, &mut args)?;
    }
    Ok(())
}

/// Validate the actual FD kind before passing it to Vulkan's external-memory
/// property query. Regular files may satisfy lseek/size yet are not dma-bufs.
/// On kernels without a working export_sync_file ioctl this experimental
/// native import path is deliberately unavailable (retain the GLES path).
pub(super) fn validate_dma_buf_fd(fd: BorrowedFd<'_>) -> Result<()> {
    let _ = export_reservation(fd, ReservationAccess::Read)?;
    Ok(())
}

fn collect_dependencies<'a>(
    fds: impl Iterator<Item = BorrowedFd<'a>>,
    mut export: impl FnMut(BorrowedFd<'a>) -> Result<SyncFence>,
) -> Result<SyncFence> {
    let mut fences = Vec::new();
    for fd in fds {
        fences.push(export(fd)?);
    }
    if fences.is_empty() {
        return Err(InteropError::Invalid("DMA-BUF has no planes"));
    }
    let merged = SyncFence::merge(fences);
    if merged.status() == FenceStatus::Failed {
        return Err(InteropError::Invalid("failed reservation dependency"));
    }
    Ok(merged)
}

/// Insert the completed/submitted GPU proof in every reservation object for
/// later implicit consumers, including EGL or KMS without explicit IN_FENCE.
/// Does not consume the supplied proof fd. If any ioctl fails the caller must
/// retain all claims and prove actual completion before returning storage;
/// partial attachment never authorizes an early release. Exclusive FOREIGN
/// ownership must publish WRITE conflicts even if the shader only sampled.
pub fn attach_reservation_completion(
    attrs: &DmaBufAttributes,
    access: ReservationAccess,
    proof: &ExportedCompletion,
) -> Result<()> {
    if attrs.plane_count() == 0 {
        return Err(InteropError::Invalid("DMA-BUF has no planes"));
    }
    let Some(fence) = proof.fence() else {
        return Ok(());
    };
    if fence.status() == FenceStatus::Failed {
        return Err(InteropError::Invalid("failed GPU fence"));
    }
    let fd = fence
        .fd()
        .ok_or(InteropError::Invalid("GPU completion is not one sync_file"))?;
    match native_sync_status(fd)? {
        FenceStatus::Signaled => return Ok(()),
        FenceStatus::Failed => return Err(InteropError::Invalid("failed GPU fence")),
        FenceStatus::Pending => {}
    }
    for plane in attrs.planes() {
        let mut args = DmaBufSyncFile {
            flags: access.flags(),
            fd: fd.as_raw_fd(),
        };
        ioctl(plane.fd, IMPORT_SYNC_FILE, &mut args)?;
    }
    Ok(())
}

/// A binary semaphore object stays alive through a real command batch.
/// Neither wrapper owns the caller's Vulkan queue or performs a submit.
struct BinarySemaphore {
    device: Rc<VulkanDevice>,
    raw: vk::Semaphore,
}
impl Drop for BinarySemaphore {
    fn drop(&mut self) {
        // SAFETY: a command recorder using the raw semaphore must retain its
        // owner until the queue operations have positively completed.
        unsafe {
            self.device.device().destroy_semaphore(self.raw, None);
        }
    }
}
/// One temporary binary wait. Queue ownership/acquire barriers still belong
/// to the caller; semaphore import cannot make external pixels valid alone.
pub struct AcquireSemaphore(BinarySemaphore);
impl AcquireSemaphore {
    pub fn device(&self) -> &Rc<VulkanDevice> {
        &self.0.device
    }
    pub fn raw(&self) -> vk::Semaphore {
        self.0.raw
    }
}

/// Import one semaphore per still-pending real sync_file; preserve a merged
/// multi-FD set instead of arbitrarily choosing one member. A known signaled
/// dependency has no queue wait. Empty SyncFence represents an already proven
/// no-dependency transaction (e.g. a waited syncobj point), NOT export failure.
/// Retain the original acquire proof through the issuing command. A pending
/// sync_file that later reports an error is not a valid client dependency;
/// use the compositor's successful commit wait before any native KMS handoff.
pub fn prepare_waits(
    device: &Rc<VulkanDevice>,
    acquire: &SyncFence,
) -> Result<Vec<Rc<AcquireSemaphore>>> {
    check_sync_fd(device)?;
    if acquire.status() == FenceStatus::Failed {
        return Err(InteropError::Invalid("failed acquire dependency"));
    }
    let mut result = Vec::new();
    for fd in acquire.watch_fds() {
        match native_sync_status(fd)? {
            FenceStatus::Signaled => continue,
            FenceStatus::Failed => return Err(InteropError::Invalid("failed native acquire")),
            FenceStatus::Pending => {}
        }
        let duplicate = fd.try_clone_to_owned()?;
        // SAFETY: create ordinary binary semaphore, default type; no timeline.
        let raw = checked_native_vk(device, unsafe {
            device
                .device()
                .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
        })?;
        let semaphore = BinarySemaphore {
            device: device.clone(),
            raw,
        };
        let extension =
            ash::khr::external_semaphore_fd::Device::new(device.instance(), device.device());
        let info = vk::ImportSemaphoreFdInfoKHR::default()
            .semaphore(raw)
            .flags(vk::SemaphoreImportFlags::TEMPORARY)
            .handle_type(SYNC_FD)
            .fd(duplicate.as_raw_fd());
        // SAFETY: real sync_file, a fresh binary semaphore unused by queues,
        // temporary import as required for SYNC_FD. Successful import consumes
        // the duplicated fd; the original SyncFence remains the caller's.
        checked_native_vk(device, unsafe { extension.import_semaphore_fd(&info) })?;
        let _ = duplicate.into_raw_fd();
        result.push(Rc::new(AcquireSemaphore(semaphore)));
    }
    Ok(result)
}

/// A single-use exportable binary signal. Retain this object with the
/// submitted command resources; exporting the payload is not destroying it.
pub struct CompletionSemaphore {
    inner: BinarySemaphore,
    attempted: Cell<bool>,
}
impl CompletionSemaphore {
    pub fn new(device: &Rc<VulkanDevice>) -> Result<Rc<Self>> {
        check_sync_fd(device)?;
        let mut export = vk::ExportSemaphoreCreateInfo::default().handle_types(SYNC_FD);
        let info = vk::SemaphoreCreateInfo::default().push_next(&mut export);
        // SAFETY: fresh binary semaphore with checked SYNC_FD export capability.
        let raw = checked_native_vk(device, unsafe {
            device.device().create_semaphore(&info, None)
        })?;
        Ok(Rc::new(Self {
            inner: BinarySemaphore {
                device: device.clone(),
                raw,
            },
            attempted: Cell::new(false),
        }))
    }
    pub fn device(&self) -> &Rc<VulkanDevice> {
        &self.inner.device
    }
    pub fn raw(&self) -> vk::Semaphore {
        self.inner.raw
    }

    /// Export the binary semaphore's *real submitted signal*. Successful
    /// `-1` is a Vulkan-defined already-signaled payload, distinct from
    /// missing/error return; the returned FD otherwise carries the proof.
    ///
    /// # Safety
    /// The caller has successfully submitted a signal of this semaphore (and
    /// all prerequisite signals), no queue waits on it, and owns exclusive
    /// host access. It retains the semaphore/all referenced objects through
    /// completion; export error must require separate real queue proof or
    /// quarantine. Do not invoke for an unsubmitted signal or a reused payload.
    pub unsafe fn export_submitted(&self) -> Result<ExportedCompletion> {
        if self.inner.device.is_poisoned() {
            return Err(InteropError::Poisoned);
        }
        if self.attempted.replace(true) {
            return Err(InteropError::Invalid(
                "SYNC_FD payload already exported/attempted",
            ));
        }
        let extension = ash::khr::external_semaphore_fd::Device::new(
            self.inner.device.instance(),
            self.inner.device.device(),
        );
        let info = vk::SemaphoreGetFdInfoKHR::default()
            .semaphore(self.inner.raw)
            .handle_type(SYNC_FD);
        // SAFETY: caller proves valid submitted signal and exclusive ownership.
        let raw = checked_native_vk(&self.inner.device, unsafe {
            extension.get_semaphore_fd(&info)
        })?;
        if raw == -1 {
            return Ok(ExportedCompletion {
                proof: CompletionProof::AlreadySignaled,
            });
        }
        Ok(ExportedCompletion {
            proof: CompletionProof::Fence(SyncFence::new(owned_sync_fd(raw)?)),
        })
    }
}
/// AlreadySignaled is obtained only from a successful Vulkan export of a
/// submitted binary semaphore, never from an absent FD or a rejected call.
/// The sealed fields prevent an ordinary caller from inventing completion.
pub struct ExportedCompletion {
    proof: CompletionProof,
}
enum CompletionProof {
    AlreadySignaled,
    Fence(SyncFence),
}
impl ExportedCompletion {
    pub fn status(&self) -> FenceStatus {
        match &self.proof {
            CompletionProof::AlreadySignaled => FenceStatus::Signaled,
            CompletionProof::Fence(fence) => fence.status(),
        }
    }
    pub fn fence(&self) -> Option<&SyncFence> {
        match &self.proof {
            CompletionProof::AlreadySignaled => None,
            CompletionProof::Fence(fence) => Some(fence),
        }
    }
    /// Only a positively completed -1 export becomes the known-empty marker.
    /// Keep this typed completion until the caller has retired its GPU batch.
    pub fn into_fence(self) -> SyncFence {
        match self.proof {
            CompletionProof::AlreadySignaled => SyncFence::default(),
            CompletionProof::Fence(fence) => fence,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::dmabuf::DmaBufPlane;
    use lawn_toolkit::base::geometry::Size;
    use smithay::backend::allocator::Fourcc;
    #[test]
    fn reservation_flags_distinguish_read_and_write() {
        assert_eq!(ReservationAccess::Read.flags(), 1);
        assert_eq!(ReservationAccess::Write.flags(), 2);
    }
    #[test]
    fn ordinary_pipe_is_not_a_sync_file_or_dmabuf() {
        let (reader, writer) = rustix::pipe::pipe().unwrap();
        assert!(native_sync_status(reader.as_fd()).is_err());
        assert!(native_sync_status(writer.as_fd()).is_err());
        let attrs = DmaBufAttributes::new(
            Size::new(1, 1),
            Fourcc::Argb8888 as u32,
            0,
            false,
            vec![DmaBufPlane {
                fd: reader,
                offset: 0,
                stride: 4,
            }],
        );
        assert!(reservation_dependencies(&attrs, ReservationAccess::Read).is_err());
        assert!(preflight_owned_reservation(&attrs).is_err());
    }
    #[test]
    fn failed_second_plane_never_produces_empty_success() {
        // Pure failure injection exercises the production aggregation path;
        // the first dependency here is private test-only, not a Vulkan fd.
        let (a, _b) = rustix::pipe::pipe().unwrap();
        let (c, _d) = rustix::pipe::pipe().unwrap();
        let mut count = 0;
        let result = collect_dependencies([a.as_fd(), c.as_fd()].into_iter(), |fd| {
            count += 1;
            if count == 1 {
                Ok(SyncFence::new(fd.try_clone_to_owned()?))
            } else {
                Err(InteropError::Unsupported("second plane export failed"))
            }
        });
        assert!(result.is_err());
        assert_eq!(count, 2);
    }

    #[test]
    #[ignore = "requires an actual Vulkan loader; run explicitly in the private Mesa SDK"]
    fn offscreen_device_cannot_be_a_native_sync_fd_owner() {
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan device");
        assert!(check_sync_fd(&device).is_err());
        let (reader, _writer) = rustix::pipe::pipe().unwrap();
        let acquire = SyncFence::new(reader);
        assert!(prepare_waits(&device, &acquire).is_err());
        assert!(CompletionSemaphore::new(&device).is_err());
    }
}
