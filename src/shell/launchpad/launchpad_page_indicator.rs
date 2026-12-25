// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::base::geometry::{RectF, SizeF};
pub struct PageIndicator {
    pub count: i32,
    pub current: i32,
    pub dot_size: f64,
}
impl PageIndicator {
    const PADDING: f64 = 6.;
    fn spacing(&self) -> f64 {
        (self.dot_size * 1.4 + 0.5).floor()
    }
    pub fn implicit_size(&self) -> SizeF {
        let n = self.count.max(0);
        SizeF::new(
            n as f64 * self.dot_size + (n - 1).max(0) as f64 * self.spacing() + 2. * Self::PADDING,
            self.dot_size + 2. * Self::PADDING,
        )
    }
    pub fn dot_rect(&self, index: i32) -> RectF {
        RectF::new(
            Self::PADDING + index as f64 * (self.dot_size + self.spacing()),
            Self::PADDING,
            self.dot_size,
            self.dot_size,
        )
    }
    pub fn pick(&self, x: f64) -> Option<i32> {
        let half = self.spacing() / 2.;
        (0..self.count).find(|&i| {
            let d = self.dot_rect(i);
            x >= d.x() - half && x < d.right() + half
        })
    }
    pub fn opacity(&self) -> f64 {
        if self.count > 1 { 1. } else { 0. }
    }
    pub fn alpha(&self, i: i32) -> f64 {
        if self.current == i { 1. } else { 0.5 }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dot_spacing_selection_alpha_and_hit_region_match_source() {
        let indicator = PageIndicator {
            count: 3,
            current: 1,
            dot_size: 7.,
        };
        assert_eq!(indicator.implicit_size(), SizeF::new(53., 19.));
        assert_eq!(indicator.dot_rect(1), RectF::new(23., 6., 7., 7.));
        assert_eq!(indicator.alpha(0), 0.5);
        assert_eq!(indicator.alpha(1), 1.);
        assert_eq!(indicator.pick(18.), Some(1));
        assert_eq!(indicator.pick(0.), None);
        assert_eq!(indicator.opacity(), 1.);
    }
}
