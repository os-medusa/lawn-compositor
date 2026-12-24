// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/drm_overlay_plane.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! The original flattened draw coverage and presentation removal subset.
//! Hardware overlay proposal/import remains a separate renderer/backend step.
use super::{
    node::{Content, NodeView},
    surface_node::SurfaceNode,
};
use crate::render::presentation::{PresentationContent, PresentationSubmission};
use lawn_toolkit::base::{
    geometry::{Rect, Size},
    region::Region,
};
use std::rc::Rc;

struct SceneItem {
    bounds: Rect,
    opaque: bool,
    presentation: Option<Rc<PresentationContent>>,
}
fn flatten(node: &NodeView, output: Rect, items: &mut Vec<SceneItem>) {
    if !node.is_visible() && !node.paints_when_hidden() {
        return;
    }
    let bounds = node.absolute_paint_bounds().intersected(output);
    if node.paints_subtree() {
        if !bounds.is_empty() {
            items.push(SceneItem {
                bounds,
                opaque: false,
                presentation: None,
            });
        }
        return;
    }
    let children = node.children();
    let split = node.children_below_parent().min(children.len());
    for child in children.iter().take(split) {
        child.with(|node| flatten(node, output, items));
    }
    let content = node.content();
    if content != Content::None && !bounds.is_empty() {
        items.push(SceneItem {
            bounds,
            opaque: content == Content::Opaque,
            presentation: node
                .behavior::<SurfaceNode>()
                .and_then(|s| s.presentation_content()),
        });
    }
    for child in children.iter().skip(split) {
        child.with(|node| flatten(node, output, items));
    }
}

pub fn remove_occluded_presentation(
    root: &NodeView,
    logical_size: Size,
    submission: &mut PresentationSubmission,
) {
    let mut items = Vec::new();
    flatten(root, Rect::from(logical_size), &mut items);
    let mut covered = Region::default();
    for item in items.iter().rev() {
        if Region::from(item.bounds).subtracted(&covered).is_empty() {
            if let Some(content) = &item.presentation {
                submission.remove(content);
            }
        }
        if item.opaque {
            covered += Region::from(item.bounds);
        }
    }
}
