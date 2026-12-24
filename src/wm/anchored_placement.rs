// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::placement::adjust_bounds_smaller_than;
use crate::compositor::surface::{PlacementAnchor, PlacementEdge};
use lawn_toolkit::base::geometry::{Rect, Size};
fn horizontal(edge: PlacementEdge) -> i32 {
    match edge {
        PlacementEdge::Left | PlacementEdge::TopLeft | PlacementEdge::BottomLeft => -1,
        PlacementEdge::Right | PlacementEdge::TopRight | PlacementEdge::BottomRight => 1,
        _ => 0,
    }
}
fn vertical(edge: PlacementEdge) -> i32 {
    match edge {
        PlacementEdge::Top | PlacementEdge::TopLeft | PlacementEdge::TopRight => -1,
        PlacementEdge::Bottom | PlacementEdge::BottomLeft | PlacementEdge::BottomRight => 1,
        _ => 0,
    }
}
fn start_on_axis(
    anchor_start: i32,
    anchor_end: i32,
    anchor: i32,
    gravity: i32,
    length: i32,
) -> i32 {
    let point = if anchor < 0 {
        anchor_start
    } else if anchor > 0 {
        anchor_end
    } else {
        (anchor_start + anchor_end) / 2
    };
    if gravity > 0 {
        point
    } else if gravity < 0 {
        point - length
    } else {
        point - length / 2
    }
}
fn place_on_axis(
    anchor_start: i32,
    anchor_end: i32,
    anchor: i32,
    gravity: i32,
    length: i32,
    area_start: i32,
    area_end: i32,
) -> i32 {
    let fits = |start| start >= area_start && start + length <= area_end;
    let mut start = start_on_axis(anchor_start, anchor_end, anchor, gravity, length);
    if !fits(start) {
        let flipped = start_on_axis(anchor_start, anchor_end, -anchor, -gravity, length);
        if fits(flipped) {
            start = flipped;
        }
    }
    area_start.max(start.min(area_end - length))
}
pub fn place_at_anchor(size: Size, anchor: &PlacementAnchor, work: Rect) -> Rect {
    let mut bounds = Rect::from(size);
    adjust_bounds_smaller_than(work.size(), &mut bounds);
    let rect = anchor.rect;
    bounds.move_to(
        place_on_axis(
            rect.left(),
            rect.right(),
            horizontal(anchor.anchor),
            horizontal(anchor.gravity),
            bounds.width(),
            work.left(),
            work.right(),
        ),
        place_on_axis(
            rect.top(),
            rect.bottom(),
            vertical(anchor.anchor),
            vertical(anchor.gravity),
            bounds.height(),
            work.top(),
            work.bottom(),
        ),
    );
    bounds
}
