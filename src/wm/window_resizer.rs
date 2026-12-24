// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Modelled on chromium/src/ash/wm/window_resizer.* and
// default_window_resizer.* (revision 7acd40ddefff49c9d36144999aafdbb674dbd07a).
use super::{
    placement::adjust_bounds_to_ensure_minimum_visibility, types::ResizeEdge, window::Window,
};
use crate::compositor::sub_surface::SurfaceHierarchy;
use lawn_toolkit::base::geometry::{Point, PointF, Rect, Size};
use std::{
    cell::Cell,
    rc::{Rc, Weak},
};
const RESTORE_DRAG_THRESHOLD: f64 = 5.;
pub struct WindowResizer {
    window: Weak<Window>,
    edge: ResizeEdge,
    initial_location: PointF,
    initial_bounds: Rect,
    restore_bounds: Rect,
    work_area: Cell<Rect>,
    visible_area: Cell<Rect>,
    moved: Cell<bool>,
}
impl WindowResizer {
    pub fn new(
        window: Option<&Window>,
        start: PointF,
        edge: ResizeEdge,
        work: Rect,
        restore: Rect,
        visible: Rect,
    ) -> Self {
        Self {
            window: window.map(Window::reference).unwrap_or_default(),
            edge: if window.is_some_and(Window::is_resizable) {
                edge
            } else {
                ResizeEdge::None
            },
            initial_location: start,
            initial_bounds: window.map(Window::bounds).unwrap_or_default(),
            restore_bounds: if edge == ResizeEdge::None {
                restore
            } else {
                Rect::default()
            },
            work_area: Cell::new(work),
            visible_area: Cell::new(if visible.is_empty() { work } else { visible }),
            moved: Cell::new(false),
        }
    }
    pub fn window(&self) -> Option<Rc<Window>> {
        self.window.upgrade()
    }
    pub fn edge(&self) -> ResizeEdge {
        self.edge
    }
    pub fn is_resize(&self) -> bool {
        self.edge != ResizeEdge::None
    }
    pub fn initial_bounds(&self) -> Rect {
        self.initial_bounds
    }
    pub fn restore_bounds(&self) -> Rect {
        self.restore_bounds
    }
    pub fn has_moved_or_resized(&self) -> bool {
        self.moved.get()
    }
    pub fn set_areas(&self, work: Rect, visible: Rect) {
        self.work_area.set(work);
        self.visible_area
            .set(if visible.is_empty() { work } else { visible });
    }
    fn width_for_drag(&self, w: &Window, delta: &mut i32) -> i32 {
        let mut width = self.initial_bounds.width();
        if !self.edge.changes_width() {
            return width;
        }
        let multiplier = if self.edge.is_right() { 1i32 } else { -1 };
        width = width.saturating_add(multiplier.saturating_mul(*delta));
        let min = w.minimum_outer_size().width.max(1);
        if width < min {
            width = min;
            *delta = (-multiplier).saturating_mul(self.initial_bounds.width().saturating_sub(min));
        }
        let area = self.work_area.get();
        let mut max = if area.is_empty() { width } else { area.width() };
        if !area.is_empty() {
            let left = self.initial_bounds.x();
            let right = self.initial_bounds.right();
            if self.edge.is_right() && right <= area.right() {
                max = max.min(area.right().saturating_sub(left));
            } else if !self.edge.is_right() && left >= area.left() {
                max = max.min(right.saturating_sub(area.left()));
            }
        }
        let window_max = w.maximum_outer_size().width;
        if window_max > 0 {
            max = max.min(window_max);
        }
        max = max.max(min);
        if width > max {
            width = max;
            *delta = (-multiplier).saturating_mul(self.initial_bounds.width().saturating_sub(max));
        }
        width
    }
    fn height_for_drag(&self, w: &Window, delta: &mut i32) -> i32 {
        let mut height = self.initial_bounds.height();
        if !self.edge.changes_height() {
            return height;
        }
        let multiplier = if self.edge.is_bottom() { 1i32 } else { -1 };
        height = height.saturating_add(multiplier.saturating_mul(*delta));
        let min = w.minimum_outer_size().height.max(1);
        if height < min {
            height = min;
            *delta = (-multiplier).saturating_mul(self.initial_bounds.height().saturating_sub(min));
        }
        let area = self.work_area.get();
        let mut max = if area.is_empty() {
            height
        } else {
            area.height()
        };
        if !area.is_empty() {
            let top = self.initial_bounds.y();
            let bottom = self.initial_bounds.bottom();
            if self.edge.is_bottom() && bottom <= area.bottom() {
                max = max.min(area.bottom().saturating_sub(top));
            } else if !self.edge.is_bottom() && top >= area.top() {
                max = max.min(bottom.saturating_sub(area.top()));
            }
        }
        let window_max = w.maximum_outer_size().height;
        if window_max > 0 {
            max = max.min(window_max);
        }
        max = max.max(min);
        if height > max {
            height = max;
            *delta = (-multiplier).saturating_mul(self.initial_bounds.height().saturating_sub(max));
        }
        height
    }
    pub fn calculate_bounds_for_drag(&self, location: PointF) -> Rect {
        let Some(w) = self.window() else {
            return self.initial_bounds;
        };
        let mut delta_x = (location.x - self.initial_location.x).round() as i32;
        let mut delta_y = (location.y - self.initial_location.y).round() as i32;
        let mut size = Size::new(
            self.width_for_drag(&w, &mut delta_x),
            self.height_for_drag(&w, &mut delta_y),
        );
        let mut origin = self.initial_bounds.top_left();
        if !self.is_resize() {
            size = w.bounds().size();
            origin = Point::new(
                origin.x.saturating_add(delta_x),
                origin.y.saturating_add(delta_y),
            );
            if !self.restore_bounds.is_empty() && !self.initial_bounds.is_empty() {
                size = self.restore_bounds.size();
                let ratio = (self.initial_location.x - f64::from(self.initial_bounds.x()))
                    / f64::from(self.initial_bounds.width());
                origin.x = (location.x - ratio * f64::from(size.width)).round() as i32;
            }
        } else {
            if self.edge.is_left() {
                origin.x = origin.x.saturating_add(delta_x);
            }
            if self.edge.is_top() {
                origin.y = origin.y.saturating_add(delta_y);
            }
        }
        let mut bounds = Rect::from_origin_size(origin, size);
        adjust_bounds_to_ensure_minimum_visibility(
            self.visible_area.get(),
            &mut bounds,
            self.work_area.get(),
            false,
        );
        bounds
    }
    pub fn drag(&self, t: &mut SurfaceHierarchy, location: PointF) {
        let Some(w) = self.window() else {
            return;
        };
        if !self.moved.get()
            && !self.restore_bounds.is_empty()
            && (location - self.initial_location).length() < RESTORE_DRAG_THRESHOLD
        {
            return;
        }
        let bounds = self.calculate_bounds_for_drag(location);
        if bounds == w.bounds() {
            return;
        }
        self.moved.set(true);
        w.set_bounds(t, bounds);
    }
    pub fn complete_drag(&self) {}
    pub fn revert_drag(&self, t: &mut SurfaceHierarchy) {
        if self.moved.get() {
            if let Some(w) = self.window() {
                w.set_bounds(t, self.initial_bounds);
            }
        }
    }
}
