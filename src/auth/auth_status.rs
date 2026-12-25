// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Status-icon placement from auth_status.cpp. Inputs are the visible
//! StatusIcon::preferredWidth values, not glyph widths. No input target.
pub const HEIGHT: f64 = 32.0;
// BarContext::kEdgeMargin, kItemGap, kHighlightGap.
const LAST_RIGHT: f64 = 12.0 - (12.0 - 6.0) / 2.0;
const INSET: f64 = 6.0 / 2.0;
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Icon {
    Battery,
    Network,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedIcon {
    pub icon: Icon,
    pub x: f64,
    pub width: f64,
    pub height: f64,
    pub left_inset: f64,
    pub right_inset: f64,
}
#[derive(Default)]
pub struct AuthStatus {
    pub battery_width: Option<f64>,
    pub network_width: Option<f64>,
    pub light_contents: bool,
}
impl AuthStatus {
    pub fn set_light_contents(&mut self, light: bool) -> bool {
        let changed = self.light_contents != light;
        self.light_contents = light;
        changed
    }
    fn shown_icons(&self) -> impl Iterator<Item = (Icon, f64)> {
        [
            (Icon::Battery, self.battery_width),
            (Icon::Network, self.network_width),
        ]
        .into_iter()
        .filter_map(|(i, w)| Some((i, w?)))
    }
    pub fn preferred_width(&self) -> f64 {
        if self.shown_icons().next().is_none() {
            return 0.;
        }
        self.shown_icons().map(|(_, w)| w).sum::<f64>() + LAST_RIGHT - INSET
    }
    pub fn layout(&self, width: f64, height: f64) -> Vec<PlacedIcon> {
        let mut right = width;
        self.shown_icons()
            .enumerate()
            .map(|(idx, (icon, w))| {
                let r = if idx == 0 { LAST_RIGHT } else { INSET };
                let width = w + r - INSET;
                right -= width;
                PlacedIcon {
                    icon,
                    x: right,
                    width,
                    height,
                    left_inset: INSET,
                    right_inset: r,
                }
            })
            .collect()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_icons_sit_in_top_right_corner() {
        let mut s = AuthStatus::default();
        assert_eq!(s.preferred_width(), 0.);
        assert!(s.layout(64., HEIGHT).is_empty());
        s.network_width = Some(16.);
        assert_eq!(s.preferred_width(), 22.);
        assert_eq!(s.layout(80., HEIGHT)[0].x, 58.);
        s.battery_width = Some(22.);
        assert_eq!(s.preferred_width(), 44.);
        let icons = s.layout(80., HEIGHT);
        assert_eq!(
            (icons[0].icon, icons[0].x, icons[0].right_inset),
            (Icon::Battery, 52., 9.)
        );
        assert_eq!(
            (icons[1].icon, icons[1].x, icons[1].right_inset),
            (Icon::Network, 36., 3.)
        );
        assert!(s.set_light_contents(true));
        assert!(!s.set_light_contents(true));
    }
}
