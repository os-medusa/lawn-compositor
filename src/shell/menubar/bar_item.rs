// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Pure geometry and pointer state of the original BarContext / BarItem.
// UI owner uses Toolkit painter/font/icon, supplying the actual output scale.
use lawn_toolkit::ui::geometry::{Color, PointF, RectF, SizeF};
pub const ICON_SIZE: f64 = 16.;
pub const FONT_POINT_SIZE: f64 = 10.;
pub const EDGE_MARGIN: f64 = 12.;
pub const ITEM_GAP: f64 = 12.;
pub const HIGHLIGHT_GAP: f64 = 6.;
pub const SMALL_SPACING: f64 = 6.;
pub fn text_color(light: bool) -> Color {
    if light {
        Color {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        }
    } else {
        Color {
            r: 0,
            g: 0,
            b: 0,
            a: 217,
        }
    }
}
pub fn menu_text_color(light: bool) -> Color {
    if light {
        text_color(true)
    } else {
        Color {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        }
    }
}
fn anchor_centre(length: f64) -> f64 {
    if length as i32 % 2 != 0 {
        (length + 1.) / 2.
    } else {
        length / 2.
    }
}
pub fn shadow_box(content: RectF) -> RectF {
    RectF {
        x: anchor_centre(content.width) - anchor_centre(content.width + 16.),
        y: anchor_centre(content.height) - anchor_centre(content.height + 16.) + 1.,
        width: content.width + 16.,
        height: content.height + 16.,
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerEvent {
    pub position: PointF,
    pub button: u32,
    pub click_count: u32,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerAction {
    Pressed(PointerEvent),
    DoubleClicked(PointerEvent),
    Clicked(PointerEvent),
    PositionChanged(PointerEvent),
    Entered,
}
#[derive(Default)]
pub struct BarItem {
    size: SizeF,
    left: f64,
    right: f64,
    glyph: f64,
    checked: bool,
    context_menu_pressed: bool,
    pressed: bool,
    double_clicked: bool,
    pressed_button: u32,
    press_position: PointF,
}
impl BarItem {
    pub fn set_size(&mut self, size: SizeF) {
        self.size = size;
    }
    pub fn set_insets(&mut self, l: f64, r: f64) {
        self.left = l;
        self.right = r;
    }
    pub fn left_inset(&self) -> f64 {
        self.left
    }
    pub fn right_inset(&self) -> f64 {
        self.right
    }
    pub fn centre_offset(&self) -> f64 {
        (self.left - self.right) / 2.
    }
    pub fn set_glyph_width(&mut self, w: f64) {
        self.glyph = w;
    }
    pub fn set_checked(&mut self, v: bool) {
        self.checked = v;
    }
    pub fn is_checked(&self) -> bool {
        self.checked
    }
    pub fn set_context_menu_pressed(&mut self, v: bool) {
        self.context_menu_pressed = v;
    }
    pub fn centred(&self, s: SizeF) -> RectF {
        RectF {
            x: anchor_centre(self.size.width) - anchor_centre(s.width) + self.centre_offset(),
            y: anchor_centre(self.size.height) - anchor_centre(s.height),
            width: s.width,
            height: s.height,
        }
    }
    pub fn is_plate_shown(&self) -> bool {
        self.checked || self.context_menu_pressed
    }
    fn plate_width(&self, scale: f64) -> f64 {
        let mut pixels = ((self.size.width - self.left - self.right) * scale).round();
        if self.glyph > 0. && (pixels - (self.glyph * scale).round()) % 2. != 0. {
            pixels -= 1.;
        }
        pixels / scale
    }
    pub fn plate_rect(&self, scale: f64) -> RectF {
        if !self.is_plate_shown() {
            return Default::default();
        }
        let w = self.plate_width(if scale > 0. { scale } else { 1. });
        RectF {
            x: self.left + (self.size.width - self.left - self.right - w) / 2.,
            y: 4.,
            width: w,
            height: self.size.height - 8.,
        }
    }
    pub fn plate_color(light: bool) -> Color {
        if light {
            Color {
                r: 255,
                g: 255,
                b: 255,
                a: 51,
            }
        } else {
            Color {
                r: 0,
                g: 0,
                b: 0,
                a: 26,
            }
        }
    }
    pub fn is_pressed(&self) -> bool {
        self.pressed
    }
    pub fn press_position(&self) -> PointF {
        self.press_position
    }
    pub fn pointer_enter(&self) -> PointerAction {
        PointerAction::Entered
    }
    pub fn pointer_press(&mut self, e: PointerEvent, has_double_click: bool) -> PointerAction {
        self.pressed = true;
        self.pressed_button = e.button;
        self.press_position = e.position;
        self.double_clicked = e.click_count == 2 && has_double_click;
        if self.double_clicked {
            PointerAction::DoubleClicked(e)
        } else {
            PointerAction::Pressed(e)
        }
    }
    pub fn pointer_move(&self, e: PointerEvent) -> PointerAction {
        PointerAction::PositionChanged(e)
    }
    pub fn cancel_press(&mut self) {
        self.pressed = false;
        self.double_clicked = false;
    }
    pub fn pointer_release(&mut self, mut e: PointerEvent) -> Option<PointerAction> {
        let local = RectF {
            x: 0.,
            y: 0.,
            width: self.size.width,
            height: self.size.height,
        };
        let click = self.pressed && local.contains(e.position) && !self.double_clicked;
        self.cancel_press();
        if click {
            e.button = self.pressed_button;
            Some(PointerAction::Clicked(e))
        } else {
            None
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn plate_aligns_glyph_on_whole_device_pixels_and_press_preserves_button() {
        let mut b = BarItem::default();
        b.set_size(SizeF {
            width: 39.,
            height: 32.,
        });
        b.set_insets(3., 3.);
        b.set_glyph_width(16.);
        b.set_checked(true);
        let p = b.plate_rect(1.);
        assert_eq!((p.x, p.y, p.width, p.height), (3.5, 4., 32., 24.));
        let p = b.plate_rect(2.);
        assert_eq!(p.width, 33.);
        assert_eq!(((p.width * 2.).round() - (16f64 * 2.).round()) % 2., 0.);
        let e = PointerEvent {
            position: PointF { x: 12., y: 14. },
            button: 273,
            click_count: 1,
        };
        assert_eq!(b.pointer_press(e, true), PointerAction::Pressed(e));
        assert_eq!(
            b.pointer_release(PointerEvent { button: 272, ..e }),
            Some(PointerAction::Clicked(e))
        );
        let d = PointerEvent {
            click_count: 2,
            ..e
        };
        assert_eq!(b.pointer_press(d, true), PointerAction::DoubleClicked(d));
        assert_eq!(b.pointer_release(d), None);
        b.pointer_press(e, false);
        b.cancel_press();
        assert_eq!(b.pointer_release(e), None);
    }
}
