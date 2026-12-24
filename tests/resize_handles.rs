// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use ResizeEdge::*;
use lawn_compositor::{
    input::cursor_shape::CursorShape,
    render::rounded_shape::RoundedShape,
    wm::{
        resize_cursor::resize_cursor,
        resize_handles::{resize_edge_for, server_resize_edge_for_shape},
        types::ResizeEdge,
    },
};
use lawn_toolkit::base::geometry::{Point, Rect, RectF, SizeF};
fn point(x: i32, y: i32) -> Point {
    Point::new(x, y)
}
fn shape(rect: Rect, radius: f64) -> RoundedShape {
    RoundedShape {
        bounds: RectF::from(rect),
        radius,
        ..Default::default()
    }
}
#[test]
fn source_resize_edges_sample_pixel_center_and_reject_interior() {
    let rect = Rect::new(0, 0, 100, 80);
    let s = shape(rect, 0.);
    for (x, y, expected) in [
        (0, 40, Left),
        (99, 40, Right),
        (50, 0, Top),
        (50, 79, Bottom),
        (1, 40, None),
        (98, 40, None),
        (50, 1, None),
        (50, 78, None),
        (10, 0, TopLeft),
        (16, 0, Top),
        (90, 79, BottomRight),
        (0, 79, BottomLeft),
        (99, 0, TopRight),
        (-1, 40, Left),
    ] {
        assert_eq!(
            resize_edge_for(&s, rect, point(x, y), 1, 16),
            expected,
            "{x} {y}"
        );
    }
}
#[test]
fn source_overlapping_corner_ranges_choose_center_pixel_quadrant() {
    let rect = Rect::new(0, 0, 12, 12);
    let s = shape(rect, 0.);
    for (x, y, edge) in [
        (5, 0, TopLeft),
        (6, 0, TopRight),
        (0, 5, TopLeft),
        (0, 6, BottomLeft),
        (11, 5, TopRight),
        (11, 6, BottomRight),
        (5, 11, BottomLeft),
        (6, 11, BottomRight),
    ] {
        assert_eq!(resize_edge_for(&s, rect, point(x, y), 1, 16), edge);
    }
}
#[test]
fn source_rounded_shape_uses_scaled_arc_extent_and_only_corners_without_server_resize() {
    let rect = Rect::new(0, 0, 100, 80);
    let s = RoundedShape {
        radius_scale: SizeF::new(1.5, 0.5),
        ..shape(rect, 18.)
    };
    assert_eq!(resize_edge_for(&s, rect, point(21, 0), 1, 16), TopLeft);
    assert_eq!(resize_edge_for(&s, rect, point(50, 0), 1, 16), Top);
    assert_eq!(
        server_resize_edge_for_shape(&s, point(0, 0), false, false),
        TopLeft
    );
    assert_eq!(
        server_resize_edge_for_shape(&s, point(50, 0), false, false),
        None
    );
    assert_eq!(
        server_resize_edge_for_shape(&s, point(50, 0), true, false),
        Top
    );
    let flat = shape(rect, 0.);
    assert_eq!(
        server_resize_edge_for_shape(&flat, point(0, 0), false, false),
        None
    );
}
#[test]
fn source_server_resize_exterior_mouse_and_touch_are_bounded() {
    let s = shape(Rect::new(10, 20, 100, 80), 10.);
    for (x, y, all, touch, expected) in [
        (4, 60, true, false, Left),
        (3, 60, true, false, None),
        (115, 60, true, false, Right),
        (116, 60, true, false, None),
        (-20, 60, true, true, Left),
        (-21, 60, true, true, None),
        (139, 60, true, true, Right),
        (140, 60, true, true, None),
        (4, 60, false, false, None),
        (10, 20, false, false, TopLeft),
    ] {
        assert_eq!(
            server_resize_edge_for_shape(&s, point(x, y), all, touch),
            expected,
            "{x} {y}"
        );
    }
}
#[test]
fn source_resize_cursor_mapping_and_wire_order() {
    use CursorShape::*;
    for (edge, expected) in [
        (ResizeEdge::None, Default),
        (Top, NsResize),
        (Bottom, NsResize),
        (Left, EwResize),
        (Right, EwResize),
        (TopLeft, NwseResize),
        (BottomRight, NwseResize),
        (TopRight, NeswResize),
        (BottomLeft, NeswResize),
    ] {
        assert_eq!(resize_cursor(edge), expected);
    }
    assert_eq!(Hidden as u32, 0);
    assert_eq!(Default as u32, 1);
    assert_eq!(EwResize as u32, 26);
    assert_eq!(NwseResize as u32, 29);
    assert_eq!(ZoomOut as u32, 34);
}
