// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/surface.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original Surface::updateTexture, operating on the existing owned node and
//! UploadBuffer claim. Native GPU upload is an injected concrete renderer;
//! this module never substitutes a software renderer for it.
use super::{dmabuf_buffer::PreparedSample, surface::TextureUpdate};
use crate::{
    render::{renderer::TextureUploader, sync_fence::SyncFence, texture::labelled},
    scene::{
        node::NodeView,
        surface_node::{SurfaceNode, SurfaceTexture},
    },
};
use std::rc::Rc;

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
