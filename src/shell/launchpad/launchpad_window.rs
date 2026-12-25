// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Geometry of source LaunchpadWindow. ShellWindow/native UI owner not altered.
use crate::shell::dock::dock_settings::Direction;
use lawn_toolkit::base::geometry::{Rect, Size};
#[derive(Clone, Debug, PartialEq)]
pub struct Placement {
    pub panel: Rect,
    pub available_local: Rect,
    pub wallpaper_pixels: Size,
}
pub fn compute_placement(available: Rect, dock: Rect, side: Direction, scale: f64) -> Placement {
    let mut room = available;
    if room.intersects(dock) {
        match side {
            Direction::Bottom => room.set_bottom(dock.top()),
            Direction::Left => room.set_left(dock.right()),
            Direction::Right => room.set_right(dock.left()),
            _ => (),
        }
    }
    if room.is_empty() {
        room = available;
    }
    let gap = 12.min(room.width() / 10).min(room.height() / 10);
    room = room.adjusted(gap, gap, -gap, -gap);
    let w = room.width().clamp(1, 800);
    let h = room.height().clamp(1, 500);
    let x = match side {
        Direction::Left => room.left(),
        Direction::Right => room.right() - w,
        _ => room.x() + (room.width() - w) / 2,
    };
    let y = if side == Direction::Bottom {
        room.bottom() - h
    } else {
        room.y() + (room.height() - h) / 2
    };
    Placement {
        panel: Rect::new(x, y, w, h),
        available_local: available.translated(-x, -y),
        wallpaper_pixels: Size::new(
            (w as f64 * scale).ceil().max(1.) as i32,
            (h as f64 * scale).ceil().max(1.) as i32,
        ),
    }
}
pub fn should_deactivate(
    active: bool,
    shown: bool,
    dragging: bool,
    menu_open: bool,
    capture_visible: bool,
) -> bool {
    !active && shown && !dragging && !menu_open && !capture_visible
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn card_sits_near_dock_without_double_reserving_area() {
        let a = Rect::new(0, 28, 1440, 872);
        for (side, dock, expected) in [
            (
                Direction::Bottom,
                Rect::new(320, 826, 800, 62),
                Rect::new(320, 314, 800, 500),
            ),
            (
                Direction::Left,
                Rect::new(12, 160, 60, 400),
                Rect::new(84, 214, 800, 500),
            ),
            (
                Direction::Right,
                Rect::new(1368, 160, 60, 400),
                Rect::new(556, 214, 800, 500),
            ),
        ] {
            let p = compute_placement(a, dock, side, 1.5);
            assert_eq!(p.panel, expected);
            assert!(a.contains_rect(p.panel));
            assert_eq!(p.wallpaper_pixels, Size::new(1200, 750));
        }
        let a = Rect::new(-100, 12, 380, 338);
        let p = compute_placement(a, Rect::new(-100, 350, 380, 40), Direction::Bottom, 1.25);
        assert!(a.contains_rect(p.panel));
        assert_eq!(p.panel.bottom(), 338);
        assert!(should_deactivate(false, true, false, false, false));
        assert!(!should_deactivate(false, true, true, false, false));
        assert!(!should_deactivate(false, true, false, true, false));
        assert!(!should_deactivate(false, true, false, false, true));
    }
}
