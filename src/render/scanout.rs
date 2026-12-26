// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/gbm_pixmap.h
//           (GbmPixmap::framebuffer(), the framebuffer cached on the buffer)
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Buffer-owned per-device scanout imports. Importing for scanout does not
//! transfer the renderer's existing DMA-BUF plane descriptors.
use super::{dmabuf::DmaBufAttributes, sync_fence::SyncFence};
use downcast_rs::{Downcast, impl_downcast};
use std::{
    cell::{Ref, RefCell},
    sync::atomic::{AtomicU64, Ordering},
};

/// Stable identity for the lifetime of a native importer, rather than a raw
/// device pointer which could be reused by a new device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ScanoutDeviceId(u64);

impl ScanoutDeviceId {
    pub fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

impl Default for ScanoutDeviceId {
    fn default() -> Self {
        Self::new()
    }
}

/// Native framebuffer / import ownership belongs to the buffer.
pub trait ScanoutImport: Downcast {}
impl_downcast!(ScanoutImport);

type ImportEntry = (ScanoutDeviceId, Option<Box<dyn ScanoutImport>>);

#[derive(Default)]
pub struct ScanoutImports {
    entries: RefCell<Vec<ImportEntry>>,
}

impl ScanoutImports {
    /// The borrow is scoped to the owning buffer; no stale framebuffer pointer
    /// can survive removal or replacement.
    pub fn scanout_import(&self, device: ScanoutDeviceId) -> Option<Ref<'_, dyn ScanoutImport>> {
        Ref::filter_map(self.entries.borrow(), |entries| {
            entries.iter().find(|(id, _)| *id == device)?.1.as_deref()
        })
        .ok()
    }

    /// None explicitly caches a failed import, distinct from not yet attempted.
    pub fn set_scanout_import(
        &self,
        device: ScanoutDeviceId,
        import: Option<Box<dyn ScanoutImport>>,
    ) {
        let old = {
            let mut entries = self.entries.borrow_mut();
            if let Some((_, existing)) = entries.iter_mut().find(|(id, _)| *id == device) {
                std::mem::replace(existing, import)
            } else {
                entries.push((device, import));
                None
            }
        };
        // Native resource teardown happens after ending the mutable borrow.
        drop(old);
    }

    pub fn scanout_import_failed(&self, device: ScanoutDeviceId) -> bool {
        self.entries
            .borrow()
            .iter()
            .any(|(id, import)| *id == device && import.is_none())
    }
}

pub trait ScanoutBuffer {
    fn scanout_attributes(&self) -> &DmaBufAttributes;
    fn scanout_imports(&self) -> &ScanoutImports;
    fn on_scanout_acquired(&self) {}
    fn on_scanout_released(&self, _fence: SyncFence) {}
}
