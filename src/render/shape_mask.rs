// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Source shape mask and physical-pixel outline using Lawn Toolkit's existing
//! Path, BitmapPainter and RustCrypto hash APIs, not another raster engine.
use super::renderer::Color;
use lawn_toolkit::{
    base::{
        geometry::{PointF, RectF, Size},
        hash::{Algorithm, CryptographicHash},
        strings::{number_double, to_hex},
    },
    ui::{
        bitmap::{Bitmap, Format},
        bitmap_painter::{BitmapPainter, CompositionMode},
        geometry::Color as UiColor,
        path::{ElementType, FillRule, LineCap, LineJoin, Path},
    },
};
const WHITE: UiColor = UiColor::rgb(0xffffff);
pub fn to_ui_color(color: Color) -> UiColor {
    let ch = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    UiColor {
        r: ch(color.r),
        g: ch(color.g),
        b: ch(color.b),
        a: ch(color.a),
    }
}
pub fn shape_key(path: &Path) -> String {
    let mut hash = CryptographicHash::new(Algorithm::Sha1);
    for elem in path.elements() {
        let kind = match elem.kind {
            ElementType::MoveTo => 0.,
            ElementType::LineTo => 1.,
            ElementType::CurveTo => 2.,
            ElementType::CurveToData => 3.,
        };
        for value in [kind, elem.point.x, elem.point.y] {
            hash.add_data(value.to_ne_bytes());
        }
    }
    hash.add_data(if path.fill_rule == FillRule::Winding {
        b"w"
    } else {
        b"o"
    });
    to_hex(&hash.result())
}
#[derive(Clone, Copy, Debug)]
pub struct ShapeRaster {
    pub scale: f64,
    pub offset: PointF,
    pub size: Size,
}
impl Default for ShapeRaster {
    fn default() -> Self {
        Self {
            scale: 1.,
            offset: PointF::default(),
            size: Size::default(),
        }
    }
}
impl PartialEq for ShapeRaster {
    fn eq(&self, b: &Self) -> bool {
        self.scale == b.scale && self.offset.fuzzy_compare(b.offset) && self.size == b.size
    }
}
impl ShapeRaster {
    pub fn covering(logical: RectF, scale: f64, margin: i32) -> Self {
        let first_x = (logical.left() * scale).floor() as i32 - margin;
        let first_y = (logical.top() * scale).floor() as i32 - margin;
        let last_x = (logical.right() * scale).ceil() as i32 + margin;
        let last_y = (logical.bottom() * scale).ceil() as i32 + margin;
        Self {
            scale,
            offset: PointF::new(-(first_x as f64), -(first_y as f64)),
            size: Size::new(last_x - first_x, last_y - first_y),
        }
    }
    pub fn target(&self) -> RectF {
        RectF::new(
            -self.offset.x / self.scale,
            -self.offset.y / self.scale,
            self.size.width as f64 / self.scale,
            self.size.height as f64 / self.scale,
        )
    }
    pub fn key(&self) -> String {
        let n = |x| number_double(x, 'g', 9);
        format!(
            "{}:{}x{}:{},{}",
            n(self.scale),
            self.size.width,
            self.size.height,
            n(self.offset.x),
            n(self.offset.y)
        )
    }
    fn transform(&self) -> [f64; 6] {
        [self.scale, 0., 0., self.scale, self.offset.x, self.offset.y]
    }
    fn image(&self) -> Bitmap<'static> {
        Bitmap::new(
            self.size.width,
            self.size.height,
            Format::Rgba8888Premultiplied,
        )
    }
}
pub fn rasterize_shape(path: &Path, raster: &ShapeRaster) -> Bitmap<'static> {
    let mut image = raster.image();
    {
        let mut painter = BitmapPainter::new(&mut image);
        painter.set_antialiasing(true);
        painter.translate(raster.offset.x, raster.offset.y);
        painter.scale(raster.scale, raster.scale);
        painter.fill_path(path, WHITE);
    }
    image
}
pub fn rasterize_shape_outline(
    path: &Path,
    raster: &ShapeRaster,
    width_px: f64,
    outline: Color,
    highlight: Color,
) -> Bitmap<'static> {
    let physical = path.transformed(raster.transform());
    // Square cap / round join as in source. The join does not use miter limit.
    let band = physical.stroked(2. * width_px, LineCap::Square, LineJoin::Round, 4.);
    let ring = |color: Color, cut: CompositionMode| {
        let mut image = raster.image();
        if color.a > 0. {
            let mut painter = BitmapPainter::new(&mut image);
            painter.set_antialiasing(true);
            painter.fill_path(&band, to_ui_color(color));
            painter.set_composition_mode(cut);
            painter.fill_path(&physical, WHITE);
        }
        image
    };
    let mut image = ring(outline, CompositionMode::DestinationOut);
    let inner = ring(highlight, CompositionMode::DestinationIn);
    BitmapPainter::new(&mut image).draw_bitmap_at(PointF::default().into(), &inner);
    image
}
