// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

/// Source raster.h corner policy, shared by decoration assets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Corners {
    pub top_left: bool,
    pub top_right: bool,
    pub bottom_left: bool,
    pub bottom_right: bool,
}
impl Default for Corners {
    fn default() -> Self {
        Self::all()
    }
}
impl Corners {
    pub const fn all() -> Self {
        Self {
            top_left: true,
            top_right: true,
            bottom_left: true,
            bottom_right: true,
        }
    }
    pub const fn top() -> Self {
        Self {
            bottom_left: false,
            bottom_right: false,
            ..Self::all()
        }
    }
}

use crate::render::{
    renderer::Color,
    rounded_shape::{RoundedShape, continuous_corner_extent},
};
use lawn_toolkit::{
    base::geometry::{PointF, Rect, RectF, Size},
    ui::bitmap::{Bitmap, Format},
};
/// The original premultiplied RGBA asset, backed by the existing Toolkit
/// bitmap storage. Its four-by-four coverage must not be replaced by a
/// different AA engine.
pub struct Image {
    size: Size,
    bitmap: Bitmap<'static>,
}
impl Image {
    pub fn new(size: Size) -> Self {
        Self {
            size,
            bitmap: Bitmap::new(size.width, size.height, Format::Rgba8888Premultiplied),
        }
    }
    pub fn size(&self) -> Size {
        self.size
    }
    pub fn stride(&self) -> i32 {
        self.size.width * 4
    }
    pub fn bits(&self) -> &[u8] {
        self.bitmap.bits()
    }
    pub fn blend(&mut self, x: i32, y: i32, color: Color, coverage: f32) {
        if x < 0 || y < 0 || x >= self.size.width || y >= self.size.height {
            return;
        }
        let alpha = color.a * coverage.clamp(0., 1.);
        if alpha <= 0. {
            return;
        }
        let Some(row) = self.bitmap.scan_line_mut(y) else {
            return;
        };
        let Some(pixel) = row.get_mut(x as usize * 4..x as usize * 4 + 4) else {
            return;
        };
        let inverse = 1. - alpha;
        let to_byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
        for (dst, value) in
            pixel
                .iter_mut()
                .zip([color.r * alpha, color.g * alpha, color.b * alpha, alpha])
        {
            *dst = to_byte(value + *dst as f32 / 255. * inverse);
        }
    }
}
fn radius_extents(rect: RectF, radius: f64, continuous: bool) -> (f64, f64) {
    if radius <= 0. {
        return (0., 0.);
    }
    if continuous {
        (
            continuous_corner_extent(radius, rect.width() / 2.),
            continuous_corner_extent(radius, rect.height() / 2.),
        )
    } else {
        let r = radius.min(rect.width().min(rect.height()) / 2.);
        (r, r)
    }
}
fn inside(rect: RectF, radius: f64, corners: Corners, x: f64, y: f64, continuous: bool) -> bool {
    if x < rect.left() || x > rect.right() || y < rect.top() || y > rect.bottom() {
        return false;
    }
    if radius <= 0. {
        return true;
    }
    let (rx, ry) = radius_extents(rect, radius, continuous);
    if rx <= 0. || ry <= 0. {
        return true;
    }
    let left = rect.left() + rx;
    let right = rect.right() - rx;
    let top = rect.top() + ry;
    let bottom = rect.bottom() - ry;
    let rounded = (x < left && y < top && corners.top_left)
        || (x > right && y < top && corners.top_right)
        || (x < left && y > bottom && corners.bottom_left)
        || (x > right && y > bottom && corners.bottom_right);
    if !rounded {
        return true;
    }
    if continuous {
        return RoundedShape {
            bounds: rect,
            radius,
            ..Default::default()
        }
        .contains(PointF::new(x, y));
    }
    let dx = ((x - rect.center().x).abs() - rect.width() / 2. + rx).max(0.);
    let dy = ((y - rect.center().y).abs() - rect.height() / 2. + ry).max(0.);
    dx * dx + dy * dy <= rx * rx
}
fn fill(
    image: &mut Image,
    rect: RectF,
    radius: f64,
    corners: Corners,
    color: Color,
    continuous: bool,
) {
    let bounds = Rect::from_edges(
        (rect.left() - 1.).floor() as i32,
        (rect.top() - 1.).floor() as i32,
        (rect.right() + 1.).ceil() as i32 + 1,
        (rect.bottom() + 1.).ceil() as i32 + 1,
    )
    .intersected(Rect::from(image.size()));
    let (rx, ry) = radius_extents(rect, radius, continuous);
    for y in bounds.top()..bounds.bottom() {
        for x in bounds.left()..bounds.right() {
            let (fx, fy) = (x as f64, y as f64);
            let complete = fx >= rect.left()
                && fx + 1. <= rect.right()
                && fy >= rect.top()
                && fy + 1. <= rect.bottom();
            let solid = complete
                && ((fx >= rect.left() + rx && fx + 1. <= rect.right() - rx)
                    || (fy >= rect.top() + ry && fy + 1. <= rect.bottom() - ry));
            let coverage = if solid {
                1.
            } else {
                let mut hits = 0;
                for sy in 0..4 {
                    for sx in 0..4 {
                        if inside(
                            rect,
                            radius,
                            corners,
                            fx + (sx as f64 + 0.5) / 4.,
                            fy + (sy as f64 + 0.5) / 4.,
                            continuous,
                        ) {
                            hits += 1;
                        }
                    }
                }
                hits as f32 / 16.
            };
            if coverage > 0. {
                image.blend(x, y, color, coverage);
            }
        }
    }
}
pub fn fill_rounded_rect(
    image: &mut Image,
    rect: RectF,
    radius: f64,
    color: Color,
    corners: Corners,
) {
    fill(image, rect, radius, corners, color, false);
}
pub fn fill_continuous_rounded_rect(
    image: &mut Image,
    rect: RectF,
    radius: f64,
    color: Color,
    corners: Corners,
) {
    fill(image, rect, radius, corners, color, true);
}
