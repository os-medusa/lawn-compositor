// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::types::{ResizeEdge, center_pixel};
use crate::render::rounded_shape::{RoundedShape, corner_extent};
use lawn_toolkit::base::geometry::{Point, PointF, Rect};
pub const RESIZE_OUTSIDE_BOUNDS_SIZE: i32 = 6;
pub const RESIZE_OUTSIDE_BOUNDS_SCALE_FOR_TOUCH: i32 = 5;
pub const RESIZE_INSIDE_BOUNDS_SIZE: i32 = 1;
pub const RESIZE_AREA_CORNER_SIZE: i32 = 16;

fn edge_for(left: bool, right: bool, top: bool, bottom: bool) -> ResizeEdge {
    use ResizeEdge::*;
    match (left, right, top, bottom) {
        (true, _, true, _) => TopLeft,
        (_, true, true, _) => TopRight,
        (true, _, _, true) => BottomLeft,
        (_, true, _, true) => BottomRight,
        (_, _, true, _) => Top,
        (_, _, _, true) => Bottom,
        (true, _, _, _) => Left,
        (_, true, _, _) => Right,
        _ => None,
    }
}
fn is_corner(edge: ResizeEdge) -> bool {
    matches!(
        edge,
        ResizeEdge::TopLeft
            | ResizeEdge::TopRight
            | ResizeEdge::BottomLeft
            | ResizeEdge::BottomRight
    )
}
/// Source resizeEdgeFor. Caller bounds the exterior. Uses the same signed
/// rounded shape distance as rendering, sampled at the pixel center.
pub fn resize_edge_for(
    shape: &RoundedShape,
    frame: Rect,
    point: Point,
    inside: i32,
    corner: i32,
) -> ResizeEdge {
    if shape.distance(PointF::from(point) + PointF::new(0.5, 0.5)) <= -f64::from(inside) {
        return ResizeEdge::None;
    }
    let reach =
        |radius, half_size| corner.max(corner_extent(radius, half_size).ceil() as i32 + inside);
    let cx = reach(
        shape.radius * shape.radius_scale.width,
        shape.bounds.width() / 2.,
    );
    let cy = reach(
        shape.radius * shape.radius_scale.height,
        shape.bounds.height() / 2.,
    );
    let near_left = point.x < frame.x() + cx;
    let near_right = point.x >= frame.right() - cx;
    let near_top = point.y < frame.y() + cy;
    let near_bottom = point.y >= frame.bottom() - cy;
    if (near_left || near_right) && (near_top || near_bottom) {
        let center = center_pixel(frame);
        let left = point.x <= center.x;
        let top = point.y <= center.y;
        return edge_for(left, !left, top, !top);
    }
    edge_for(
        point.x < frame.x() + inside,
        point.x >= frame.right() - inside,
        point.y < frame.y() + inside,
        point.y >= frame.bottom() - inside,
    )
}

/// Geometry portion of original serverResizeEdgeAt after the Window eligibility
/// checks and visual evaluation. Window's eventual caller supplies the original
/// local point and all-edges policy (serverResize or maximized).
pub fn server_resize_edge_for_shape(
    shape: &RoundedShape,
    point: Point,
    all_edges: bool,
    touch: bool,
) -> ResizeEdge {
    if !all_edges && shape.radius <= 0. {
        return ResizeEdge::None;
    }
    let body = shape.bounds.to_enclosing_rect();
    let outside = if touch {
        RESIZE_OUTSIDE_BOUNDS_SIZE * RESIZE_OUTSIDE_BOUNDS_SCALE_FOR_TOUCH
    } else {
        RESIZE_OUTSIDE_BOUNDS_SIZE
    };
    if !body
        .adjusted(-outside, -outside, outside, outside)
        .contains(point)
    {
        return ResizeEdge::None;
    }
    let edge = resize_edge_for(
        shape,
        body,
        point,
        RESIZE_INSIDE_BOUNDS_SIZE,
        RESIZE_AREA_CORNER_SIZE,
    );
    if all_edges || is_corner(edge) {
        edge
    } else {
        ResizeEdge::None
    }
}
