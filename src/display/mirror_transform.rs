// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/display/root_window_transformers.h/.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::display_types::DisplayRotation;
use lawn_toolkit::base::geometry::{PointF, Rect};
#[derive(Clone, Copy, Debug, Default)]
pub struct MirrorTransform {
    logical_bounds: Rect,
    native_content: Rect,
    rotation: DisplayRotation,
}
impl MirrorTransform {
    pub fn new(logical_bounds: Rect, native_content: Rect, rotation: DisplayRotation) -> Self {
        Self {
            logical_bounds,
            native_content,
            rotation,
        }
    }
    pub fn is_valid(self) -> bool {
        !self.logical_bounds.is_empty() && !self.native_content.is_empty()
    }
    fn rotate(self, p: PointF) -> PointF {
        match self.rotation {
            DisplayRotation::Normal | DisplayRotation::Unknown(_) => p,
            DisplayRotation::Rotate90 => PointF::new(p.y, 1. - p.x),
            DisplayRotation::Rotate180 => PointF::new(1. - p.x, 1. - p.y),
            DisplayRotation::Rotate270 => PointF::new(1. - p.y, p.x),
        }
    }
    fn unrotate(self, p: PointF) -> PointF {
        match self.rotation {
            DisplayRotation::Normal | DisplayRotation::Unknown(_) => p,
            DisplayRotation::Rotate90 => PointF::new(1. - p.y, p.x),
            DisplayRotation::Rotate180 => PointF::new(1. - p.x, 1. - p.y),
            DisplayRotation::Rotate270 => PointF::new(p.y, 1. - p.x),
        }
    }
    pub fn logical_to_native(self, point: PointF) -> PointF {
        if !self.is_valid() {
            return PointF::default();
        }
        let src = self.logical_bounds;
        let dst = self.native_content;
        let normal = self.rotate(PointF::new(
            (point.x - f64::from(src.x())) / f64::from(src.width()),
            (point.y - f64::from(src.y())) / f64::from(src.height()),
        ));
        PointF::new(
            f64::from(dst.x()) + normal.x * f64::from(dst.width()),
            f64::from(dst.y()) + normal.y * f64::from(dst.height()),
        )
    }
    pub fn native_to_logical(self, point: PointF) -> Option<PointF> {
        let src = self.native_content;
        let dst = self.logical_bounds;
        if !self.is_valid()
            || point.x < f64::from(src.x())
            || point.y < f64::from(src.y())
            || point.x >= f64::from(src.right())
            || point.y >= f64::from(src.bottom())
        {
            return None;
        }
        let normal = self.unrotate(PointF::new(
            (point.x - f64::from(src.x())) / f64::from(src.width()),
            (point.y - f64::from(src.y())) / f64::from(src.height()),
        ));
        Some(PointF::new(
            f64::from(dst.x()) + normal.x * f64::from(dst.width()),
            f64::from(dst.y()) + normal.y * f64::from(dst.height()),
        ))
    }
}
