// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    launchpad_metrics::LaunchpadMetrics,
    launchpad_tween::{Tween, out_back, out_cubic},
};
use lawn_toolkit::base::geometry::{RectF, SizeF};
use xkbcommon::xkb::keysyms;
#[derive(Clone, Copy)]
pub struct SearchField {
    focused: bool,
    animated: bool,
    focus: Tween,
    opacity: Tween,
    glyph: Tween,
    placeholder_visible: bool,
}
impl Default for SearchField {
    fn default() -> Self {
        let mut a = Self {
            focused: false,
            animated: false,
            focus: Default::default(),
            opacity: Default::default(),
            glyph: Default::default(),
            placeholder_visible: true,
        };
        a.opacity.start(0., 0.18, 0., out_cubic, false);
        a.glyph.start(0., 1., 0., out_back, false);
        a
    }
}
impl SearchField {
    pub fn set_animated(&mut self, on: bool) {
        self.animated = on;
    }
    pub fn focus_changed(&mut self, on: bool) {
        if self.focused == on {
            return;
        }
        self.focused = on;
        self.focus.start(
            self.focus.value(),
            if on { 1. } else { 0. },
            220.,
            out_cubic,
            self.animated,
        );
        self.opacity.start(
            self.opacity.value(),
            if on { 0.28 } else { 0.18 },
            200.,
            out_cubic,
            self.animated,
        );
        self.glyph.start(
            self.glyph.value(),
            if on { 1.1 } else { 1. },
            260.,
            out_back,
            self.animated,
        );
    }
    pub fn tick(&mut self, ms: f64) {
        self.focus.tick(ms);
        self.opacity.tick(ms);
        self.glyph.tick(ms);
    }
    pub fn background_alpha(&self) -> f64 {
        self.opacity.value() * 0.46
    }
    pub fn glyph_scale(&self) -> f64 {
        self.glyph.value()
    }
    pub fn update_placeholder(&mut self, text: &str, preedit: &str) {
        self.placeholder_visible = text.is_empty() && preedit.is_empty();
    }
    pub fn placeholder_visible(&self) -> bool {
        self.placeholder_visible
    }
    pub fn margins(&self, m: &LaunchpadMetrics) -> (f64, f64) {
        (
            if self.focused {
                12. + (m.search_icon_size + m.search_icon_gap) as f64
            } else {
                12.
            },
            12.,
        )
    }
    pub fn layout(
        &self,
        bounds: SizeF,
        label: SizeF,
        m: &LaunchpadMetrics,
    ) -> (RectF, RectF, RectF) {
        let icon = m.search_icon_size as f64;
        let gap = m.search_icon_gap as f64;
        let label = SizeF::new(label.width.ceil(), label.height);
        let width = icon
            + if self.placeholder_visible {
                gap + label.width
            } else {
                0.
            };
        let center = (bounds.width - width) / 2.;
        (
            RectF::new(
                (center + (12. - center) * self.focus.value()).round(),
                0.,
                width,
                bounds.height,
            ),
            RectF::new(0., (bounds.height - icon) / 2., icon, icon),
            RectF::new(
                icon + gap,
                (bounds.height - label.height) / 2.,
                label.width,
                label.height,
            ),
        )
    }
    pub fn routes_to_view(sym: u32, no_modifier: bool) -> bool {
        match sym {
            keysyms::KEY_Escape
            | keysyms::KEY_Up
            | keysyms::KEY_Down
            | keysyms::KEY_Return
            | keysyms::KEY_KP_Enter => true,
            keysyms::KEY_Left | keysyms::KEY_Right => no_modifier,
            _ => false,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ime_preedit_hides_placeholder_and_keyboard_selects_only_unmodified_arrows() {
        let mut f = SearchField::default();
        let m = LaunchpadMetrics::compute(lawn_toolkit::base::geometry::Size::new(800, 500));
        let b = SizeF::new(300., 38.);
        let l = SizeF::new(71.4, 16.);
        assert_eq!(f.layout(b, l, &m).0.x(), 103.);
        f.focus_changed(true);
        assert_eq!(f.layout(b, l, &m).0.x(), 12.);
        assert_eq!(f.margins(&m), (34., 12.));
        f.update_placeholder("", "候");
        assert!(!f.placeholder_visible());
        assert_eq!(f.layout(b, l, &m).0.width(), 16.);
        f.set_animated(true);
        f.focus_changed(false);
        f.tick(260.);
        assert!((f.background_alpha() - 0.18 * 0.46).abs() < 1e-9);
        assert!(SearchField::routes_to_view(keysyms::KEY_Right, true));
        assert!(!SearchField::routes_to_view(keysyms::KEY_Right, false));
        assert!(SearchField::routes_to_view(keysyms::KEY_Escape, false));
    }
}
