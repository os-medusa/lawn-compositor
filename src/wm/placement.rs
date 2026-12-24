// Copyright 2013 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/wm/window_positioning_utils.{h,cc}
//           chromium/src/ui/views/widget/native_widget_aura.cc (CenterWindow)
//           chromium/src/ui/gfx/geometry/rect.cc (AdjustToFit)
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use lawn_toolkit::base::geometry::{Point, Rect, Size};
pub const MINIMUM_ON_SCREEN_AREA: i32 = 30;
pub fn adjust_bounds_smaller_than(max: Size, bounds: &mut Rect) {
    bounds.set_width(bounds.width().min(max.width));
    bounds.set_height(bounds.height().min(max.height));
}
pub fn adjust_bounds_to_ensure_minimum_visibility(
    visible: Rect,
    bounds: &mut Rect,
    grab: Rect,
    resizable: bool,
) {
    if visible.is_empty() {
        return;
    }
    if resizable {
        adjust_bounds_smaller_than(
            if grab.is_empty() {
                visible.size()
            } else {
                grab.size()
            },
            bounds,
        );
    }
    let min_width = MINIMUM_ON_SCREEN_AREA.min(visible.width());
    let min_height = MINIMUM_ON_SCREEN_AREA.min(visible.height());
    let grab_bottom = if grab.is_empty() {
        visible.bottom()
    } else {
        visible.bottom().min(grab.bottom())
    };
    if bounds.right() < visible.left() + min_width {
        bounds.move_left(visible.left() + bounds.width().min(min_width) - bounds.width());
    } else if bounds.x() > visible.right() - min_width {
        bounds.move_left(visible.right() - bounds.width().min(min_width));
    }
    if bounds.bottom() < visible.top() + min_height {
        bounds.move_top(visible.top() + bounds.height().min(min_height) - bounds.height());
    } else if bounds.y() > grab_bottom - min_height {
        bounds.move_top(grab_bottom - bounds.height().min(min_height));
    }
    if bounds.y() < visible.top() {
        bounds.move_top(visible.top());
    }
}
fn adjust_axis(area_origin: i32, area_size: i32, origin: i32, size: i32) -> (i32, i32) {
    let size = area_size.min(size);
    let origin = if origin < area_origin {
        area_origin
    } else {
        (area_origin + area_size).min(origin + size) - size
    };
    (origin, size)
}
pub fn adjust_bounds_to_fit(area: Rect, bounds: &mut Rect) {
    let (x, w) = adjust_axis(area.x(), area.width(), bounds.x(), bounds.width());
    let (y, h) = adjust_axis(area.y(), area.height(), bounds.y(), bounds.height());
    *bounds = Rect::new(x, y, w, h);
}
#[derive(Default)]
pub struct Placement;
impl Placement {
    pub fn place(&self, requested: Size, work: Rect) -> Rect {
        let mut bounds =
            Rect::from_origin_size(work.top_left(), requested.expanded_to(Size::new(1, 1)));
        if !work.is_empty() {
            adjust_bounds_smaller_than(work.size(), &mut bounds);
            bounds.move_top_left(
                work.top_left()
                    + Point::new(
                        (work.width() - bounds.width()) / 2,
                        (work.height() - bounds.height()) / 2,
                    ),
            );
        }
        bounds
    }
    pub fn place_transient(
        &self,
        requested: Size,
        parent: Rect,
        parent_top_inset: i32,
        work: Rect,
    ) -> Rect {
        let size = requested.expanded_to(Size::new(1, 1));
        let area = if parent.height() >= size.height || parent.width() >= size.width {
            parent.adjusted(0, parent_top_inset, 0, 0)
        } else {
            work
        };
        let mut bounds = Rect::new(
            area.x() + (area.width() - size.width) / 2,
            area.y() + (area.height() - size.height) / 2,
            size.width,
            size.height,
        );
        if !work.is_empty() {
            adjust_bounds_to_fit(work, &mut bounds);
        }
        bounds
    }
}
