// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::panel_style::{glide, snap_to_device};
use lawn_toolkit::base::geometry::RectF;
pub const WIDTH: f64 = 320.;
pub const CONTENT_PADDING: f64 = 12.;
pub const HORIZONTAL_PADDING: f64 = 16.;
pub const SECTION_SPACING: f64 = 8.;
pub const BOTTOM_PADDING: f64 = 6.;
pub const BACKGROUND_MARGIN: f64 = 6.;
pub const GLYPH_SIZE: f64 = 16.;
pub const BADGE_SIZE: f64 = 28.;
pub const MIN_ROW_HEIGHT: f64 = 36.;
pub const BADGE_INSET: f64 = 4.;
pub const LIST_SPACING: f64 = 2.;
pub const FOOTER_GAP: f64 = 14.;
pub fn row_height(label_height: f64, detail_height: Option<f64>) -> f64 {
    MIN_ROW_HEIGHT.max(BADGE_SIZE.max(label_height + detail_height.map_or(0., |h| 3. + h)) + 8.)
}
pub fn list_height(rows: &[f64]) -> f64 {
    rows.iter().sum::<f64>() + rows.len().saturating_sub(1) as f64 * LIST_SPACING
}
/// Host-measured text metrics; no new text/glyph rendering is introduced.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelMetrics {
    pub width: f64,
    pub maximum_height: f64,
    pub title_cap_height: f64,
    pub link_cap_height: f64,
    pub body_visible: bool,
    pub body_height: f64,
    pub body_ink_inset: f64,
    pub scale: f64,
}
impl PanelMetrics {
    pub fn panel_width(self) -> f64 {
        if self.width > 0. { self.width } else { WIDTH }
    }
    pub fn baseline(self) -> f64 {
        HORIZONTAL_PADDING - CONTENT_PADDING + self.title_cap_height
    }
    pub fn header_height(self) -> f64 {
        self.baseline() + HORIZONTAL_PADDING - SECTION_SPACING
    }
    pub fn ink_inset(self) -> f64 {
        if self.body_visible {
            self.body_ink_inset
        } else {
            self.header_height() - self.baseline()
        }
    }
    pub fn footer_height(self) -> f64 {
        FOOTER_GAP - self.ink_inset() + 1. + FOOTER_GAP + self.link_cap_height + FOOTER_GAP
            - BOTTOM_PADDING
    }
    pub fn layout_height(self) -> f64 {
        self.header_height()
            + if self.body_visible {
                SECTION_SPACING + self.body_height
            } else {
                0.
            }
    }
    pub fn content_height(self) -> f64 {
        let height =
            (CONTENT_PADDING + self.layout_height() + self.footer_height() + BOTTOM_PADDING).ceil();
        if self.maximum_height > 0. {
            height.min(self.maximum_height)
        } else {
            height
        }
    }
    pub fn body_maximum_height(self) -> f64 {
        (self.maximum_height
            - CONTENT_PADDING
            - BOTTOM_PADDING
            - self.header_height()
            - self.footer_height()
            - SECTION_SPACING)
            .floor()
    }
    pub fn footer_top(self, shown_bottom: f64) -> f64 {
        (CONTENT_PADDING + self.layout_height())
            .min(self.content_height() - BOTTOM_PADDING - self.footer_height())
            + shown_bottom
            - self.content_height()
    }
    pub fn footer_line_y(self, shown_bottom: f64) -> f64 {
        snap_to_device(
            self.footer_top(shown_bottom) - self.ink_inset() + FOOTER_GAP,
            self.scale,
        )
    }
    pub fn clip(self, shown_bottom: f64) -> RectF {
        RectF::new(
            0.,
            CONTENT_PADDING,
            self.panel_width(),
            (self.footer_top(shown_bottom) - CONTENT_PADDING).max(0.),
        )
    }
    pub fn settings_link(self, shown_bottom: f64) -> RectF {
        let baseline = self.footer_line_y(shown_bottom) + 1. + FOOTER_GAP + self.link_cap_height;
        let cap_center = baseline - self.link_cap_height / 2.;
        let background_bottom = baseline + FOOTER_GAP - BACKGROUND_MARGIN;
        let top = snap_to_device(2. * cap_center - background_bottom, self.scale);
        RectF::new(
            BACKGROUND_MARGIN,
            top,
            self.panel_width() - 2. * BACKGROUND_MARGIN,
            background_bottom - top,
        )
    }
    /// Network/Bluetooth scroll area including the two separator gaps.
    pub fn list_body_height(self, listed: bool, rows: &[f64]) -> f64 {
        let lead = 14. - HORIZONTAL_PADDING + 1. + 14. - BADGE_INSET;
        if listed {
            lead + list_height(rows).min((self.body_maximum_height() - lead).max(0.))
        } else {
            0.
        }
    }
}
/// StatusPanelView's retargetable height tween. Presentation owner drives
/// normalised time; reached height is retained until collapse settles.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PanelHeight {
    pub shown: bool,
    pub shown_bottom: f64,
    pub reach: f64,
    from: f64,
    target: f64,
    pub running: bool,
}
impl PanelHeight {
    pub fn set_target(&mut self, target: f64, has_window: bool) {
        if self.running && target == self.target {
            return;
        }
        if !self.shown || !has_window {
            self.running = false;
            self.target = target;
            self.reach = target;
            self.shown_bottom = target;
            return;
        }
        if target == self.shown_bottom {
            self.target = target;
            return;
        }
        self.from = self.shown_bottom;
        self.target = target;
        self.reach = self.from.max(target);
        self.running = true;
    }
    pub fn sample(&mut self, t: f64) {
        if !self.running {
            return;
        }
        self.shown_bottom = self.from + (self.target - self.from) * glide(t);
        if t >= 1. {
            self.reach = self.target;
            self.running = false;
        }
    }
}
