// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license in LICENSE.chromium.
// Cutefish accelerator.h/.cpp; upstream chromium/src/ui/base/accelerators/accelerator.{h,cc}
// Revision: 8abbac30b9cf2fe976422c58c000c94685648b65
use crate::input::xkb_tracker::keysym_to_lower;
use std::{
    cmp::Ordering,
    hash::{Hash, Hasher},
};
use xkbcommon::xkb::{self, keysyms::*};
pub const SHIFT: u32 = 1;
pub const CONTROL: u32 = 2;
pub const ALT: u32 = 4;
pub const META: u32 = 8;
pub const ALT_GR: u32 = 16;
pub const MASK: u32 = 31;
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum KeyState {
    #[default]
    Pressed,
    Released,
}
#[derive(Default, Debug, Clone, Copy)]
pub struct Accelerator {
    pub keysym: u32,
    pub evdev_code: u32,
    modifiers: u32,
    pub key_state: KeyState,
}
impl Accelerator {
    pub const fn new(keysym: u32, modifiers: u32) -> Self {
        Self::at(keysym, 0, modifiers, KeyState::Pressed)
    }
    pub const fn at(keysym: u32, evdev_code: u32, modifiers: u32, key_state: KeyState) -> Self {
        Self {
            keysym,
            evdev_code,
            modifiers: modifiers & MASK,
            key_state,
        }
    }
    pub const fn modifiers(&self) -> u32 {
        self.modifiers
    }
    pub fn shortcut_text(self) -> String {
        let mut parts = Vec::new();
        for (flag, s) in [
            (CONTROL, "Ctrl"),
            (ALT, "Alt"),
            (SHIFT, "Shift"),
            (META, "Meta"),
            (ALT_GR, "AltGr"),
        ] {
            if self.modifiers & flag != 0 {
                parts.push(s)
            }
        }
        let key = keysym_text(self.keysym);
        let name = if key.is_empty() {
            keysym_name(self.keysym)
        } else {
            key
        };
        parts.push(&name);
        parts.join("+")
    }
    pub const fn source_hash(self) -> usize {
        (self.key_state as usize) | ((self.modifiers as usize) << 1) | ((self.keysym as usize) << 8)
    }
    pub(crate) fn stripped(self) -> Self {
        Self {
            evdev_code: 0,
            ..self
        }
    }
    fn identity(self) -> (u32, u32, KeyState) {
        (self.keysym, self.modifiers, self.key_state)
    }
}
impl PartialEq for Accelerator {
    fn eq(&self, other: &Self) -> bool {
        self.identity() == other.identity()
    }
}
impl Eq for Accelerator {}
impl PartialOrd for Accelerator {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Accelerator {
    fn cmp(&self, other: &Self) -> Ordering {
        self.identity().cmp(&other.identity())
    }
}
impl Hash for Accelerator {
    fn hash<H: Hasher>(&self, h: &mut H) {
        h.write_usize(self.source_hash())
    }
}
pub fn keysym_name(sym: u32) -> String {
    xkb::keysym_get_name(xkb::Keysym::new(sym))
}
pub fn keysym_from_name(name: &str) -> u32 {
    xkb::keysym_from_name(name.split('\0').next().unwrap_or(""), xkb::KEYSYM_NO_FLAGS).raw()
}
pub fn keysym_text(sym: u32) -> String {
    let s = xkb::Keysym::new(sym);
    if sym == KEY_space || xkb::keysym_to_utf32(s) < 0x21 {
        String::new()
    } else {
        lawn_toolkit::base::strings::to_upper(xkb::keysym_to_utf8(s))
    }
}
/// The evdev codes are the stable Linux input-event-codes.h numbers.
pub fn positional_us_keysym(code: u32, layout: u32) -> u32 {
    if matches!(code, 39 | 40 | 43 | 41 | 86) {
        let lower = keysym_to_lower(layout);
        if (KEY_a..=KEY_z).contains(&lower) || (KEY_0..=KEY_9).contains(&lower) {
            return 0;
        }
    }
    match code {
        12 => KEY_minus,
        13 => KEY_equal,
        53 => KEY_slash,
        26 => KEY_bracketleft,
        27 => KEY_bracketright,
        51 => KEY_comma,
        52 => KEY_period,
        39 => KEY_semicolon,
        40 => KEY_apostrophe,
        41 => KEY_grave,
        43 => KEY_backslash,
        86 => KEY_less,
        _ => 0,
    }
}
#[allow(non_upper_case_globals)]
pub fn is_modifier_keysym(sym: u32) -> bool {
    matches!(
        sym,
        KEY_Shift_L
            | KEY_Shift_R
            | KEY_Control_L
            | KEY_Control_R
            | KEY_Alt_L
            | KEY_Alt_R
            | KEY_Meta_L
            | KEY_Meta_R
            | KEY_Super_L
            | KEY_Super_R
            | KEY_Hyper_L
            | KEY_Hyper_R
            | KEY_ISO_Level3_Shift
            | KEY_ISO_Level5_Shift
            | KEY_Caps_Lock
            | KEY_Num_Lock
            | KEY_Scroll_Lock
    )
}
pub fn is_function_keysym(sym: u32) -> bool {
    (KEY_F1..=KEY_F24).contains(&sym)
}
