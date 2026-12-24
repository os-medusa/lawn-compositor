// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/shell_surface_util.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use super::session_gate::SessionGate;
use crate::{
    compositor::sub_surface::{SurfaceHierarchy, SurfaceId},
    scene::node::{NodeRef, NodeView},
};
use lawn_toolkit::base::geometry::PointF;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TargetSurface {
    pub surface: SurfaceId,
    /// Logical coordinates relative to the target, not buffer coordinates.
    pub location: PointF,
}
/// Original root-local hit test; floor the coordinate for region lookup only.
pub fn find_target_surface_local(
    tree: &SurfaceHierarchy,
    root: SurfaceId,
    location: PointF,
) -> Option<TargetSurface> {
    if !tree.is_mapped(root)
        || !tree
            .hit_test_region(root)?
            .contains(location.to_floored_point())
    {
        return None;
    }
    let surface = tree.surface(root)?;
    let mut tested_root = false;
    for entry in tree.sub_surface_stack(root)?.iter().rev() {
        if entry.surface == root {
            tested_root = true;
            if surface.hit_test(location.to_floored_point()) {
                return Some(TargetSurface {
                    surface: root,
                    location,
                });
            }
            continue;
        }
        let child_location = location - PointF::from(entry.position);
        if let Some(target) = find_target_surface_local(tree, entry.surface, child_location) {
            return Some(target);
        }
    }
    if !tested_root && surface.hit_test(location.to_floored_point()) {
        Some(TargetSurface {
            surface: root,
            location,
        })
    } else {
        None
    }
}
fn find_target_surface_in_nodes(
    tree: &SurfaceHierarchy,
    nodes: &[NodeRef],
    location: PointF,
    through_capture: bool,
) -> Option<TargetSurface> {
    for node in nodes.iter().rev() {
        let target = node
            .with(|n| {
                if !n.is_effectively_visible()
                    || n.is_event_targeting_blocked()
                    || !n.accepts_input(location)
                    || (through_capture && n.is_excluded_from_capture())
                {
                    return None;
                }
                let Some(surface) = tree.surface_for_node(node) else {
                    return find_target_surface_in_nodes(
                        tree,
                        &n.children(),
                        location,
                        through_capture,
                    );
                };
                // Subsurfaces are reached through their root and the committed stack,
                // never twice by walking their independent scene node.
                if tree.parent_surface(surface).is_some() {
                    return None;
                }
                find_target_surface_local(
                    tree,
                    surface,
                    location_in_surface(tree, Some(surface), location),
                )
            })
            .flatten();
        if target.is_some() {
            return target;
        }
    }
    None
}
pub fn find_target_surface(tree: &SurfaceHierarchy, location: PointF) -> Option<TargetSurface> {
    find_target_surface_in(tree, tree.surface_container().as_ref(), location)
}
pub fn find_target_surface_in(
    tree: &SurfaceHierarchy,
    container: Option<&NodeRef>,
    location: PointF,
) -> Option<TargetSurface> {
    let container = container?;
    if Some(container) == tree.surface_container().as_ref() {
        // Candidate popups on the input-method layer stack above normal windows.
        if let Some(input_method) = tree.input_method_container() {
            if let Some(target) = input_method
                .with(|node| find_target_surface_in_nodes(tree, &node.children(), location, false))
                .flatten()
            {
                return Some(target);
            }
        }
    }
    container
        .with(|node| find_target_surface_in_nodes(tree, &node.children(), location, false))
        .flatten()
}
pub fn is_input_method_surface(tree: &SurfaceHierarchy, surface: Option<SurfaceId>) -> bool {
    let Some(layer) = tree.input_method_container() else {
        return false;
    };
    let mut node = surface.and_then(|s| tree.surface_node(s));
    while let Some(current) = node {
        if current == layer {
            return true;
        }
        node = current.with(NodeView::parent).flatten();
    }
    false
}
pub fn find_captured_surface_in(
    tree: &SurfaceHierarchy,
    container: Option<&NodeRef>,
    location: PointF,
) -> Option<SurfaceId> {
    container?
        .with(|node| find_target_surface_in_nodes(tree, &node.children(), location, true))
        .flatten()
        .map(|target| target.surface)
}
pub fn input_root_for(
    tree: Option<&SurfaceHierarchy>,
    gate: Option<&dyn SessionGate>,
) -> Option<NodeRef> {
    if let Some(gate) = gate {
        if gate.restricts_input() {
            return gate.input_root();
        }
    }
    tree.and_then(SurfaceHierarchy::surface_container)
}
/// Ignores input region, buffer scale and viewport; a pointer grab may report
/// local coordinates beyond the content. Source globalToSurfaceLocal is the
/// subtraction of the surface node's absolute logical origin.
pub fn location_in_surface(
    tree: &SurfaceHierarchy,
    surface: Option<SurfaceId>,
    location: PointF,
) -> PointF {
    let Some(origin) = surface
        .and_then(|id| tree.surface_node(id))
        .and_then(|node| node.with(NodeView::absolute_position))
    else {
        return location;
    };
    location - PointF::from(origin)
}
