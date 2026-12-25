// Copyright 2013 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/display/root_window_transformers.h/.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::display_types::DisplayRotation;
use crate::compositor::output_scale::OutputScale;
use lawn_toolkit::base::geometry::{Point, PointF, Rect, RectF, Size};
fn map_rectangle(rect: RectF, mapper: impl Fn(PointF) -> PointF) -> RectF {
    let points = [
        mapper(rect.top_left()),
        mapper(rect.top_right()),
        mapper(rect.bottom_left()),
        mapper(rect.bottom_right()),
    ];
    let (mut left, mut right, mut top, mut bottom) =
        (points[0].x, points[0].x, points[0].y, points[0].y);
    for p in points {
        left = left.min(p.x);
        right = right.max(p.x);
        top = top.min(p.y);
        bottom = bottom.max(p.y);
    }
    RectF::from_edges(left, top, right, bottom)
}
#[derive(Clone, Copy, Debug, Default)]
pub struct DisplayTransform {
    logical_origin: Point,
    native_size: Size,
    scale: OutputScale,
    rotation: DisplayRotation,
}
impl DisplayTransform {
    pub fn new(
        logical_origin: Point,
        native_size: Size,
        scale: OutputScale,
        rotation: DisplayRotation,
    ) -> Self {
        Self {
            logical_origin,
            native_size,
            scale,
            rotation,
        }
    }
    pub fn is_valid(self) -> bool {
        !self.native_size.is_empty()
    }
    pub fn native_size(self) -> Size {
        self.native_size
    }
    pub fn rotated_native_size(self) -> Size {
        if matches!(
            self.rotation,
            DisplayRotation::Rotate90 | DisplayRotation::Rotate270
        ) {
            self.native_size.transposed()
        } else {
            self.native_size
        }
    }
    pub fn logical_size(self) -> Size {
        self.scale.logical_size(self.rotated_native_size())
    }
    pub fn logical_bounds(self) -> Rect {
        Rect::from_origin_size(self.logical_origin, self.logical_size())
    }
    pub fn scale(self) -> OutputScale {
        self.scale
    }
    pub fn rotation(self) -> DisplayRotation {
        self.rotation
    }
    pub fn contains_global(self, point: PointF) -> bool {
        let origin = PointF::from(self.logical_origin);
        let extent = self.logical_size();
        point.x >= origin.x
            && point.y >= origin.y
            && point.x < origin.x + f64::from(extent.width)
            && point.y < origin.y + f64::from(extent.height)
    }
    pub fn global_to_native(self, point: PointF) -> PointF {
        self.rotated_to_native((point - PointF::from(self.logical_origin)) * self.scale.value())
    }
    pub fn native_to_global(self, point: PointF) -> PointF {
        self.native_to_rotated(point) / self.scale.value() + PointF::from(self.logical_origin)
    }
    pub fn global_rect_to_native(self, rect: RectF) -> RectF {
        map_rectangle(rect, |point| self.global_to_native(point))
    }
    pub fn native_rect_to_global(self, rect: RectF) -> RectF {
        map_rectangle(rect, |point| self.native_to_global(point))
    }
    fn rotated_to_native(self, p: PointF) -> PointF {
        let w = f64::from(self.native_size.width);
        let h = f64::from(self.native_size.height);
        match self.rotation {
            DisplayRotation::Normal | DisplayRotation::Unknown(_) => p,
            DisplayRotation::Rotate90 => PointF::new(p.y, h - p.x),
            DisplayRotation::Rotate180 => PointF::new(w - p.x, h - p.y),
            DisplayRotation::Rotate270 => PointF::new(w - p.y, p.x),
        }
    }
    fn native_to_rotated(self, p: PointF) -> PointF {
        let w = f64::from(self.native_size.width);
        let h = f64::from(self.native_size.height);
        match self.rotation {
            DisplayRotation::Normal | DisplayRotation::Unknown(_) => p,
            DisplayRotation::Rotate90 => PointF::new(h - p.y, p.x),
            DisplayRotation::Rotate180 => PointF::new(w - p.x, h - p.y),
            DisplayRotation::Rotate270 => PointF::new(p.y, w - p.x),
        }
    }
}
