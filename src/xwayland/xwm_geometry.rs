// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Coordinate and ICCCM placement helpers from src/xwayland/xwm.cpp.
use crate::wm::types::{Insets, InsetsExt};
use lawn_toolkit::base::{
    geometry::{Point, Rect, Size, round_to_int},
    region::Region,
};
use x11rb::protocol::xproto::Gravity;
pub struct Coordinates {
    pub origin: Point,
    pub scale: f64,
}
impl Coordinates {
    pub fn from_x(&self, p: Point) -> Point {
        Point::new(
            round_to_int(f64::from(p.x) / self.scale),
            round_to_int(f64::from(p.y) / self.scale),
        ) + self.origin
    }
    pub fn to_x(&self, p: Point) -> Point {
        let p = p - self.origin;
        Point::new(
            round_to_int(f64::from(p.x) * self.scale),
            round_to_int(f64::from(p.y) * self.scale),
        )
    }
    pub fn size_from_x(&self, s: Size) -> Size {
        Size::new(
            round_to_int(f64::from(s.width) / self.scale).max(1),
            round_to_int(f64::from(s.height) / self.scale).max(1),
        )
    }
    pub fn size_to_x(&self, s: Size) -> Size {
        Size::new(
            round_to_int(f64::from(s.width) * self.scale).max(1),
            round_to_int(f64::from(s.height) * self.scale).max(1),
        )
    }
    pub fn body_from_x(&self, r: Rect, extents: Insets) -> Rect {
        let body = extents.inset_rect(r);
        Rect::from_origin_size(self.from_x(body.top_left()), self.size_from_x(body.size()))
    }
    pub fn body_to_x(&self, r: Rect, extents: Insets) -> Rect {
        extents.outset_rect(Rect::from_origin_size(
            self.to_x(r.top_left()),
            self.size_to_x(r.size()),
        ))
    }
    pub fn hint_from_x(&self, s: Size, extents: Insets) -> Size {
        self.size_from_x(extents.inset_size(s))
    }
    pub fn exterior(&self, i: Insets) -> Insets {
        let x = |v| round_to_int(f64::from(v) / self.scale);
        Insets::new(x(i.left), x(i.top), x(i.right), x(i.bottom))
    }
    pub fn region_from_x(&self, input: &Region) -> Region {
        if self.scale == 1. {
            return input.clone();
        }
        let mut r = Region::default();
        for rect in input {
            let floor = |v| (f64::from(v) / self.scale).floor() as i32;
            let ceil = |v| (f64::from(v) / self.scale).ceil() as i32;
            r += Region::from(Rect::from_edges(
                floor(rect.x()),
                floor(rect.y()),
                ceil(rect.right()),
                ceil(rect.bottom()),
            ));
        }
        r
    }
}
pub fn content_position_for_gravity(p: Point, g: u32, i: Insets) -> Point {
    let mid_x = (i.left - i.right) / 2;
    let mid_y = (i.top - i.bottom) / 2;
    let (dx, dy) = match g {
        v if v == u32::from(Gravity::STATIC) => (0, 0),
        v if v == u32::from(Gravity::NORTH) => (mid_x, i.top),
        v if v == u32::from(Gravity::NORTH_EAST) => (-i.right, i.top),
        v if v == u32::from(Gravity::WEST) => (i.left, mid_y),
        v if v == u32::from(Gravity::CENTER) => (mid_x, mid_y),
        v if v == u32::from(Gravity::EAST) => (-i.right, mid_y),
        v if v == u32::from(Gravity::SOUTH_WEST) => (i.left, -i.bottom),
        v if v == u32::from(Gravity::SOUTH) => (mid_x, -i.bottom),
        v if v == u32::from(Gravity::SOUTH_EAST) => (-i.right, -i.bottom),
        _ => (i.left, i.top),
    };
    p + Point::new(dx, dy)
}
/// increment is >= 1 once the original WM_NORMAL_HINTS parser accepts it.
pub fn constrained_extent(
    value: i32,
    base: i32,
    increment: std::num::NonZeroU32,
    min: i32,
    max: i32,
) -> i32 {
    let low = i64::from(min.clamp(1, 65535));
    let high = if max > 0 {
        i64::from(max).clamp(low, 65535)
    } else {
        65535
    };
    let value = i64::from(value).clamp(low, high);
    let base = i64::from(base);
    let inc = i64::from(increment.get());
    let mut fitted = base + (value - base) / inc * inc;
    if fitted < low {
        fitted += (low - fitted + inc - 1) / inc * inc
    }
    if fitted > high {
        fitted -= (fitted - high + inc - 1) / inc * inc
    }
    fitted.clamp(low, high) as i32
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn negative_origins_and_client_shadows_are_in_the_correct_coordinate_space() {
        let c = Coordinates {
            origin: Point::new(-1920, -40),
            scale: 1.5,
        };
        assert_eq!(c.from_x(Point::new(-3, 6)), Point::new(-1922, -36));
        assert_eq!(c.to_x(Point::new(-1921, -39)), Point::new(-2, 2));
        let i = Insets::new(6, 3, 9, 12);
        let actual = Rect::new(30, 15, 165, 105);
        let logical = Rect::new(-1896, -28, 100, 60);
        assert_eq!(c.body_from_x(actual, i), logical);
        assert_eq!(c.body_to_x(logical, i), actual);
        assert_eq!(c.exterior(i), Insets::new(4, 2, 6, 8));
        assert_eq!(c.hint_from_x(Size::new(2, 2), i), Size::new(1, 1));
        let region = Region::from(Rect::new(-2, -1, 4, 5));
        assert_eq!(
            c.region_from_x(&region).bounding_rect(),
            Rect::new(-2, -1, 4, 4)
        );
    }
    #[test]
    fn all_gravities_and_icccm_integer_increments_match_source() {
        let i = Insets::new(3, 5, 8, 10);
        let p = Point::new(9, 11);
        for (g, (x, y)) in [
            (1, (3, 5)),
            (2, (-2, 5)),
            (3, (-8, 5)),
            (4, (3, -2)),
            (5, (-2, -2)),
            (6, (-8, -2)),
            (7, (3, -10)),
            (8, (-2, -10)),
            (9, (-8, -10)),
            (10, (0, 0)),
            (555, (3, 5)),
        ] {
            assert_eq!(content_position_for_gravity(p, g, i), p + Point::new(x, y));
        }
        let step = std::num::NonZeroU32::new(7).unwrap();
        for (v, base, min, max, want) in [
            (25, 3, 10, 60, 24),
            (2, 3, 11, 60, 17),
            (92, 3, 11, 52, 52),
            (8, 30, 1, 0, 9),
            (400, 0, 19, 20, 19),
            (0, 0, -4, 1, 1),
        ] {
            assert_eq!(constrained_extent(v, base, step, min, max), want);
        }
    }
}
