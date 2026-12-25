// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::shell::shell_popup_geometry::place_popup;
use lawn_toolkit::{
    base::geometry::{Point, Rect, Size},
    ui::{
        geometry::{PointF, RectF},
        popup_placement::{PopupAnchor, PopupPlacement},
    },
};
#[test]
fn source_popup_rounding_and_unconstrained_parent_geometry() {
    let placement = PopupPlacement {
        anchor_rect: RectF {
            x: 20.4,
            y: 25.6,
            width: 10.8,
            height: 0.2,
        },
        anchor: PopupAnchor::BottomRight,
        gravity: PopupAnchor::BottomRight,
        offset: PointF { x: 0.6, y: -0.6 },
        slide: false,
        flip_x: false,
        flip_y: false,
        resize: false,
    };
    // source rounds both edges independently and clamps anchor to one pixel.
    let actual = place_popup(
        placement,
        Size::new(100, 30),
        Rect::new(0, 0, 50, 50),
        Point::new(1000, 80),
    );
    assert_eq!(actual, Rect::new(32, 26, 100, 30));
}
#[test]
fn source_popup_flip_uses_work_area_relative_to_parent_origin() {
    let placement = PopupPlacement {
        anchor_rect: RectF {
            x: 10.,
            y: 10.,
            width: 20.,
            height: 20.,
        },
        anchor: PopupAnchor::BottomRight,
        gravity: PopupAnchor::BottomRight,
        offset: PointF::default(),
        slide: true,
        flip_x: true,
        flip_y: true,
        resize: false,
    };
    let actual = place_popup(
        placement,
        Size::new(80, 50),
        Rect::new(0, 0, 200, 150),
        Point::new(160, 110),
    );
    // Work-area right/bottom in parent coordinates = 40; flip around anchor.
    assert_eq!(actual, Rect::new(-70, -40, 80, 50));
}
