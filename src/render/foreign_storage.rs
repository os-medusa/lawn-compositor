// Copyright 2026 Medusa OS contributors
// SPDX-License-Identifier: BSD-3-Clause
//! One conservative access arbiter for a native Vulkan device and its KMS
//! controllers. This is an ownership prerequisite, NOT direct-scanout
//! admission. Alias coverage beyond a validated DMA-BUF inode and safe
//! displayed-source demotion still need qualification before enabling planes.
use super::{
    scanout::ScanoutDeviceId,
    vulkan_device::{Result, VulkanError},
    vulkan_sync_fd::validate_dma_buf_fd,
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, hash_map::Entry},
    os::fd::BorrowedFd,
    rc::Rc,
};

/// Exact kernel object identity; this is NOT proof that distinct DMA-BUF
/// objects from arbitrary exporters cannot alias physical storage.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ForeignStorageKey {
    pub(super) device: u64,
    pub(super) inode: u64,
}
impl ForeignStorageKey {
    /// The existing graphics importer validates DMA-BUF kind before use.
    pub(crate) fn from_fd(fd: BorrowedFd<'_>) -> Result<Self> {
        let stat =
            rustix::fs::fstat(fd).map_err(|_| VulkanError::Invalid("DMA-BUF storage identity"))?;
        if stat.st_ino == 0 {
            return Err(VulkanError::Invalid("DMA-BUF has no storage inode"));
        }
        Ok(Self {
            device: stat.st_dev,
            inode: stat.st_ino,
        })
    }
    /// The plane path independently rejects descriptors that are not actual
    /// DMA-BUFs. A memfd/FD number alone is never a native admission proof.
    pub(crate) fn validated_dma_buf(fd: BorrowedFd<'_>) -> Result<Self> {
        validate_dma_buf_fd(fd)
            .map_err(|_| VulkanError::Invalid("unvalidated plane DMA-BUF identity"))?;
        Self::from_fd(fd)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ForeignPlaneRoute {
    device: ScanoutDeviceId,
    crtc: u32,
}
impl ForeignPlaneRoute {
    pub(crate) fn new(device: ScanoutDeviceId, crtc: u32) -> Self {
        Self { device, crtc }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Access {
    Graphics,
    Plane(ForeignPlaneRoute),
}

/// All exact-key accesses are mutually exclusive, including repeated plane
/// admission. This intentionally does not permit concurrent FOREIGN and GPU
/// readers, or speculate that a displayed image can be demoted immediately.
#[derive(Default)]
pub(crate) struct ForeignStorageClaims {
    active: RefCell<HashMap<ForeignStorageKey, Access>>,
    withdrawn: Cell<bool>,
}
impl ForeignStorageClaims {
    fn reserve(self: &Rc<Self>, key: ForeignStorageKey, access: Access) -> Result<StorageLease> {
        if self.withdrawn.get() {
            return Err(VulkanError::Invalid("foreign storage owner withdrawn"));
        }
        match self.active.borrow_mut().entry(key) {
            Entry::Occupied(_) => {
                return Err(VulkanError::NotReady(
                    "foreign storage still exclusively owned",
                ));
            }
            Entry::Vacant(slot) => {
                slot.insert(access);
            }
        }
        Ok(StorageLease {
            owner: self.clone(),
            key,
            access,
        })
    }
    /// The graphics claim stays with the exact GPU submission until proof.
    pub(crate) fn acquire(self: &Rc<Self>, key: ForeignStorageKey) -> Result<ForeignStorageClaim> {
        Ok(ForeignStorageClaim {
            _lease: self.reserve(key, Access::Graphics)?,
        })
    }
    /// Validation first owns a provisional reservation; acceptance transfers
    /// the same receipt to the existing KMS frame ledger (not a new claim).
    pub(crate) fn acquire_plane(
        self: &Rc<Self>,
        key: ForeignStorageKey,
        route: ForeignPlaneRoute,
    ) -> Result<ForeignPlaneClaim> {
        Ok(ForeignPlaneClaim {
            lease: self.reserve(key, Access::Plane(route))?,
        })
    }
    /// Terminal owner withdrawal is not release of any outstanding access.
    pub(crate) fn withdraw(&self) {
        self.withdrawn.set(true);
    }
}
struct StorageLease {
    owner: Rc<ForeignStorageClaims>,
    key: ForeignStorageKey,
    access: Access,
}
impl Drop for StorageLease {
    fn drop(&mut self) {
        // Non-cloneable underlying lease; only its lifetime owner can remove
        // this entry. Rc clones of an outer receipt never create another read.
        let removed = self.owner.active.borrow_mut().remove(&self.key);
        debug_assert_eq!(removed, Some(self.access));
    }
}

pub(crate) struct ForeignStorageClaim {
    _lease: StorageLease,
}
pub(crate) struct ForeignPlaneClaim {
    lease: StorageLease,
}
impl ForeignPlaneClaim {
    /// Revalidation at the real (including queued) commit, not permission
    /// merely because this framebuffer passed TEST_ONLY.
    pub(crate) fn matches(
        &self,
        owner: &Rc<ForeignStorageClaims>,
        key: ForeignStorageKey,
        route: ForeignPlaneRoute,
    ) -> bool {
        Rc::ptr_eq(&self.lease.owner, owner)
            && !owner.withdrawn.get()
            && self.lease.key == key
            && self.lease.access == Access::Plane(route)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    #[test]
    fn graphics_and_client_plane_exclude_same_kernel_alias_across_routes() {
        // Actual kernel identity fixture only; memfd cannot be admitted as
        // native DMA-BUF. No simulated native rendering/scanout capability.
        let fd = rustix::fs::memfd_create("storage", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        let alias = fd.try_clone().unwrap();
        let other = rustix::fs::memfd_create("storage", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        let key = ForeignStorageKey::from_fd(fd.as_fd()).unwrap();
        let alias = ForeignStorageKey::from_fd(alias.as_fd()).unwrap();
        let other = ForeignStorageKey::from_fd(other.as_fd()).unwrap();
        assert!(ForeignStorageKey::validated_dma_buf(fd.as_fd()).is_err());
        assert_eq!(key, alias);
        assert_ne!(key, other);
        let owner = Rc::new(ForeignStorageClaims::default());
        let device = ScanoutDeviceId::new();
        let a = ForeignPlaneRoute::new(device, 7);
        let b = ForeignPlaneRoute::new(device, 8);
        let graphics = owner.acquire(key).unwrap();
        assert!(owner.acquire_plane(alias, a).is_err());
        assert!(owner.acquire_plane(alias, b).is_err());
        assert!(owner.acquire_plane(other, b).is_ok());
        drop(graphics);
        let plane = Rc::new(owner.acquire_plane(alias, a).unwrap());
        let pending = plane.clone();
        assert!(plane.matches(&owner, key, a));
        assert!(!plane.matches(&owner, key, b));
        assert!(!plane.matches(&owner, other, a));
        assert!(!plane.matches(&Rc::default(), key, a));
        assert!(owner.acquire(key).is_err());
        assert!(owner.acquire_plane(key, a).is_err());
        assert!(owner.acquire_plane(key, b).is_err());
        drop(plane);
        assert!(owner.acquire(key).is_err());
        drop(pending);
        assert!(owner.acquire(key).is_ok());
    }

    #[test]
    fn terminal_storage_withdrawal_revokes_admission_not_retained_receipts() {
        let owner = Rc::new(ForeignStorageClaims::default());
        let route = ForeignPlaneRoute::new(ScanoutDeviceId::new(), 7);
        let gpu_key = ForeignStorageKey {
            device: 1,
            inode: 2,
        };
        let plane_key = ForeignStorageKey {
            device: 1,
            inode: 3,
        };
        let gpu = owner.acquire(gpu_key).unwrap();
        let plane = owner.acquire_plane(plane_key, route).unwrap();
        assert!(plane.matches(&owner, plane_key, route));
        owner.withdraw();
        assert_eq!(owner.active.borrow().len(), 2);
        assert!(!plane.matches(&owner, plane_key, route));
        assert!(owner.acquire(plane_key).is_err());
        assert!(owner.acquire_plane(gpu_key, route).is_err());
        drop(gpu);
        assert_eq!(owner.active.borrow().len(), 1);
        drop(plane);
        assert!(owner.active.borrow().is_empty());
        assert!(owner.acquire(gpu_key).is_err());
        assert!(owner.acquire_plane(plane_key, route).is_err());
    }
}
