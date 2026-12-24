// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/components/exo/surface.h, surface.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! The geometry portion of Surface's BasicState and damage mapping.
//! Shared by pending, cached and applied state; it is not a Surface or a role.
use lawn_toolkit::base::{
    geometry::{Point, PointF, Rect, RectF, Size, SizeF, round_to_int},
    region::Region,
    transform::AffineTransform,
};

/// Counter-clockwise rotations, in wl_output.transform order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u32)]
pub enum Transform {
    #[default]
    Normal,
    Rotate90,
    Rotate180,
    Rotate270,
    Flipped,
    FlippedRotate90,
    FlippedRotate180,
    FlippedRotate270,
}

impl Transform {
    pub fn swaps_axes(self) -> bool {
        matches!(
            self,
            Self::Rotate90 | Self::Rotate270 | Self::FlippedRotate90 | Self::FlippedRotate270
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ViewportError {
    None,
    BadSize,
    OutOfBuffer,
}

pub const NO_SIZE: Size = Size::new(-1, -1);

/// SkRegion cannot represent an extent reaching INT32_MAX; clients send it to mean all.
pub fn clamp_damage(rect: Rect) -> Rect {
    const MAX: i32 = 0x7fff_fffe;
    Rect::new(
        rect.x(),
        rect.y(),
        rect.width().min(MAX),
        rect.height().min(MAX),
    )
    .intersected(Rect::new(-MAX / 2, -MAX / 2, MAX, MAX))
}

/// Coordinate-related members of Surface::State, copied across commit boundaries.
#[derive(Clone, Debug, PartialEq)]
pub struct SurfaceMapping {
    pub crop: Option<RectF>,
    pub viewport: Option<Size>,
    pub buffer_scale: i32,
    client_scale: f64,
    pub buffer_transform: Transform,
}

impl Default for SurfaceMapping {
    fn default() -> Self {
        Self {
            crop: None,
            viewport: None,
            buffer_scale: 1,
            client_scale: 1.,
            buffer_transform: Transform::Normal,
        }
    }
}

impl SurfaceMapping {
    pub fn client_scale(&self) -> f64 {
        self.client_scale
    }

    pub fn set_client_scale(&mut self, scale: f64) {
        self.client_scale = if scale > 0. { scale } else { 1. };
    }

    pub fn content_size(&self, size: Size) -> Size {
        if size.is_empty() {
            return NO_SIZE;
        }
        if let Some(viewport) = self.viewport {
            return viewport;
        }
        let content = if let Some(crop) = self.crop {
            crop.size().to_size()
        } else {
            let scale = self.buffer_scale.max(1);
            let scaled = Size::new(size.width / scale, size.height / scale);
            if self.buffer_transform.swaps_axes() {
                scaled.transposed()
            } else {
                scaled
            }
        };
        // Client viewport already arrives in logical units.
        if self.client_scale != 1. {
            Size::new(
                round_to_int(f64::from(content.width) / self.client_scale).max(1),
                round_to_int(f64::from(content.height) / self.client_scale).max(1),
            )
        } else {
            content
        }
    }

    /// Use the cached attachment if present (including a null attachment), otherwise
    /// the currently applied buffer size.
    pub fn viewport_error(&self, cached_size: Option<Size>, current_size: Size) -> ViewportError {
        let Some(crop) = self.crop else {
            return ViewportError::None;
        };
        if self.viewport.is_none()
            && (crop.width().floor() != crop.width() || crop.height().floor() != crop.height())
        {
            return ViewportError::BadSize;
        }
        let size = cached_size.unwrap_or(current_size);
        if !size.is_empty()
            && !RectF::from_origin_size(PointF::default(), self.transformed_size(size))
                .contains_rect(crop)
        {
            return ViewportError::OutOfBuffer;
        }
        ViewportError::None
    }

    fn transformed_size(&self, size: Size) -> SizeF {
        let size = SizeF::from(size);
        let size = if self.buffer_transform.swaps_axes() {
            size.transposed()
        } else {
            size
        };
        size / f64::from(self.buffer_scale.max(1))
    }

    pub fn surface_to_buffer(&self, size: Size) -> AffineTransform {
        let content = self.content_size(size);
        if size.is_empty() || content.is_empty() {
            return AffineTransform::default();
        }

        // Normalized raw buffer to transformed buffer coordinates.
        use Transform::*;
        let transform = match self.buffer_transform {
            Normal => AffineTransform::default(),
            Rotate90 => AffineTransform::new(0., -1., 1., 0., 0., 1.),
            Rotate180 => AffineTransform::new(-1., 0., 0., -1., 1., 1.),
            Rotate270 => AffineTransform::new(0., 1., -1., 0., 1., 0.),
            Flipped => AffineTransform::new(-1., 0., 0., 1., 1., 0.),
            FlippedRotate90 => AffineTransform::new(0., 1., 1., 0., 0., 0.),
            FlippedRotate180 => AffineTransform::new(1., 0., 0., -1., 0., 1.),
            FlippedRotate270 => AffineTransform::new(0., -1., -1., 0., 1., 1.),
        };
        let transformed = self.transformed_size(size);
        let source = self
            .crop
            .unwrap_or_else(|| RectF::from_origin_size(PointF::default(), transformed));
        AffineTransform::from_scale(
            source.width() / f64::from(content.width),
            source.height() / f64::from(content.height),
        ) * AffineTransform::from_translate(source.x(), source.y())
            * AffineTransform::from_scale(1. / transformed.width, 1. / transformed.height)
            * transform.inverted().0
            * AffineTransform::from_scale(size.width.into(), size.height.into())
    }

    pub fn texture_mapping(&self, size: Size) -> AffineTransform {
        let content = self.content_size(size);
        if size.is_empty() || content.is_empty() {
            return AffineTransform::default();
        }
        AffineTransform::from_scale(content.width.into(), content.height.into())
            * self.surface_to_buffer(size)
            * AffineTransform::from_scale(1. / f64::from(size.width), 1. / f64::from(size.height))
    }

    pub fn buffer_rect_to_surface(&self, size: Size, rect: Rect) -> Rect {
        let content = self.content_size(size);
        if content.is_empty() {
            return Rect::default();
        }
        let mapping = self.surface_to_buffer(size);
        let determinant = mapping.determinant();
        // Valid extreme scaling can fall below AffineTransform::inverted's singularity tolerance.
        let inverse = AffineTransform::new(
            mapping.m22() / determinant,
            -mapping.m12() / determinant,
            -mapping.m21() / determinant,
            mapping.m11() / determinant,
            (mapping.m21() * mapping.dy() - mapping.m22() * mapping.dx()) / determinant,
            (mapping.m12() * mapping.dx() - mapping.m11() * mapping.dy()) / determinant,
        );
        inverse
            .map_rect_f(rect.into())
            .intersected(RectF::from_origin_size(PointF::default(), content.into()))
            .to_enclosing_rect()
    }

    pub fn surface_rect_to_buffer(&self, size: Size, rect: Rect) -> Rect {
        if self.content_size(size).is_empty() {
            return Rect::default();
        }
        // Outward rounding keeps the texels that linear sampling partly covers.
        self.surface_to_buffer(size)
            .map_rect_f(rect.into())
            .to_enclosing_rect()
            .intersected(Rect::from_origin_size(Point::default(), size))
    }

    pub fn damage_region(&self, size: Size, damage: &Region, buffer_damage: &Region) -> Region {
        let mut result = damage.clone();
        for &rect in buffer_damage {
            result += Region::from(self.buffer_rect_to_surface(size, rect));
        }
        result
    }
}
