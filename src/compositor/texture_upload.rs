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
use std::{cell::RefCell, collections::BTreeSet, rc::Rc};

/// The actual applied texture transactions, not a per-output visibility
/// cache. All render and capture paths share the same hierarchy owner. A
/// hidden copied attachment remains here until it is consumed or retired.
#[derive(Default)]
pub(super) struct PendingSurfaceUploads(Rc<RefCell<BTreeSet<SurfaceId>>>);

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
        self.0.borrow().iter().copied().collect()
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
        pending: Rc<RefCell<BTreeSet<SurfaceId>>>,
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
            Self::Indexed { id, pending } => pending.borrow().contains(id),
        }
    }

    pub(super) fn mark(&mut self) {
        match self {
            Self::Local(dirty) => *dirty = true,
            Self::Indexed { id, pending } => {
                pending.borrow_mut().insert(*id);
            }
        }
    }

    pub(super) fn take(&mut self) -> bool {
        match self {
            Self::Local(dirty) => std::mem::take(dirty),
            Self::Indexed { id, pending } => pending.borrow_mut().remove(id),
        }
    }
}

impl Drop for TextureUploadDebt {
    fn drop(&mut self) {
        self.take();
    }
}

#[allow(unsafe_code)]
pub(super) fn apply_texture_update(
    node: &NodeView,
    update: TextureUpdate,
    renderer: &mut dyn TextureUploader,
) -> bool {
    let Some(behavior) = node.behavior::<SurfaceNode>() else {
        return false;
    };
    let upload = match update {
        TextureUpdate::Unchanged => return false,
        TextureUpdate::Clear => {
            SurfaceNode::set_texture(node, None);
            return false;
        }
        TextureUpdate::Upload(upload) => upload,
    };
    // The guard owns the pending copy claim until this function exits.
    let buffer = upload.buffer();
    if buffer.size().is_empty() {
        SurfaceNode::set_texture(node, None);
        return false;
    }
    if buffer.scanout_buffer().is_some() {
        let sample = behavior
            .scanout_view()
            .filter(|(current, _)| Rc::ptr_eq(current, buffer))
            .and_then(|(current, acquire)| PreparedSample::new(&current, acquire));
        let prepared = sample.is_some();
        SurfaceNode::set_texture(node, sample.map(SurfaceTexture::Imported));
        return prepared;
    }
    if let Some(texture) = buffer.shared_texture() {
        SurfaceNode::set_texture(node, Some(SurfaceTexture::Texture(texture)));
        return true;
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
        return false;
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
    uploaded
}
