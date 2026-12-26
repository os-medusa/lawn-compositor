// Copyright 2022 - 2025 Zed Industries, Inc.
// Copyright 2026 Longbridge.
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: Apache-2.0
//
// Native Linux keysym mapping adapted from gpui-fast-linux 0.1.24,
// src/linux/platform.rs (guess_ascii, keystroke_from_xkb) and
// src/linux/wayland/{client,window}.rs. See LICENSE.gpui-fast-linux.
//
//! Adapter at the embedded GPUI platform boundary. It reads the existing
//! delivered Seat XKB tracker and source event, not another keyboard state.
//! The actual host owns callback propagation, PlatformInputHandler and IME.
use crate::{input::xkb_tracker::XkbTracker, shell::shell_keyboard::shell_xkb_modifiers};
use gpui::{
    Capslock, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, ModifiersChangedEvent, PlatformInput,
};
use lawn_toolkit::ui::event::{
    ALT_MODIFIER, CONTROL_MODIFIER, KeyEvent, SHIFT_MODIFIER, SUPER_MODIFIER,
};
use xkbcommon::xkb::{self, Keysym};

pub fn modifiers(flags: u32) -> Modifiers {
    Modifiers {
        shift: flags & SHIFT_MODIFIER != 0,
        control: flags & CONTROL_MODIFIER != 0,
        alt: flags & ALT_MODIFIER != 0,
        platform: flags & SUPER_MODIFIER != 0,
        function: false,
    }
}
pub fn modifiers_input(flags: u32, capslock: bool) -> PlatformInput {
    PlatformInput::ModifiersChanged(ModifiersChangedEvent {
        modifiers: modifiers(flags),
        capslock: Capslock { on: capslock },
    })
}

/// Pinned GPUI Linux physical ASCII fallback for non-Latin layouts.
/// Input uses XKB keycodes (evdev + 8), not protocol serials.
fn guess_ascii(keycode: u32, shift: bool) -> Option<char> {
    Some(match (keycode, shift) {
        (24, _) => 'q',
        (25, _) => 'w',
        (26, _) => 'e',
        (27, _) => 'r',
        (28, _) => 't',
        (29, _) => 'y',
        (30, _) => 'u',
        (31, _) => 'i',
        (32, _) => 'o',
        (33, _) => 'p',
        (34, false) => '[',
        (34, true) => '{',
        (35, false) => ']',
        (35, true) => '}',
        (38, _) => 'a',
        (39, _) => 's',
        (40, _) => 'd',
        (41, _) => 'f',
        (42, _) => 'g',
        (43, _) => 'h',
        (44, _) => 'j',
        (45, _) => 'k',
        (46, _) => 'l',
        (47, false) => ';',
        (47, true) => ':',
        (48, false) => '\'',
        (48, true) => '"',
        (49, false) => '\u{60}',
        (49, true) => '~',
        (51, false) => '\\',
        (51, true) => '|',
        (52, _) => 'z',
        (53, _) => 'x',
        (54, _) => 'c',
        (55, _) => 'v',
        (56, _) => 'b',
        (57, _) => 'n',
        (58, _) => 'm',
        (59, false) => ',',
        (59, true) => '>',
        (60, false) => '.',
        (60, true) => '<',
        (61, false) => '/',
        (61, true) => '?',
        _ => return None,
    })
}
fn key_name(symbol: Keysym, keycode: u32, utf32: u32, utf8: &str, shift: bool) -> String {
    let alias = match symbol {
        Keysym::Return => "enter",
        Keysym::Prior | Keysym::KP_Prior => "pageup",
        Keysym::Next | Keysym::KP_Next => "pagedown",
        Keysym::ISO_Left_Tab | Keysym::Tab => "tab",
        Keysym::XF86_Back => "back",
        Keysym::XF86_Forward => "forward",
        Keysym::XF86_Cut => "cut",
        Keysym::XF86_Copy => "copy",
        Keysym::XF86_Paste => "paste",
        Keysym::XF86_New => "new",
        Keysym::XF86_Open => "open",
        Keysym::XF86_Save => "save",
        Keysym::comma => ",",
        Keysym::period => ".",
        Keysym::less => "<",
        Keysym::greater => ">",
        Keysym::slash => "/",
        Keysym::question => "?",
        Keysym::semicolon => ";",
        Keysym::colon => ":",
        Keysym::apostrophe => "'",
        Keysym::quotedbl => "\"",
        Keysym::bracketleft => "[",
        Keysym::braceleft => "{",
        Keysym::bracketright => "]",
        Keysym::braceright => "}",
        Keysym::backslash => "\\",
        Keysym::bar => "|",
        Keysym::grave => "\u{60}",
        Keysym::asciitilde => "~",
        Keysym::exclam => "!",
        Keysym::at => "@",
        Keysym::numbersign => "#",
        Keysym::dollar => "$",
        Keysym::percent => "%",
        Keysym::asciicircum => "^",
        Keysym::ampersand => "&",
        Keysym::asterisk => "*",
        Keysym::parenleft => "(",
        Keysym::parenright => ")",
        Keysym::minus => "-",
        Keysym::underscore => "_",
        Keysym::equal => "=",
        Keysym::plus => "+",
        Keysym::space => "space",
        Keysym::BackSpace => "backspace",
        Keysym::Delete => "delete",
        Keysym::Escape => "escape",
        Keysym::Left => "left",
        Keysym::Right => "right",
        Keysym::Up => "up",
        Keysym::Down => "down",
        Keysym::Home => "home",
        Keysym::End => "end",
        Keysym::Insert => "insert",
        _ => {
            let name = xkb::keysym_get_name(symbol).to_lowercase();
            if symbol.is_keypad_key() {
                return name.replace("kp_", "");
            }
            if let Some(key) = utf8.chars().next()
                && utf8.len() == 1
                && key.is_ascii()
            {
                if key.is_ascii_graphic() {
                    return utf8.to_lowercase();
                }
                // Ctrl letters map back to the physical letter. Preserve
                // digit names when Ctrl-0..9 produce control characters.
                if utf32 <= 0x1f && !name.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                    return ((utf32 as u8 + 0x40) as char)
                        .to_ascii_lowercase()
                        .to_string();
                }
                return name;
            }
            return guess_ascii(keycode, shift).map_or(name, |key| key.to_string());
        }
    };
    alias.to_owned()
}
/// Convert the actual already-delivered source key while the same client
/// XKB tracker still represents that event. Call synchronously, build the
/// owned PlatformInput, then release the tracker borrow **before** invoking
/// GPUI's input callback. No native composition or repeat is scheduled here.
/// Modifier keys use the separate actual source modifiers callback.
///
/// The underlying native XKB UTF-8/UTF-32 are necessary: source KeyEvent.text
/// uses the raw keysym (e.g. Ctrl+C still has "c"), while native GPUI suppresses
/// key_char for control characters.
pub fn keyboard_input(
    event: &KeyEvent,
    pressed: bool,
    tracker: &XkbTracker,
) -> Option<PlatformInput> {
    if tracker.keysym(event.keycode) != event.key || shell_xkb_modifiers(tracker) != event.modifiers
    {
        return None; // reject a mismatching delivered snapshot
    }
    let symbol = Keysym::new(event.key);
    if symbol.is_modifier_key() {
        return None;
    }
    let (utf32, utf8) = tracker.native_key_text(event.keycode)?;
    let code = event.keycode.checked_add(XkbTracker::EVDEV_TO_XKB_OFFSET)?;
    let mut modifiers = modifiers(event.modifiers);
    let key = key_name(symbol, code, utf32, &utf8, modifiers.shift);
    // Native GPUI includes shift for uppercase alphabetic keys and named
    // keys such as Shift+Tab, not single punctuation/number characters.
    if modifiers.shift && key.chars().count() == 1 && key.to_lowercase() == key.to_uppercase() {
        modifiers.shift = false;
    }
    let key_char = (utf32 >= 32 && utf32 != 127 && !utf8.is_empty()).then_some(utf8);
    let keystroke = Keystroke {
        modifiers,
        key,
        key_char,
    };
    if pressed {
        Some(PlatformInput::KeyDown(KeyDownEvent {
            keystroke,
            is_held: event.repeat,
            prefer_character_input: false,
        }))
    } else {
        Some(PlatformInput::KeyUp(KeyUpEvent { keystroke }))
    }
}

/// Exact GPUI Linux window fallback *predicate*. The single actual host
/// first dispatches the owned PlatformInput to its native callback. Only
/// if it propagated may that host's existing PlatformInputHandler insert
/// this text once. Never invoke this on IME edits or create a second editor.
pub fn unhandled_printable_text(input: &PlatformInput, propagate: bool) -> Option<&str> {
    if !propagate {
        return None;
    }
    let PlatformInput::KeyDown(event) = input else {
        return None;
    };
    event
        .keystroke
        .modifiers
        .is_subset_of(&Modifiers::shift())
        .then_some(event.keystroke.key_char.as_deref())
        .flatten()
}
