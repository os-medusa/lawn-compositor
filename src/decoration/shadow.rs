// Copyright 2012 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Upstream: chromium/src/ui/gfx/shadow_value.cc
//           chromium/src/ui/compositor_extra/{shadow,decoration_util}.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original canonical shadow geometry, silhouette straight runs, native
//! caster and nine-slice painting.
use super::raster::Corners;
use crate::render::{
    renderer::{Color, MappedRect, Renderer, ShadowLobe, cached_texture_set},
    rounded_shape::{RoundedShape, continuous_corners},
    shape_mask::{ShapeRaster, rasterize_shape, shape_key},
    texture::{PixelFormat, Texture, labelled},
};
use lawn_toolkit::{
    base::{
        geometry::{Insets, Point, PointF, Rect, RectF, Size, fuzzy_compare},
        strings::number_double,
        transform::AffineTransform,
    },
    ui::{
        bitmap::{Bitmap, Format},
        path::Path,
    },
};
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShadowLayer {
    pub sigma: f32,
    pub offset: Point,
    pub opacity: f32,
}
pub type ShadowStyle = [ShadowLayer; 3];
#[derive(Clone, Copy, Default)]
struct Run {
    begin: f64,
    end: f64,
}
fn scaled(size: Size, factor: i32) -> Size {
    Size::new(size.width * factor, size.height * factor)
}
fn longest_straight_run(
    polygons: &[Vec<lawn_toolkit::ui::geometry::PointF>],
    vertical: bool,
) -> Run {
    let along = |p: lawn_toolkit::ui::geometry::PointF| if vertical { p.y } else { p.x };
    let across = |p: lawn_toolkit::ui::geometry::PointF| if vertical { p.x } else { p.y };
    let mut stops = vec![];
    let mut slanted = vec![];
    let mut flat = vec![];
    for polygon in polygons {
        for edge in polygon.windows(2) {
            let a = edge[0];
            let b = edge[1];
            stops.push(along(a));
            if fuzzy_compare(along(a) + 1., along(b) + 1.) {
                flat.push(along(a));
            } else if !fuzzy_compare(across(a) + 1., across(b) + 1.) {
                slanted.push(Run {
                    begin: along(a).min(along(b)),
                    end: along(a).max(along(b)),
                });
            }
        }
    }
    stops.sort_by(f64::total_cmp);
    let mut best = Run::default();
    let mut current = Run::default();
    let mut open = false;
    for pair in stops.windows(2) {
        let interval = Run {
            begin: pair[0],
            end: pair[1],
        };
        if interval.end - interval.begin < 1e-9 {
            continue;
        }
        let straight = !slanted
            .iter()
            .any(|edge| edge.begin < interval.end - 1e-9 && edge.end > interval.begin + 1e-9);
        let joined = open && !flat.iter().any(|y| (y - interval.begin).abs() < 1e-9);
        if !straight {
            open = false;
            continue;
        }
        current = if joined {
            Run {
                begin: current.begin,
                end: interval.end,
            }
        } else {
            interval
        };
        open = true;
        if current.end - current.begin > best.end - best.begin {
            best = current;
        }
    }
    best
}
#[derive(Clone, Debug)]
pub struct ShadowGeometry {
    window_size: Size,
    canonical_size: Size,
    raster_size: Size,
    radius: i32,
    scale: i32,
    corners: Corners,
    style: ShadowStyle,
    silhouette: Path,
    stretch_begin: Point,
    stretch_end: Point,
    margins: Insets,
    sources: [Rect; 9],
    targets: [Rect; 9],
}
impl ShadowGeometry {
    pub const MAX_RADIUS: i32 = 72;
    pub fn new(
        window_size: Size,
        radius: i32,
        style: ShadowStyle,
        raster_scale: i32,
        corners: Corners,
        silhouette: Path,
    ) -> Self {
        let mut g = Self {
            window_size: Size::default(),
            canonical_size: Size::default(),
            raster_size: Size::default(),
            radius: radius.min(Self::MAX_RADIUS),
            scale: raster_scale,
            corners,
            style,
            silhouette,
            stretch_begin: Point::default(),
            stretch_end: Point::default(),
            margins: Insets::default(),
            sources: [Rect::default(); 9],
            targets: [Rect::default(); 9],
        };
        if window_size.is_empty()
            || window_size.width > 1 << 20
            || window_size.height > 1 << 20
            || !(1..=4).contains(&raster_scale)
            || g.radius < 0
            || g.radius > window_size.width / 2
            || g.radius > window_size.height
        {
            return g;
        }
        let mut support = 0;
        let mut offset = 0;
        for layer in &g.style {
            if !layer.sigma.is_finite()
                || !(0. ..=32.).contains(&layer.sigma)
                || !(-32..=32).contains(&layer.offset.x)
                || !(-32..=32).contains(&layer.offset.y)
                || !layer.opacity.is_finite()
                || !(0. ..=1.).contains(&layer.opacity)
            {
                return g;
            }
            let reach = (3. * layer.sigma).ceil() as i32;
            g.margins = Insets::new(
                g.margins.left.max(reach - layer.offset.x),
                g.margins.top.max(reach - layer.offset.y),
                g.margins.right.max(reach + layer.offset.x),
                g.margins.bottom.max(reach + layer.offset.y),
            );
            support = support.max(reach);
            offset = offset.max(layer.offset.x.abs()).max(layer.offset.y.abs());
        }
        g.window_size = window_size;
        let margin = g.margins;
        if !g.silhouette.is_empty() {
            let reach = support + offset + 1;
            let polygons = g.silhouette.to_subpath_polygons(0.25);
            let stretch = |vertical, extent| {
                let run = longest_straight_run(&polygons, vertical);
                let begin = run.begin.ceil() as i32 + reach;
                let end = run.end.floor() as i32 - reach;
                if end - begin >= 2 {
                    (begin, end)
                } else {
                    (extent, extent)
                }
            };
            let (top, bottom) = stretch(true, window_size.height);
            let (left, right) = stretch(false, window_size.width);
            g.stretch_begin = Point::new(left, top);
            g.stretch_end = Point::new(right, bottom);
            g.canonical_size = Size::new(
                window_size.width - (right - left - i32::from(right > left)),
                window_size.height - (bottom - top - i32::from(bottom > top)),
            );
            let image = Size::new(
                g.canonical_size.width + margin.horizontal(),
                g.canonical_size.height + margin.vertical(),
            );
            g.raster_size = scaled(image, g.scale);
            let target = g.paint_bounds().size();
            let cuts = |margin: i32, begin: i32, end: i32, image: i32, target: i32| {
                let sample = i32::from(end > begin);
                (
                    [0, margin + begin, margin + begin + sample, image],
                    [0, margin + begin, margin + end, target],
                )
            };
            let (sx, dx) = cuts(margin.left, left, right, image.width, target.width);
            let (sy, dy) = cuts(margin.top, top, bottom, image.height, target.height);
            g.set_slices(sx, sy, dx, dy);
            return g;
        }
        let fixed = (g.radius as f64 * 1.5).ceil() as i32 + support + offset + 1;
        g.canonical_size = Size::new(
            window_size.width.min(2 * fixed + 1),
            window_size.height.min(2 * fixed + 1),
        );
        let left = margin.left + fixed.min(g.canonical_size.width / 2);
        let top = margin.top + fixed.min(g.canonical_size.height / 2);
        let right = margin.right + fixed.min(g.canonical_size.width / 2);
        let bottom = margin.bottom + fixed.min(g.canonical_size.height / 2);
        let image = Size::new(
            g.canonical_size.width + margin.horizontal(),
            g.canonical_size.height + margin.vertical(),
        );
        g.raster_size = scaled(image, g.scale);
        let target = g.paint_bounds().size();
        g.set_slices(
            [0, left, image.width - right, image.width],
            [0, top, image.height - bottom, image.height],
            [0, left, target.width - right, target.width],
            [0, top, target.height - bottom, target.height],
        );
        g
    }
    fn set_slices(&mut self, sx: [i32; 4], sy: [i32; 4], dx: [i32; 4], dy: [i32; 4]) {
        for y in 0..3 {
            for x in 0..3 {
                self.sources[3 * y + x] = Rect::new(
                    sx[x] * self.scale,
                    sy[y] * self.scale,
                    (sx[x + 1] - sx[x]) * self.scale,
                    (sy[y + 1] - sy[y]) * self.scale,
                );
                self.targets[3 * y + x] = Rect::new(
                    dx[x] - self.margins.left,
                    dy[y] - self.margins.top,
                    dx[x + 1] - dx[x],
                    dy[y + 1] - dy[y],
                );
            }
        }
    }
    pub fn paint_bounds(&self) -> Rect {
        if self.window_size.is_empty() {
            Rect::default()
        } else {
            Rect::from(self.window_size).margins_added(self.margins)
        }
    }
    pub fn sources(&self) -> &[Rect; 9] {
        &self.sources
    }
    pub fn targets(&self) -> &[Rect; 9] {
        &self.targets
    }
    pub fn margins(&self) -> Insets {
        self.margins
    }
    pub fn canonical_size(&self) -> Size {
        self.canonical_size
    }
    pub fn raster_size(&self) -> Size {
        self.raster_size
    }
    pub fn key(&self) -> String {
        let b = |value| i32::from(value);
        let mut key = format!(
            "shadow-v5:{}:{}:{}:{}:{}:{}{}{}{}",
            self.canonical_size.width,
            self.canonical_size.height,
            self.radius,
            self.scale,
            b(continuous_corners()),
            b(self.corners.top_left),
            b(self.corners.top_right),
            b(self.corners.bottom_left),
            b(self.corners.bottom_right)
        );
        for layer in &self.style {
            key.push_str(&format!(
                ":{}:{}:{}:{}",
                number_double(layer.sigma as f64, 'g', 9),
                layer.offset.x,
                layer.offset.y,
                number_double(layer.opacity as f64, 'g', 9)
            ));
        }
        if !self.silhouette.is_empty() {
            key.push_str(&format!(
                ":{}:{},{}:{},{}",
                shape_key(&self.silhouette),
                self.stretch_begin.x,
                self.stretch_begin.y,
                self.stretch_end.x,
                self.stretch_end.y
            ));
        }
        key
    }
    pub fn render(&self, renderer: &mut dyn Renderer) -> Option<Box<dyn Texture>> {
        if self.raster_size.is_empty() {
            return None;
        }
        let lobes: Vec<_> = self
            .style
            .iter()
            .filter(|l| l.opacity > 0.)
            .map(|l| ShadowLobe {
                sigma: l.sigma * self.scale as f32,
                offset: Point::new(l.offset.x * self.scale, l.offset.y * self.scale),
                opacity: l.opacity,
            })
            .collect();
        if lobes.is_empty() {
            return None;
        }
        let size = scaled(self.canonical_size, self.scale);
        let caster = Rect::new(
            self.margins.left * self.scale,
            self.margins.top * self.scale,
            size.width,
            size.height,
        );
        let mut mask = Bitmap::default();
        if !self.silhouette.is_empty() {
            let full = rasterize_shape(
                &self.silhouette,
                &ShapeRaster {
                    scale: self.scale as f64,
                    offset: PointF::default(),
                    size: scaled(self.window_size, self.scale),
                },
            );
            if full.is_null() {
                return None;
            }
            mask = Bitmap::new(
                caster.width(),
                caster.height(),
                Format::Rgba8888Premultiplied,
            );
            if mask.is_null() {
                return None;
            }
            let source = |canonical, begin, end| {
                if canonical < (begin + 1) * self.scale || end <= begin {
                    canonical
                } else {
                    canonical + (end - begin - 1) * self.scale
                }
            };
            for y in 0..caster.height() {
                let line = full.scan_line(source(y, self.stretch_begin.y, self.stretch_end.y))?;
                let target = mask.scan_line_mut(y)?;
                for x in 0..caster.width() {
                    target[x as usize * 4 + 3] = *line.get(
                        source(x, self.stretch_begin.x, self.stretch_end.x) as usize * 4 + 3,
                    )?;
                }
            }
        }
        renderer.render_shadow(self.raster_size, &lobes, &mut |r| {
            let black = Color {
                r: 0.,
                g: 0.,
                b: 0.,
                a: 1.,
            };
            if !mask.is_null() {
                if let Some(texture) = r.create_owned_texture(
                    mask.size(),
                    mask.bits(),
                    mask.stride() as i32,
                    PixelFormat::Rgba8888,
                ) {
                    r.draw_texture(texture.as_ref(), caster, 1.);
                }
                return;
            }
            let bounds = RectF::from(caster);
            r.push_rounded_clip(RoundedShape {
                bounds,
                radius: (self.radius * self.scale) as f64,
                ..Default::default()
            });
            r.fill_rect(caster, black);
            r.pop_rounded_clip();
            let w = bounds.width() / 2.;
            let h = bounds.height() / 2.;
            for (rounded, x, y) in [
                (self.corners.top_left, bounds.left(), bounds.top()),
                (self.corners.top_right, bounds.center().x, bounds.top()),
                (self.corners.bottom_left, bounds.left(), bounds.center().y),
                (
                    self.corners.bottom_right,
                    bounds.center().x,
                    bounds.center().y,
                ),
            ] {
                if !rounded {
                    r.fill_rect_f(RectF::new(x, y, w, h), black);
                }
            }
        })
    }
}
fn place_slice(renderer: &dyn Renderer, start: PointF, end: PointF) -> RectF {
    let first = renderer.state().pixel_aligned(start);
    let last = renderer.state().pixel_aligned(end);
    RectF::from_edges(first.x, first.y, last.x, last.y)
}
fn slice_mapping(source: RectF, size: Size) -> AffineTransform {
    AffineTransform::new(
        source.width() / size.width as f64,
        0.,
        0.,
        source.height() / size.height as f64,
        source.x() / size.width as f64,
        source.y() / size.height as f64,
    )
}
pub fn paint_shadow(
    renderer: &mut dyn Renderer,
    g: &ShadowGeometry,
    position: Point,
    opacity: f32,
    snap: PointF,
) {
    if g.paint_bounds().is_empty() || opacity <= 0. {
        return;
    }
    let textures = cached_texture_set(renderer, g.key(), |r| vec![labelled(g.render(r), "shadow")]);
    let Some(image) = textures.first().and_then(|t| t.as_ref()) else {
        return;
    };
    let window = g.paint_bounds().margins_removed(g.margins).size();
    let body = renderer.state().pixels_inside(RectF::new(
        position.x as f64 + snap.x,
        position.y as f64 + snap.y,
        window.width as f64,
        window.height as f64,
    ));
    let place = |value: i32, extent: i32, begin: f64, end: f64| {
        if value * 2 <= extent {
            begin + value as f64
        } else {
            end + (value - extent) as f64
        }
    };
    let mut slices = Vec::new();
    for i in 0..9 {
        let source = g.sources[i];
        let target = g.targets[i];
        if i == 4 || source.is_empty() || target.is_empty() {
            continue;
        }
        let start = PointF::new(
            place(target.left(), window.width, body.left(), body.right()),
            place(target.top(), window.height, body.top(), body.bottom()),
        );
        let end = PointF::new(
            place(target.right(), window.width, body.left(), body.right()),
            place(target.bottom(), window.height, body.top(), body.bottom()),
        );
        let placed = place_slice(renderer, start, end);
        if !placed.is_empty() && renderer.draws_into(placed.to_enclosing_rect()) {
            slices.push(MappedRect {
                target: placed,
                mapping: slice_mapping(RectF::from(source), image.size()),
            });
        }
    }
    renderer.draw_texture_mapped_rects(image.as_ref(), &slices, opacity);
}
pub fn paint_stretched_shadow(
    renderer: &mut dyn Renderer,
    g: &ShadowGeometry,
    window: Rect,
    opacity: f32,
) {
    let from = g.paint_bounds().margins_removed(g.margins);
    if from.is_empty() || window.is_empty() || opacity <= 0. {
        return;
    }
    let textures = cached_texture_set(renderer, g.key(), |r| vec![labelled(g.render(r), "shadow")]);
    let Some(image) = textures.first().and_then(|t| t.as_ref()) else {
        return;
    };
    let map = |value: i32, from: i32, to: i32| {
        if value <= 0 {
            value
        } else if value >= from {
            value - from + to
        } else {
            (value as f64 * to as f64 / from as f64).round() as i32
        }
    };
    let pieces = |begin, end, extent| {
        let mut result = Vec::new();
        let mut start = begin;
        for cut in [0, extent] {
            if cut > start && cut < end {
                result.push((start, cut));
                start = cut;
            }
        }
        result.push((start, end));
        result
    };
    let mut slices = Vec::new();
    for i in 0..9 {
        let source = g.sources[i];
        let target = g.targets[i];
        if i == 4 || source.is_empty() || target.is_empty() {
            continue;
        }
        let sx = source.width() as f64 / target.width() as f64;
        let sy = source.height() as f64 / target.height() as f64;
        for (top, bottom) in pieces(target.top(), target.bottom(), from.height()) {
            for (left, right) in pieces(target.left(), target.right(), from.width()) {
                let start = PointF::new(
                    (map(left, from.width(), window.width()) + window.x()) as f64,
                    (map(top, from.height(), window.height()) + window.y()) as f64,
                );
                let end = PointF::new(
                    (map(right, from.width(), window.width()) + window.x()) as f64,
                    (map(bottom, from.height(), window.height()) + window.y()) as f64,
                );
                let placed = place_slice(renderer, start, end);
                if placed.is_empty() || !renderer.draws_into(placed.to_enclosing_rect()) {
                    continue;
                }
                let piece = RectF::new(
                    source.x() as f64 + (left - target.x()) as f64 * sx,
                    source.y() as f64 + (top - target.y()) as f64 * sy,
                    (right - left) as f64 * sx,
                    (bottom - top) as f64 * sy,
                );
                slices.push(MappedRect {
                    target: placed,
                    mapping: slice_mapping(piece, image.size()),
                });
            }
        }
    }
    renderer.draw_texture_mapped_rects(image.as_ref(), &slices, opacity);
}
