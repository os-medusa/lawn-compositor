// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Original src/compositor/output_scale.h; use the shared Toolkit geometry.

use lawn_toolkit::base::geometry::{PointF, Rect, RectF, Size};
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OutputScale {
    numerator: u32,
}

impl Default for OutputScale {
    fn default() -> Self {
        Self {
            numerator: Self::DENOMINATOR,
        }
    }
}

impl OutputScale {
    pub const DENOMINATOR: u32 = 120;

    pub const fn from_numerator(value: u32) -> Option<Self> {
        if value < 120 || value > 480 {
            None
        } else {
            Some(Self { numerator: value })
        }
    }

    // Digits with an optional fraction; one trailing newline is tolerated.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.strip_suffix('\n').unwrap_or(text);
        let digits = |part: &str| !part.is_empty() && part.bytes().all(|c| c.is_ascii_digit());
        if let Some((whole, fraction)) = text.split_once('.') {
            if !digits(whole) || !digits(fraction) {
                return None;
            }
        } else if !digits(text) {
            return None;
        }
        let value: f64 = text.parse().ok()?;
        if !value.is_finite() || !(1.0..=4.0).contains(&value) {
            return None;
        }
        Self::from_numerator((value * f64::from(Self::DENOMINATOR)).round() as u32)
    }

    pub const fn numerator(self) -> u32 {
        self.numerator
    }

    pub fn value(self) -> f64 {
        f64::from(self.numerator) / f64::from(Self::DENOMINATOR)
    }

    pub const fn integer_scale(self) -> i32 {
        self.numerator.div_ceil(Self::DENOMINATOR) as i32
    }

    pub fn logical_size(self, native: Size) -> Size {
        // Cover the native target; the fractional last logical pixel is clipped.
        let extent = |pixels: i32| {
            ((i64::from(pixels) * i64::from(Self::DENOMINATOR) + i64::from(self.numerator) - 1)
                / i64::from(self.numerator)) as i32
        };
        Size::new(extent(native.width), extent(native.height))
    }

    pub fn to_device(self, logical: PointF) -> PointF {
        logical * self.value()
    }

    pub fn device_coverage(self, logical: RectF) -> Rect {
        RectF::from_origin_size(
            self.to_device(logical.top_left()),
            logical.size() * self.value(),
        )
        .to_enclosing_rect()
    }
}
