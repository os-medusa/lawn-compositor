// Copyright 2026 Medusa OS contributors
// SPDX-License-Identifier: BSD-3-Clause
//! One conservative access arbiter for a native Vulkan device and its KMS
//! controllers. This is an ownership prerequisite, NOT direct-scanout
//! admission. Native graphics and KMS can reserve a positive same-file
//! GEM alias together with the exact DMA-BUF inode. Optional/unavailable
//! GEM proof preserves the existing inode-only GPU import path. Coverage
//! beyond known positive aliases and displayed-source demotion still need
//! qualification before enabling planes.
use super::{
    scanout::ScanoutDeviceId,
    vulkan_device::{Result, VulkanError},
    vulkan_sync_fd::validate_dma_buf_fd,
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, hash_map::Entry},
    num::NonZeroU32,
    os::fd::BorrowedFd,
    rc::Rc,
};

/// Whether a native output image is fresh or has returned from a
/// positively retired external display owner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageOrigin {
    NewlyAllocated,
    Foreign,
}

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

/// Positive alias identity obtained from the existing per-file PRIME
/// cache. The caller must pin that exact GEM handle receipt for the whole
/// claim. Different handles or importer lifetimes do not prove disjoint
/// physical storage across arbitrary DMA-BUF exporters.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct ForeignGemKey {
    device: ScanoutDeviceId,
    handle: NonZeroU32,
}
impl ForeignGemKey {
    pub(crate) fn new(device: ScanoutDeviceId, handle: u32) -> Option<Self> {
        Some(Self {
            device,
            handle: NonZeroU32::new(handle)?,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum StorageIdentity {
    DmaBuf(ForeignStorageKey),
    Gem(ForeignGemKey),
    ExclusiveCaptureWrite,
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
    CaptureWrite,
    Plane(ForeignPlaneRoute),
}

/// All exact-key accesses are mutually exclusive, including repeated plane
/// admission. This intentionally does not permit concurrent FOREIGN and GPU
/// readers, or speculate that a displayed image can be demoted immediately.
#[derive(Default)]
pub(crate) struct ForeignStorageClaims {
    active: RefCell<HashMap<StorageIdentity, Access>>,
    withdrawn: Cell<bool>,
}
impl ForeignStorageClaims {
    fn reserve(
        self: &Rc<Self>,
        key: ForeignStorageKey,
        gem: Option<ForeignGemKey>,
        access: Access,
    ) -> Result<StorageLease> {
        if self.withdrawn.get() {
            return Err(VulkanError::Invalid("foreign storage owner withdrawn"));
        }
        let mut active = self.active.borrow_mut();
        let inode = StorageIdentity::DmaBuf(key);
        let alias = gem.map(StorageIdentity::Gem);
        // Single ledger/borrow: either every positively known identity is
        // vacant, or the failed admission leaves no partial reservation.
        let inode_owner = active.get(&inode);
        let alias_owner = alias.and_then(|alias| active.get(&alias));
        if inode_owner.is_some() || alias_owner.is_some() {
            if matches!(access, Access::Graphics | Access::CaptureWrite)
                && inode_owner
                    .into_iter()
                    .chain(alias_owner)
                    .any(|owner| matches!(owner, Access::Plane(_)))
            {
                // A KMS client-plane lease has no renderer completion
                // fence. Do not represent it as GPU readiness or let an
                // ordinary native draw retry indefinitely. The existing
                // display ledger still owns that exact retirement.
                return Err(VulkanError::ForeignPlaneOwned);
            }
            return Err(VulkanError::NotReady(
                "foreign storage still exclusively owned",
            ));
        }
        // A client write is destructive, unlike the existing sample
        // access. Different inode/GEM handles do not establish disjoint
        // storage for arbitrary exporters. Until that stronger proof
        // exists, exclude all other active foreign GPU/plane ownership.
        if (access == Access::CaptureWrite && !active.is_empty())
            || active.contains_key(&StorageIdentity::ExclusiveCaptureWrite)
        {
            return Err(VulkanError::NotReady(
                "exclusive foreign capture destination",
            ));
        }
        active.insert(inode, access);
        if let Some(alias) = alias {
            active.insert(alias, access);
        }
        if access == Access::CaptureWrite {
            active.insert(StorageIdentity::ExclusiveCaptureWrite, access);
        }
        Ok(StorageLease {
            owner: self.clone(),
            key,
            gem,
            access,
        })
    }
    /// The graphics claim stays with the exact GPU submission until proof.
    pub(crate) fn acquire(self: &Rc<Self>, key: ForeignStorageKey) -> Result<ForeignStorageClaim> {
        Ok(ForeignStorageClaim {
            _lease: self.reserve(key, None, Access::Graphics)?,
        })
    }
    /// The caller pins the actual same-file GEM receipt with the very
    /// same retained graphics owner. No separate alias claim or release.
    pub(crate) fn acquire_with_gem(
        self: &Rc<Self>,
        key: ForeignStorageKey,
        gem: ForeignGemKey,
    ) -> Result<ForeignStorageClaim> {
        Ok(ForeignStorageClaim {
            _lease: self.reserve(key, Some(gem), Access::Graphics)?,
        })
    }
    /// Capture writes pin the positive same-file receipt and take exclusive
    /// foreign access using the same ledger, not a second ownership tracker.
    pub(crate) fn acquire_capture_write(
        self: &Rc<Self>,
        key: ForeignStorageKey,
        gem: ForeignGemKey,
    ) -> Result<ForeignStorageClaim> {
        Ok(ForeignStorageClaim {
            _lease: self.reserve(key, Some(gem), Access::CaptureWrite)?,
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
            lease: self.reserve(key, None, Access::Plane(route))?,
        })
    }
    #[cfg(feature = "blik")]
    pub(crate) fn is_withdrawn(&self) -> bool {
        self.withdrawn.get()
    }
    /// Terminal owner withdrawal is not release of any outstanding access.
    pub(crate) fn withdraw(&self) {
        self.withdrawn.set(true);
    }
}
struct StorageLease {
    owner: Rc<ForeignStorageClaims>,
    key: ForeignStorageKey,
    gem: Option<ForeignGemKey>,
    access: Access,
}
impl Drop for StorageLease {
    fn drop(&mut self) {
        // The same non-cloneable lease owns both indices. Removing one
        // cannot return an alias to another owner before the other index
        // is removed, and an outer Rc clone never creates another access.
        let mut active = self.owner.active.borrow_mut();
        let removed = active.remove(&StorageIdentity::DmaBuf(self.key));
        debug_assert_eq!(removed, Some(self.access));
        if let Some(gem) = self.gem {
            let removed = active.remove(&StorageIdentity::Gem(gem));
            debug_assert_eq!(removed, Some(self.access));
        }
        if self.access == Access::CaptureWrite {
            let removed = active.remove(&StorageIdentity::ExclusiveCaptureWrite);
            debug_assert_eq!(removed, Some(self.access));
        }
    }
}

pub(crate) struct ForeignStorageClaim {
    _lease: StorageLease,
}
pub(crate) struct ForeignPlaneClaim {
    lease: StorageLease,
}
impl ForeignPlaneClaim {
    /// Extend the exact provisional inode reservation with a positive,
    /// pinned same-file GEM identity discovered by PRIME import. Nothing
    /// may reach TEST_ONLY or real KMS before both indices are owned. A
    /// conflict leaves the original inode claim intact for normal rollback.
    pub(crate) fn bind_gem(&mut self, gem: ForeignGemKey) -> Result<()> {
        let Access::Plane(route) = self.lease.access else {
            return Err(VulkanError::Invalid("foreign plane claim access"));
        };
        if gem.device != route.device || self.lease.owner.withdrawn.get() {
            return Err(VulkanError::Invalid("foreign GEM alias owner"));
        }
        if let Some(existing) = self.lease.gem {
            return if existing == gem {
                Ok(())
            } else {
                Err(VulkanError::Invalid("foreign GEM alias changed"))
            };
        }
        let mut active = self.lease.owner.active.borrow_mut();
        if active.get(&StorageIdentity::DmaBuf(self.lease.key)) != Some(&self.lease.access) {
            return Err(VulkanError::Invalid("missing provisional foreign claim"));
        }
        match active.entry(StorageIdentity::Gem(gem)) {
            Entry::Occupied(_) => {
                return Err(VulkanError::NotReady("foreign GEM alias still owned"));
            }
            Entry::Vacant(slot) => {
                slot.insert(self.lease.access);
            }
        }
        self.lease.gem = Some(gem);
        Ok(())
    }
    /// Revalidation at the real (including queued) commit, not permission
    /// merely because this framebuffer passed TEST_ONLY.
    pub(crate) fn matches(
        &self,
        owner: &Rc<ForeignStorageClaims>,
        key: ForeignStorageKey,
        route: ForeignPlaneRoute,
        gem: Option<ForeignGemKey>,
    ) -> bool {
        let access = Access::Plane(route);
        if !Rc::ptr_eq(&self.lease.owner, owner)
            || owner.withdrawn.get()
            || self.lease.key != key
            || self.lease.gem != gem
            || self.lease.access != access
        {
            return false;
        }
        let active = owner.active.borrow();
        active.get(&StorageIdentity::DmaBuf(key)) == Some(&access)
            && gem.is_none_or(|gem| active.get(&StorageIdentity::Gem(gem)) == Some(&access))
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
        assert!(plane.matches(&owner, key, a, None));
        assert!(!plane.matches(&owner, key, b, None));
        assert!(!plane.matches(&owner, other, a, None));
        assert!(!plane.matches(&Rc::default(), key, a, None));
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
        assert!(plane.matches(&owner, plane_key, route, None));
        owner.withdraw();
        assert_eq!(owner.active.borrow().len(), 2);
        assert!(!plane.matches(&owner, plane_key, route, None));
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
