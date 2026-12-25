// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Cutefish menu_shortcut.{h,cpp}.
use super::{accelerator::*, actions::Action};
use crate::input::{
    key_translator::{PressedShortcut, pressed_shortcut},
    types::ShortcutConvention,
    xkb_tracker::{XkbTracker, keysym_to_lower},
};
use lawn_toolkit::ui::event::{ALT_MODIFIER, CONTROL_MODIFIER, SHIFT_MODIFIER, SUPER_MODIFIER};
use xkbcommon::xkb::{self, keysyms::*};
#[derive(Clone, Copy, Default, Debug)]
pub struct PressedKey {
    pub keysym: u32,
    pub shifted: u32,
    pub latin: u32,
    pub modifiers: u32,
}
pub fn pressed_key(xkb: &XkbTracker, keysym: u32, modifiers: u32, code: u32) -> PressedKey {
    PressedKey {
        keysym,
        shifted: xkb.shifted_keysym(code),
        latin: xkb.latin_keysym(code),
        modifiers,
    }
}
#[derive(Clone, Copy)]
pub struct MenuShortcutContext<'a> {
    pub convention: ShortcutConvention,
    pub terminal: bool,
    pub binds_command: bool,
    pub lookup: Option<&'a dyn Fn(Accelerator) -> Option<Action>>,
}
impl MenuShortcutContext<'_> {
    fn resolve(self, key: &str, mods: u32) -> Option<(u32, PressedShortcut)> {
        let mut sym = 0;
        if key.len() == 1 {
            sym = xkb::utf32_to_keysym(key.as_bytes()[0].to_ascii_lowercase() as u32).raw()
        }
        if sym == 0 {
            sym = keysym_from_name(key)
        }
        if sym == 0 {
            return None;
        }
        let ctrl = mods & CONTROL_MODIFIER != 0;
        let alt = mods & ALT_MODIFIER != 0;
        let shift = mods & SHIFT_MODIFIER != 0;
        let mut p = pressed_shortcut(self.convention, self.terminal, sym, ctrl, alt, shift);
        if p.command && !self.binds_command {
            let flags = META | (if p.alt { ALT } else { 0 }) | (if p.shift { SHIFT } else { 0 });
            if self
                .lookup
                .and_then(|f| f(Accelerator::new(sym, flags)))
                .is_some_and(|a| a != Action::QuitApplication)
            {
                p = PressedShortcut {
                    command: false,
                    control: ctrl,
                    alt,
                    shift,
                };
            }
        }
        Some((sym, p))
    }
    pub fn text(self, key: &str, mods: u32) -> String {
        let Some((sym, p)) = self.resolve(key, mods) else {
            return String::new();
        };
        let mut t = String::new();
        for (on, s) in [
            (p.control, "Ctrl+"),
            (p.command, "Command+"),
            (p.alt, "Alt+"),
            (p.shift, "Shift+"),
            (mods & SUPER_MODIFIER != 0, "Super+"),
        ] {
            if on {
                t.push_str(s)
            }
        }
        if key.len() == 1 && key.as_bytes()[0].is_ascii_lowercase() {
            t.push(key.as_bytes()[0].to_ascii_uppercase() as char)
        } else if key.len() == 1 && key.as_bytes()[0].is_ascii_control() {
            t.push_str(&keysym_name(sym))
        } else {
            t.push_str(key)
        }
        t
    }
}
pub fn menu_shortcut_can_match(sym: u32, mods: u32) -> bool {
    sym != 0 && !is_modifier_keysym(sym) && ((mods & (CONTROL | ALT | META)) != 0 || sym >= 0xff00)
}
pub struct MenuShortcutPress<'a> {
    context: MenuShortcutContext<'a>,
    key: PressedKey,
    keypad: u32,
}
impl<'a> MenuShortcutPress<'a> {
    #[allow(non_upper_case_globals)]
    pub fn new(context: MenuShortcutContext<'a>, mut key: PressedKey) -> Self {
        key.keysym = keysym_to_lower(key.keysym);
        key.shifted = keysym_to_lower(key.shifted);
        key.latin = keysym_to_lower(key.latin);
        let keypad = match key.keysym {
            KEY_KP_Add => KEY_plus,
            KEY_KP_Subtract => KEY_minus,
            KEY_KP_Multiply => KEY_asterisk,
            KEY_KP_Divide => KEY_slash,
            _ => 0,
        };
        Self {
            context,
            key,
            keypad,
        }
    }
    pub fn matches(&self, key: &str, mods: u32) -> bool {
        let Some((sym, p)) = self.context.resolve(key, mods) else {
            return false;
        };
        let wanted = (if p.control { CONTROL } else { 0 })
            | (if p.command || mods & SUPER_MODIFIER != 0 {
                META
            } else {
                0
            })
            | (if p.alt { ALT } else { 0 })
            | (if p.shift { SHIFT } else { 0 });
        let press = self.key.modifiers & MASK;
        if (sym == self.key.keysym || sym == self.keypad) && press == wanted {
            return true;
        }
        if sym == self.key.shifted && sym != self.key.keysym {
            if press & SHIFT != 0 && (press == wanted || (press & !SHIFT) == wanted) {
                return true;
            }
            if sym == KEY_plus && press == wanted {
                return true;
            }
        }
        sym == self.key.latin && press == wanted
    }
}
