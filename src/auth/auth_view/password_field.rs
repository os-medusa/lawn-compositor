// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! PasswordInput and PasswordField presentation policy from auth_view.cpp.
//! Only receives "field empty" and interaction flags; never stores, formats,
//! logs, or reads a credential. Actual text stays in the secure editor.
use lawn_toolkit::{
    base::geometry::{RectF, SizeF},
    ui::cell_layout::centered_start,
};
use xkbcommon::xkb::keysyms;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Submission {
    Ignore,
    KeepField,
    ClearBeforeSending,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyRoute {
    Editor,
    Consumed,
    Submit,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldPolicy {
    pub enabled: bool,
    pub interactive: bool,
    pub waiting: bool,
    pub secret: bool,
}
impl FieldPolicy {
    pub const CLIPBOARD_ENABLED: bool = false;
    pub const CONTEXT_MENU_ENABLED: bool = false;
    pub const MASK: &str = "•";
    pub fn submission(self, empty: bool) -> Submission {
        if !self.enabled || (!self.interactive && empty) {
            Submission::Ignore
        } else if self.interactive {
            Submission::ClearBeforeSending
        } else {
            Submission::KeepField
        }
    }
    pub fn key(self, sym: u32, control: bool, shift: bool) -> KeyRoute {
        if !self.enabled {
            return KeyRoute::Consumed;
        }
        if self.interactive && !self.waiting {
            return if matches!(sym, keysyms::KEY_Return | keysyms::KEY_KP_Enter) {
                KeyRoute::Submit
            } else {
                KeyRoute::Consumed
            };
        }
        if matches!(
            sym,
            keysyms::KEY_XF86Copy | keysyms::KEY_XF86Cut | keysyms::KEY_XF86Paste
        ) || (sym == keysyms::KEY_Insert && (control || shift))
        {
            KeyRoute::Consumed
        } else {
            KeyRoute::Editor
        }
    }
    pub fn clear_on_conversation_update(self, next: Self) -> bool {
        self.waiting && !next.waiting
    }
    pub fn look(
        self,
        empty: bool,
        has_focus: bool,
        keyboard_focus: bool,
        hover: bool,
        press: bool,
    ) -> FieldLook {
        let active = self.enabled && (self.interactive || !empty);
        let focused = has_focus && keyboard_focus;
        let hovered = hover && active;
        FieldLook {
            fill_alpha: if !self.enabled {
                0.12
            } else if focused {
                0.26
            } else {
                0.20
            },
            border_alpha: if !self.enabled {
                0.16
            } else if focused {
                0.50
            } else {
                0.32
            },
            placeholder_visible: empty,
            go_enabled: active,
            go_alpha: if hovered && press {
                0.14
            } else if hovered {
                0.32
            } else {
                0.22
            },
            go_opacity: if active { 1. } else { 0.35 },
        }
    }
}
pub struct FieldLook {
    pub fill_alpha: f64,
    pub border_alpha: f64,
    pub placeholder_visible: bool,
    pub go_enabled: bool,
    pub go_alpha: f64,
    pub go_opacity: f64,
}
pub struct PillLayout {
    pub pill: RectF,
    pub prompt: RectF,
    pub input: RectF,
    pub go: RectF,
    pub caption: RectF,
    pub cover: RectF,
}
pub fn layout(rect: RectF, shake: f64, prompt: SizeF, caption_height: f64) -> PillLayout {
    let w = rect.width();
    let h = rect.height();
    let space = (w - 14. - 40.).max(0.);
    PillLayout {
        pill: RectF::new(rect.x() + shake, rect.y(), w, h),
        prompt: RectF::new(
            14.,
            centered_start(h, prompt.height),
            prompt.width.min(space),
            prompt.height,
        ),
        input: RectF::new(14., 0., w - 14. - 40., h),
        go: RectF::new(w - 4. - 24., centered_start(h, 24.), 24., 24.),
        caption: RectF::new(
            rect.x(),
            rect.y() + centered_start(h, caption_height),
            w,
            caption_height,
        ),
        cover: rect,
    }
}
pub fn border_at_scale(scale: f64) -> f64 {
    (scale + 1e-3).floor().max(1.) / scale
}
pub fn shake_at(milliseconds: f64, from: f64) -> f64 {
    let first = milliseconds < 200.;
    let t = if first {
        milliseconds
    } else {
        milliseconds - 200.
    };
    let start = if first { from } else { 0. };
    let o = |t: f64| 1. - (1. - t).powi(2);
    let io = |t: f64| {
        if t < 0.5 {
            2. * t * t
        } else {
            1. - (-2. * t + 2.).powi(2) / 2.
        }
    };
    if t < 50. {
        start + (-8. - start) * o(t / 50.)
    } else if t < 150. {
        -8. + 16. * io((t - 50.) / 100.)
    } else {
        8. - 8. * ((t - 150.) / 50.).min(1.).powi(2)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interactive_prompts_clear_and_lock_keeps_submission_until_rejection() {
        let lock = FieldPolicy {
            enabled: true,
            interactive: false,
            waiting: false,
            secret: true,
        };
        assert_eq!(lock.submission(true), Submission::Ignore);
        assert_eq!(lock.submission(false), Submission::KeepField);
        let mut greet = FieldPolicy {
            interactive: true,
            ..lock
        };
        assert_eq!(greet.submission(true), Submission::ClearBeforeSending);
        assert_eq!(greet.key(keysyms::KEY_a, false, false), KeyRoute::Consumed);
        assert_eq!(
            greet.key(keysyms::KEY_Return, false, false),
            KeyRoute::Submit
        );
        greet.waiting = true;
        assert_eq!(greet.key(keysyms::KEY_a, false, false), KeyRoute::Editor);
        assert!(greet.clear_on_conversation_update(FieldPolicy {
            waiting: false,
            ..greet
        }));
        for sym in [
            keysyms::KEY_XF86Copy,
            keysyms::KEY_XF86Cut,
            keysyms::KEY_XF86Paste,
        ] {
            assert_eq!(lock.key(sym, false, false), KeyRoute::Consumed);
        }
        assert_eq!(
            lock.key(keysyms::KEY_Insert, false, true),
            KeyRoute::Consumed
        );
        assert_eq!(
            greet.key(keysyms::KEY_Insert, true, false),
            KeyRoute::Consumed
        );
        let disabled = FieldPolicy {
            enabled: false,
            ..lock
        };
        assert_eq!(disabled.submission(false), Submission::Ignore);
        let look = disabled.look(false, true, true, true, true);
        assert!(!look.go_enabled);
        assert_eq!(look.go_opacity, 0.35);
    }
    #[test]
    fn pill_geometry_goes_before_button_and_shake_uses_source_keyframes() {
        let r = RectF::new(0., 0., 200., 32.);
        let layout = layout(r, -8., SizeF::new(220., 15.), 12.);
        assert_eq!(layout.cover, r);
        assert_eq!(layout.pill, RectF::new(-8., 0., 200., 32.));
        assert_eq!(layout.go, RectF::new(172., 4., 24., 24.));
        assert_eq!(layout.input.width(), 146.);
        assert_eq!(layout.prompt.width(), 146.);
        assert_eq!(border_at_scale(2.), 1.);
        assert_eq!(border_at_scale(1.5), 1. / 1.5);
        for (t, x) in [
            (0., 3.),
            (50., -8.),
            (100., 0.),
            (150., 8.),
            (200., 0.),
            (250., -8.),
            (400., 0.),
        ] {
            assert_eq!(shake_at(t, 3.), x);
        }
    }
}
