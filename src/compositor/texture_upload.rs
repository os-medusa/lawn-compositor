// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/surface.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original Surface::updateTexture, operating on the existing owned node and
//! UploadBuffer claim. Native GPU upload is an injected concrete renderer;
//! this module never substitutes a software renderer for it.
use super::{dmabuf_buffer::PreparedSample, sub_surface::SurfaceId, surface::TextureUpdate};
use crate::{
    render::{renderer::TextureUploader, sync_fence::SyncFence, texture::labelled},
    scene::{
        node::NodeView,
        surface_node::{SurfaceNode, SurfaceTexture},
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    rc::Rc,
};

/// Cumulative work for one live surface hierarchy across all render heads,
/// captures and explicit uploads. These are source-transaction counters,
/// not backend transfer bytes, GPU completions, elapsed time or power.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextureUploadWork {
    /// Dirty index entries actually examined by the batch update path.
    pub indexed_examined: u64,
    /// Guarded copied-storage transactions accepted by the texture uploader.
    /// A compatible zero-damage update may be a no-op; this is not a count
    /// of actual GPU copies. Imported/shared texture adoption is excluded.
    pub copied_storage_transactions_accepted: u64,
    /// Actual batch decisions to defer, including reconsidered hidden debt.
    pub deferral_decisions: u64,
    /// A new applied attachment/clear replaced or merged an indexed debt.
    /// Does not represent bytes avoided or a skipped backend submission.
    pub coalesced_applied_updates: u64,
    /// Current index size (a gauge, not cumulative).
    pub pending: usize,
}

#[derive(Default)]
pub(super) struct PendingSurfaceUploadState {
    ids: RefCell<BTreeSet<SurfaceId>>,
    indexed_examined: Cell<u64>,
    copied_storage_transactions_accepted: Cell<u64>,
    deferral_decisions: Cell<u64>,
    coalesced_applied_updates: Cell<u64>,
}

fn increment(counter: &Cell<u64>) {
    counter.set(counter.get().saturating_add(1));
}

/// The actual applied texture transactions, not a per-output visibility
/// cache. All render and capture paths share the same hierarchy owner. A
/// hidden copied attachment remains here until it is consumed or retired.
#[derive(Default)]
pub(super) struct PendingSurfaceUploads(Rc<PendingSurfaceUploadState>);

impl PendingSurfaceUploads {
    pub(super) fn bind(&self, id: SurfaceId) -> TextureUploadDebt {
        TextureUploadDebt::Indexed {
            id,
            pending: self.0.clone(),
        }
    }

    pub(super) fn snapshot(&self) -> Vec<SurfaceId> {
        // Preserve SurfaceId order and release the index borrow before any
        // visibility query, native renderer or buffer release callback.
        self.0.ids.borrow().iter().copied().collect()
    }

    pub(super) fn examined(&self) {
        increment(&self.0.indexed_examined);
    }

    pub(super) fn copy_accepted(&self) {
        increment(&self.0.copied_storage_transactions_accepted);
    }

    pub(super) fn deferred(&self) {
        increment(&self.0.deferral_decisions);
    }

    pub(super) fn work(&self) -> TextureUploadWork {
        TextureUploadWork {
            indexed_examined: self.0.indexed_examined.get(),
            copied_storage_transactions_accepted: self.0.copied_storage_transactions_accepted.get(),
            deferral_decisions: self.0.deferral_decisions.get(),
            coalesced_applied_updates: self.0.coalesced_applied_updates.get(),
            pending: self.0.ids.borrow().len(),
        }
    }
}

/// One source of truth for the original texture-dirty bit. Standalone
/// Surface users retain a local flag; a live hierarchy-owned Surface uses
/// index membership itself, so direct begin_texture_update also removes
/// the exact queued transaction. This index owns no buffer or scene node.
pub(super) enum TextureUploadDebt {
    Local(bool),
    Indexed {
        id: SurfaceId,
        pending: Rc<PendingSurfaceUploadState>,
    },
}

impl Default for TextureUploadDebt {
    fn default() -> Self {
        Self::Local(false)
    }
}

impl TextureUploadDebt {
    pub(super) fn pending(&self) -> bool {
        match self {
            Self::Local(dirty) => *dirty,
            Self::Indexed { id, pending } => pending.ids.borrow().contains(id),
        }
    }

    pub(super) fn mark(&mut self) {
        match self {
            Self::Local(dirty) => *dirty = true,
            Self::Indexed { id, pending } => {
                if !pending.ids.borrow_mut().insert(*id) {
                    increment(&pending.coalesced_applied_updates);
                }
            }
        }
    }

    pub(super) fn take(&mut self) -> bool {
        match self {
            Self::Local(dirty) => std::mem::take(dirty),
            Self::Indexed { id, pending } => pending.ids.borrow_mut().remove(id),
        }
    }
}

impl Drop for TextureUploadDebt {
    fn drop(&mut self) {
        self.take();
    }
}

/// Preserve the existing accepted/not-accepted return semantics, while
/// identifying the actual guarded copied-storage path for diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TextureApplyOutcome {
    NotAccepted,
    AdoptedStorage,
    CopiedStorageAccepted,
}

impl TextureApplyOutcome {
    pub(super) fn accepted(self) -> bool {
        self != Self::NotAccepted
    }
}

#[allow(unsafe_code)]
pub(super) fn apply_texture_update(
    node: &NodeView,
    update: TextureUpdate,
    renderer: &mut dyn TextureUploader,
) -> TextureApplyOutcome {
    use TextureApplyOutcome::{AdoptedStorage, CopiedStorageAccepted, NotAccepted};
    let Some(behavior) = node.behavior::<SurfaceNode>() else {
        return NotAccepted;
    };
    let upload = match update {
        TextureUpdate::Unchanged => return NotAccepted,
        TextureUpdate::Clear => {
            SurfaceNode::set_texture(node, None);
            return NotAccepted;
        }
        TextureUpdate::Upload(upload) => upload,
    };
    // The guard owns the pending copy claim until this function exits.
    let buffer = upload.buffer();
    if buffer.size().is_empty() {
        SurfaceNode::set_texture(node, None);
        return NotAccepted;
    }
    if buffer.scanout_buffer().is_some() {
        let sample = behavior
            .scanout_view()
            .filter(|(current, _)| Rc::ptr_eq(current, buffer))
            .and_then(|(current, acquire)| PreparedSample::new(&current, acquire));
        let prepared = sample.is_some();
        SurfaceNode::set_texture(node, sample.map(SurfaceTexture::Imported));
        return if prepared {
            AdoptedStorage
        } else {
            NotAccepted
        };
    }
    if let Some(texture) = buffer.shared_texture() {
        SurfaceNode::set_texture(node, Some(SurfaceTexture::Texture(texture)));
        return AdoptedStorage;
    }
    let existing = behavior.reusable_copy();
    let size = buffer.size();
    let format = buffer.format();
    let stride = buffer.stride();
    let mut uploaded = false;
    let mut replacement = None;
    let mut accessed = false;

    // The sealed SurfaceBuffer implementation supplies validated pixels only
    // inside the callback: guarded SHM or owned shell bitmap storage.
    let ok = buffer.with_pixel_access(&mut |pixels, len| {
        if pixels.is_null() {
            return;
        }
        accessed = true;
        if let Some(texture) = &existing {
            let texture = texture.texture();
            if texture.size() == size && texture.format() == format {
                // SAFETY: the sealed buffer validates the range and owns its
                // access guard or bitmap throughout the callback.
                uploaded = unsafe {
                    renderer.update_texture(texture, pixels, len, stride, format, &upload.damage)
                };
            }
        }
        if !uploaded {
            // SAFETY: same scoped native pixels; renderer consumes the
            // pointer synchronously and does not retain it.
            let texture = labelled(
                unsafe { renderer.create_texture(size, pixels, len, stride, format) },
                "surface",
            );
            uploaded = texture.is_some();
            replacement = Some(texture.map(|texture| SurfaceTexture::Copied(Rc::from(texture))));
        }
    });
    if !accessed {
        SurfaceNode::set_texture(node, None);
        return NotAccepted;
    }
    if let Some(replacement) = replacement {
        SurfaceNode::set_texture(node, replacement);
    } else if uploaded {
        SurfaceNode::set_texture(node, existing);
    }
    if ok != Some(true) {
        SurfaceNode::set_texture(node, None);
        uploaded = false;
    }
    buffer.buffer().on_contents_consumed(SyncFence::default());
    if uploaded {
        CopiedStorageAccepted
    } else {
        NotAccepted
    }
}
