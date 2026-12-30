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
    #[cfg(test)]
    materialized_siblings: usize,
}
impl ViewportCoverage {
    pub fn new(viewport: Rect) -> Self {
        Self {
            viewport,
            visited: BTreeSet::new(),
            hidden: BTreeSet::new(),
            #[cfg(test)]
            materialized_siblings: 0,
        }
    }
    pub fn covered(&mut self, node: &NodeRef) -> bool {
        let mut part = node.clone();
        while let Some(parent) = part.with(NodeView::parent).flatten() {
            let parent_id = parent.damage_id();
            let Some((below_top, siblings)) = parent.with(|node| {
                // The top-child shortcut remains a live observation. Only
                // the first query below that child needs a sibling snapshot.
                let below_top = node
                    .last_child_id()
                    .is_some_and(|last| last != part.damage_id());
                let siblings =
                    (below_top && !self.visited.contains(&parent_id)).then(|| node.children());
                (below_top, siblings)
            }) else {
                break;
            };
            if below_top {
                if let Some(siblings) = siblings {
                    self.visited.insert(parent_id);
                    #[cfg(test)]
                    {
                        self.materialized_siblings += siblings.len();
                    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{node::Node, node_behavior::NodeBehavior};
    use std::rc::Rc;

    struct Cover;
    impl NodeBehavior for Cover {
        fn occludes_viewport(&self, _: &NodeView, _: Rect) -> bool {
            true
        }
    }

    // Previous walk, including its live topmost shortcut after a parent has
    // been cached. The count is the actual length of each cloned child list.
    fn previous(coverage: &mut ViewportCoverage, node: &NodeRef) -> bool {
        let mut part = node.clone();
        while let Some(parent) = part.with(NodeView::parent).flatten() {
            let Some(siblings) = parent.with(NodeView::children) else {
                break;
            };
            coverage.materialized_siblings += siblings.len();
            if !siblings.is_empty() && siblings.last() != Some(&part) {
                if coverage.visited.insert(parent.damage_id()) {
                    let mut blocked = false;
                    for sibling in siblings.iter().rev() {
                        if blocked {
                            coverage.hidden.insert(sibling.damage_id());
                        } else if sibling
                            .with(|node| {
                                node.is_visible() && node.occludes_viewport(coverage.viewport)
                            })
                            .unwrap_or(false)
                        {
                            blocked = true;
                        }
                    }
                }
                if coverage.hidden.contains(&part.damage_id()) {
                    return true;
                }
            }
            part = parent;
        }
        false
    }

    #[test]
    fn repeated_queries_materialize_siblings_once_and_keep_live_topmost_shortcut() {
        let root = Node::default();
        let children: Vec<_> = (0..256)
            .map(|_| root.add_child(Node::default()).unwrap())
            .collect();
        let cover = root
            .add_child(Node::with_behavior("cover", Rc::new(Cover)))
            .unwrap();
        let viewport = Rect::new(0, 0, 100, 100);
        let mut old = ViewportCoverage::new(viewport);
        let mut query = ViewportCoverage::new(viewport);
        for child in &children {
            assert!(previous(&mut old, child));
            assert!(query.covered(child));
        }
        assert_eq!(old.materialized_siblings, 256 * 257);
        assert_eq!(query.materialized_siblings, 257);
        assert!(!previous(&mut old, &cover));
        assert!(!query.covered(&cover));

        // A cached parent still has a live child order. The old shortcut
        // does not consult a stale hidden entry for the now topmost child.
        root.raise(&children[0]);
        assert!(!previous(&mut old, &children[0]));
        assert!(!query.covered(&children[0]));
        assert_eq!(query.materialized_siblings, 257);

        // A new query makes a new proof after reorder/hide.
        cover.with(|node| node.set_visible(false)).unwrap();
        for child in &children {
            assert!(!ViewportCoverage::new(viewport).covered(child));
        }
    }
}
