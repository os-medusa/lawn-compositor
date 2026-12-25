// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Original ShellWindow::placePopup, reusing the real XDG positioner.
use crate::wayland::protocols::xdg_positioner::WaylandPositioner;
use lawn_toolkit::{
    base::geometry::{Point, Rect, Size},
    ui::popup_placement::PopupPlacement,
};
const UNBOUNDED: i32 = 1 << 24;
pub fn place_popup(
    placement: PopupPlacement,
    size: Size,
    work_area: Rect,
    parent_origin: Point,
) -> Rect {
    let mut positioner = WaylandPositioner::default();
    positioner.set_size(size);
    let r = placement.anchor_rect;
    let left = r.x.round() as i32;
    let top = r.y.round() as i32;
    let right = (r.x + r.width).round() as i32;
    let bottom = (r.y + r.height).round() as i32;
    positioner.set_anchor_rect(Rect::new(
        left,
        top,
        (right - left).max(1),
        (bottom - top).max(1),
    ));
    positioner.set_anchor(placement.anchor as u32);
    positioner.set_gravity(placement.gravity as u32);
    let mut adjustment = 0;
    if placement.slide {
        adjustment |= 1 | 2;
    }
    if placement.flip_x {
        adjustment |= 4;
    }
    if placement.flip_y {
        adjustment |= 8;
    }
    if placement.resize {
        adjustment |= 16 | 32;
    }
    positioner.set_adjustment(adjustment);
    positioner.set_offset(Point::new(
        placement.offset.x.round() as i32,
        placement.offset.y.round() as i32,
    ));
    let work = if adjustment == 0 {
        Rect::new(-UNBOUNDED, -UNBOUNDED, 2 * UNBOUNDED, 2 * UNBOUNDED)
    } else {
        work_area.translated(-parent_origin.x, -parent_origin.y)
    };
    positioner.calculate_bounds(work).to_rect()
}
