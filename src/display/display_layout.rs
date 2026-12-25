// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/display/display_layout.h/.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::display_types::{
    DisplayError, DisplayErrorCode, DisplayId, DisplayPlacement, LayoutEdge,
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::collections::{BTreeMap, VecDeque};
pub const MAXIMUM_COORDINATE: i32 = 100_000;
pub const PREFERRED_MINIMUM_SHARED_EDGE: i32 = 32;
pub const MAXIMUM_DISPLAY_COUNT: usize = 64;
#[derive(Clone, Debug, Default)]
pub struct LayoutResult {
    pub succeeded: bool,
    pub error: DisplayError,
    pub bounds: BTreeMap<DisplayId, Rect>,
    pub placements: Vec<DisplayPlacement>,
}
fn failure(message: &str, displays: Vec<DisplayId>) -> LayoutResult {
    LayoutResult {
        error: DisplayError {
            code: DisplayErrorCode::InvalidLayout,
            message: message.into(),
            affected_displays: displays,
        },
        ..Default::default()
    }
}
fn opposite(edge: LayoutEdge) -> LayoutEdge {
    match edge {
        LayoutEdge::Top => LayoutEdge::Bottom,
        LayoutEdge::Right => LayoutEdge::Left,
        LayoutEdge::Bottom => LayoutEdge::Top,
        LayoutEdge::Left | LayoutEdge::Unknown(_) => LayoutEdge::Right,
    }
}
fn normalized_offset(
    offset: i32,
    edge: LayoutEdge,
    child: Size,
    parent: Size,
    minimum: i32,
) -> i32 {
    let horizontal = matches!(edge, LayoutEdge::Top | LayoutEdge::Bottom);
    let (child, parent) = if horizontal {
        (child.width, parent.width)
    } else {
        (child.height, parent.height)
    };
    let shared = minimum.min(child).min(parent);
    offset.clamp(-child + shared, parent - shared)
}
// Wide coordinates avoid overflow for an untrusted oversized mode before the
// original layout range validation; normal geometry is Toolkit Rect.
fn child_origin(
    x: i64,
    y: i64,
    parent: Size,
    child: Size,
    edge: LayoutEdge,
    offset: i32,
) -> (i64, i64) {
    let o = i64::from(offset);
    match edge {
        LayoutEdge::Top => (x + o, y - i64::from(child.height)),
        LayoutEdge::Right => (x + i64::from(parent.width), y + o),
        LayoutEdge::Bottom => (x + o, y + i64::from(parent.height)),
        LayoutEdge::Left => (x - i64::from(child.width), y + o),
        LayoutEdge::Unknown(_) => (x, y),
    }
}
pub fn resolve(
    primary: &DisplayId,
    sizes: &BTreeMap<DisplayId, Size>,
    placements: &[DisplayPlacement],
    minimum_shared_edge: i32,
) -> LayoutResult {
    if minimum_shared_edge < 0 {
        return failure("The minimum shared edge cannot be negative", vec![]);
    }
    if sizes.is_empty() {
        return failure("At least one enabled display is required", vec![]);
    }
    if sizes.len() > MAXIMUM_DISPLAY_COUNT {
        return failure("The layout contains too many displays", vec![]);
    }
    if !primary.is_valid() || !sizes.contains_key(primary) {
        return failure("The primary display is missing", vec![primary.clone()]);
    }
    for (id, size) in sizes {
        if !id.is_valid() || size.width <= 0 || size.height <= 0 {
            return failure(
                "A display has an invalid identity or size",
                vec![id.clone()],
            );
        }
    }
    if placements.len() != sizes.len() - 1 {
        return failure(
            "The placement graph must contain one edge per non-primary display",
            vec![],
        );
    }
    let mut normalized = Vec::with_capacity(placements.len());
    let mut adjacency: BTreeMap<DisplayId, Vec<usize>> = BTreeMap::new();
    for requested in placements {
        let (Some(&child), Some(&parent)) =
            (sizes.get(&requested.display), sizes.get(&requested.parent))
        else {
            return failure(
                "A placement refers to an unknown display",
                vec![requested.display.clone(), requested.parent.clone()],
            );
        };
        if requested.display == requested.parent {
            return failure(
                "A display cannot be placed relative to itself",
                vec![requested.display.clone()],
            );
        }
        if i64::from(requested.offset).abs() > i64::from(MAXIMUM_COORDINATE) {
            return failure(
                "A placement offset is outside the supported range",
                vec![requested.display.clone()],
            );
        }
        let mut placement = requested.clone();
        placement.offset = normalized_offset(
            placement.offset,
            placement.edge,
            child,
            parent,
            minimum_shared_edge,
        );
        let index = normalized.len();
        adjacency
            .entry(placement.display.clone())
            .or_default()
            .push(index);
        adjacency
            .entry(placement.parent.clone())
            .or_default()
            .push(index);
        normalized.push(placement);
    }
    let mut origins = BTreeMap::from([(primary.clone(), (0i64, 0i64))]);
    let mut pending = VecDeque::from([primary.clone()]);
    while let Some(current) = pending.pop_front() {
        let Some(edges) = adjacency.get(&current) else {
            continue;
        };
        for &index in edges {
            let edge = &normalized[index];
            let forward = edge.parent == current;
            let next = if forward { &edge.display } else { &edge.parent };
            if origins.contains_key(next) {
                continue;
            }
            let direction = if forward {
                edge.edge
            } else {
                opposite(edge.edge)
            };
            let offset = if forward { edge.offset } else { -edge.offset };
            let (x, y) = origins[&current];
            let origin = child_origin(x, y, sizes[&current], sizes[next], direction, offset);
            origins.insert(next.clone(), origin);
            pending.push_back(next.clone());
        }
    }
    if origins.len() != sizes.len() {
        return failure("The placement graph is disconnected or cyclic", vec![]);
    }
    let mut bounds = BTreeMap::new();
    for (i, (id, &(x, y))) in origins.iter().enumerate() {
        let size = sizes[id];
        let right = x + i64::from(size.width);
        let bottom = y + i64::from(size.height);
        let max = i64::from(MAXIMUM_COORDINATE);
        if [x, y, right, bottom].iter().any(|n| n.abs() > max) {
            return failure(
                "The resolved layout is outside the supported range",
                vec![id.clone()],
            );
        }
        for (other, &(ox, oy)) in origins.iter().skip(i + 1) {
            let other_size = sizes[other];
            if x < ox + i64::from(other_size.width)
                && ox < right
                && y < oy + i64::from(other_size.height)
                && oy < bottom
            {
                return failure(
                    "Displays overlap after resolving the layout",
                    vec![id.clone(), other.clone()],
                );
            }
        }
        bounds.insert(
            id.clone(),
            Rect::new(x as i32, y as i32, size.width, size.height),
        );
    }
    LayoutResult {
        succeeded: true,
        error: DisplayError::default(),
        bounds,
        placements: normalized,
    }
}
