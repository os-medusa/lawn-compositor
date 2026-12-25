// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/display.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use crate::scene::node::{DamageId, NodeRef, NodeView};
use lawn_toolkit::base::geometry::Rect;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisibilityUse {
    OnScreen,
    FrameCallbacks,
    TextureUpload,
}

/// Source Compositor::ViewportCoverage: a full-output occlusion proof using
/// the same node virtual hook as the renderer, cached only for this query.
pub struct ViewportCoverage {
    viewport: Rect,
    visited: BTreeSet<DamageId>,
    hidden: BTreeSet<DamageId>,
}
impl ViewportCoverage {
    pub fn new(viewport: Rect) -> Self {
        Self {
            viewport,
            visited: BTreeSet::new(),
            hidden: BTreeSet::new(),
        }
    }
    pub fn covered(&mut self, node: &NodeRef) -> bool {
        let mut part = node.clone();
        while let Some(parent) = part.with(NodeView::parent).flatten() {
            let Some(siblings) = parent.with(NodeView::children) else {
                break;
            };
            if !siblings.is_empty() && siblings.last() != Some(&part) {
                if self.visited.insert(parent.damage_id()) {
                    let mut blocked = false;
                    for sibling in siblings.iter().rev() {
                        if blocked {
                            self.hidden.insert(sibling.damage_id());
                        } else if sibling
                            .with(|node| node.is_visible() && node.occludes_viewport(self.viewport))
                            .unwrap_or(false)
                        {
                            blocked = true;
                        }
                    }
                }
                if self.hidden.contains(&part.damage_id()) {
                    return true;
                }
            }
            part = parent;
        }
        false
    }
}
