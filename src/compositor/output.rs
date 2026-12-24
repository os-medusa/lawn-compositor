// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use super::output_scale::OutputScale;
use crate::render::{color_description::ColorDescription, presentation::PresentationOutput};
use lawn_toolkit::base::geometry::{Point, Rect, Size};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Subpixel {
    #[default]
    Unknown,
    None,
    HorizontalRgb,
    HorizontalBgr,
    VerticalRgb,
    VerticalBgr,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutputTransform {
    #[default]
    Normal,
    Rotate90,
    Rotate180,
    Rotate270,
}
/// Source output selected native mode and logical metrics. UI scale never
/// changes pixel_size; the presentation identity survives metric copies.
#[derive(Clone, Debug)]
pub struct Output {
    pub position: Point,
    pub physical_size_mm: Size,
    pub pixel_size: Size,
    pub make: String,
    pub model: String,
    pub refresh_milli_hz: i32,
    pub preferred: bool,
    pub subpixel: Subpixel,
    pub scale: OutputScale,
    pub presentation: Rc<PresentationOutput>,
    pub name: String,
    pub description: String,
    pub transform: OutputTransform,
    pub render_scale: f64,
    pub native_content_rect: Rect,
    pub logical_extent: Size,
    pub display_id: String,
    pub color_description: ColorDescription,
}
impl Default for Output {
    fn default() -> Self {
        Self {
            position: Point::default(),
            physical_size_mm: Size::new(-1, -1),
            pixel_size: Size::new(-1, -1),
            make: "unknown".into(),
            model: String::new(),
            refresh_milli_hz: 0,
            preferred: false,
            subpixel: Subpixel::Unknown,
            scale: OutputScale::default(),
            presentation: Rc::new(PresentationOutput::default()),
            name: "Cutefish-1".into(),
            description: String::new(),
            transform: OutputTransform::Normal,
            render_scale: 1.0,
            native_content_rect: Rect::default(),
            logical_extent: Size::default(),
            display_id: String::new(),
            color_description: ColorDescription::default(),
        }
    }
}
impl Output {
    pub fn oriented_pixel_size(&self) -> Size {
        if matches!(
            self.transform,
            OutputTransform::Rotate90 | OutputTransform::Rotate270
        ) {
            self.pixel_size.transposed()
        } else {
            self.pixel_size
        }
    }
    pub fn logical_size(&self) -> Size {
        if self.logical_extent.is_empty() {
            self.scale.logical_size(self.oriented_pixel_size())
        } else {
            self.logical_extent
        }
    }
    pub fn logical_bounds(&self) -> Rect {
        Rect::from_origin_size(self.position, self.logical_size())
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct OutputView {
    /// Logical display session ID, not the wl_output name.
    pub id: String,
    pub bounds: Rect,
    pub scale: OutputScale,
    pub wayland_name: String,
}
/// Original Compositor::preferredScaleFor: maximum density across overlaps,
/// otherwise nearest nonempty output (Manhattan distance, stable first tie).
pub fn preferred_scale_for(
    geometry: Option<Rect>,
    views: &[OutputView],
    fallback: OutputScale,
) -> u32 {
    let Some(geometry) = geometry else {
        return fallback.numerator();
    };
    if let Some(scale) = views
        .iter()
        .filter(|v| geometry.intersects(v.bounds))
        .map(|v| v.scale.numerator())
        .max()
    {
        return scale;
    }
    // Original innerCenter uses signed integer division towards zero,
    // including negative or empty rectangles.
    let x = (i64::from(geometry.x()) * 2 + i64::from(geometry.width()) - 1) / 2;
    let y = (i64::from(geometry.y()) * 2 + i64::from(geometry.height()) - 1) / 2;
    let mut nearest = None;
    let mut distance = i64::MAX;
    for view in views {
        if view.bounds.is_empty() {
            continue;
        }
        let dx = x - x.clamp(
            i64::from(view.bounds.left()),
            i64::from(view.bounds.right()) - 1,
        );
        let dy = y - y.clamp(
            i64::from(view.bounds.top()),
            i64::from(view.bounds.bottom()) - 1,
        );
        let candidate = dx.abs() + dy.abs();
        if candidate < distance {
            distance = candidate;
            nearest = Some(view);
        }
    }
    nearest
        .map(|v| v.scale.numerator())
        .unwrap_or(fallback.numerator())
}
