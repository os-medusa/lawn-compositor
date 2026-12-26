// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
#![cfg(feature = "gpui-content")]
use gpui::{KeyDownEvent, KeyUpEvent, Modifiers, PlatformInput};
use lawn_compositor::{
    input::{evdev_codes as ev, xkb_tracker::XkbTracker},
    toolkit::gpui_input::{keyboard_input, modifiers_input, unhandled_printable_text},
};
use lawn_toolkit::ui::event::{
    ALT_MODIFIER, CONTROL_MODIFIER, KeyEvent, SHIFT_MODIFIER, SUPER_MODIFIER,
};
use xkbcommon::xkb::{self, Keysym};

// Additional Linux input-event-codes.h keys used in this fixture.
const KEY_ENTER: u32 = 28;
const KEY_KPENTER: u32 = 96;
const KEY_PAGEUP: u32 = 104;
const KEY_APOSTROPHE: u32 = 40;

fn tracker(layout: &str) -> XkbTracker {
    let mut xkb = XkbTracker::default();
    assert!(xkb.update_keyboard_layout(layout));
    xkb
}
/// As at source ShellInput: text is from the actual keysym, not the native
/// GPUI XKB control transformation. This fixture does not fabricate symbols.
fn event(xkb: &XkbTracker, code: u32, repeat: bool) -> KeyEvent {
    let key = xkb.keysym(code);
    let text = char::from_u32(xkb::keysym_to_utf32(Keysym::new(key)))
        .filter(|&ch| ch >= ' ' && ch != '\x7f')
        .map_or_else(String::new, |ch| ch.to_string());
    let modifiers = [
        (xkb::MOD_NAME_SHIFT, SHIFT_MODIFIER),
        (xkb::MOD_NAME_CTRL, CONTROL_MODIFIER),
        (xkb::MOD_NAME_ALT, ALT_MODIFIER),
        (xkb::MOD_NAME_LOGO, SUPER_MODIFIER),
    ]
    .into_iter()
    .fold(0, |flags, (name, flag)| {
        flags | if xkb.modifier_active(name) { flag } else { 0 }
    });
    KeyEvent {
        key,
        keycode: code,
        modifiers,
        text,
        repeat,
    }
}
fn down(xkb: &mut XkbTracker, code: u32) -> PlatformInput {
    xkb.update_key(code, true);
    keyboard_input(&event(xkb, code, false), true, xkb).unwrap()
}
fn key_down(input: &PlatformInput) -> &KeyDownEvent {
    let PlatformInput::KeyDown(key) = input else {
        panic!("expected actual GPUI KeyDownEvent")
    };
    key
}

#[test]
fn native_gpui_keys_use_delivered_xkb_text_and_single_fallback_predicate() {
    let mut xkb = tracker("us");
    xkb.update_key(ev::KEY_LEFTCTRL, true);
    let modifier = event(&xkb, ev::KEY_LEFTCTRL, false);
    assert!(keyboard_input(&modifier, true, &xkb).is_none());
    let PlatformInput::ModifiersChanged(modified) = modifiers_input(modifier.modifiers, false)
    else {
        panic!()
    };
    assert_eq!(
        modified.modifiers,
        Modifiers {
            control: true,
            ..Default::default()
        }
    );
    assert!(!modified.capslock.on);

    xkb.update_key(ev::KEY_C, true);
    let source = event(&xkb, ev::KEY_C, false);
    assert_eq!(source.text, "c"); // preserve original ShellInput record
    let input = keyboard_input(&source, true, &xkb).unwrap();
    let key = key_down(&input);
    assert_eq!(key.keystroke.key, "c");
    assert_eq!(key.keystroke.key_char, None);
    assert!(key.keystroke.modifiers.control);
    assert!(!key.is_held && !key.prefer_character_input);
    assert_eq!(unhandled_printable_text(&input, true), None);
    xkb.update_key(ev::KEY_C, false);
    let PlatformInput::KeyUp(KeyUpEvent { keystroke }) =
        keyboard_input(&event(&xkb, ev::KEY_C, false), false, &xkb).unwrap()
    else {
        panic!()
    };
    assert_eq!(keystroke.key, "c");
    assert_eq!(keystroke.key_char, None);
    xkb.update_key(ev::KEY_LEFTCTRL, false);
    // An old source key cannot be translated using different current modifiers.
    assert!(keyboard_input(&source, true, &xkb).is_none());

    xkb.update_key(ev::KEY_LEFTSHIFT, true);
    let input = down(&mut xkb, ev::KEY_A);
    let key = key_down(&input);
    assert_eq!(key.keystroke.key, "a");
    assert_eq!(key.keystroke.key_char.as_deref(), Some("A"));
    assert!(key.keystroke.modifiers.shift);
    assert_eq!(unhandled_printable_text(&input, true), Some("A"));
    assert_eq!(unhandled_printable_text(&input, false), None);
    let repeat = keyboard_input(&event(&xkb, ev::KEY_A, true), true, &xkb).unwrap();
    assert!(key_down(&repeat).is_held);
    assert_eq!(unhandled_printable_text(&repeat, true), Some("A"));
    xkb.update_key(ev::KEY_A, false);

    let input = down(&mut xkb, ev::KEY_1);
    assert_eq!(key_down(&input).keystroke.key, "!");
    assert_eq!(key_down(&input).keystroke.key_char.as_deref(), Some("!"));
    assert!(!key_down(&input).keystroke.modifiers.shift);
    assert_eq!(unhandled_printable_text(&input, true), Some("!"));
    xkb.update_key(ev::KEY_1, false);
    let input = down(&mut xkb, ev::KEY_DOT);
    assert_eq!(key_down(&input).keystroke.key, ">");
    assert_eq!(key_down(&input).keystroke.key_char.as_deref(), Some(">"));
    assert!(!key_down(&input).keystroke.modifiers.shift);
    xkb.update_key(ev::KEY_DOT, false);

    let input = down(&mut xkb, ev::KEY_TAB);
    assert_eq!(key_down(&input).keystroke.key, "tab");
    assert!(key_down(&input).keystroke.modifiers.shift);
    assert_eq!(key_down(&input).keystroke.key_char, None);
    xkb.update_key(ev::KEY_TAB, false);
    xkb.update_key(ev::KEY_LEFTSHIFT, false);
    for (code, name) in [
        (KEY_ENTER, "enter"),
        (KEY_KPENTER, "enter"),
        (ev::KEY_BACKSPACE, "backspace"),
        (ev::KEY_ESC, "escape"),
        (KEY_PAGEUP, "pageup"),
        (ev::KEY_LEFT, "left"),
    ] {
        let input = down(&mut xkb, code);
        assert_eq!(key_down(&input).keystroke.key, name);
        assert_eq!(key_down(&input).keystroke.key_char, None);
        assert_eq!(unhandled_printable_text(&input, true), None);
        xkb.update_key(code, false);
        let up = keyboard_input(&event(&xkb, code, false), false, &xkb).unwrap();
        assert!(matches!(up, PlatformInput::KeyUp(_)));
        assert_eq!(unhandled_printable_text(&up, true), None);
    }
}

#[test]
fn native_gpui_non_latin_physical_fallback_altgr_caps_and_dead_key() {
    let mut xkb = tracker("ru");
    let input = down(&mut xkb, ev::KEY_F); // real Russian layout, physical F -> а
    assert_eq!(key_down(&input).keystroke.key, "f");
    assert_eq!(key_down(&input).keystroke.key_char.as_deref(), Some("а"));
    assert_eq!(unhandled_printable_text(&input, true), Some("а"));
    xkb.update_key(ev::KEY_F, false);
    xkb.update_key(ev::KEY_LEFTSHIFT, true);
    let input = down(&mut xkb, ev::KEY_F);
    assert_eq!(key_down(&input).keystroke.key, "f");
    assert_eq!(key_down(&input).keystroke.key_char.as_deref(), Some("А"));
    assert!(key_down(&input).keystroke.modifiers.shift);

    let mut xkb = tracker("de");
    xkb.update_key(ev::KEY_RIGHTALT, true); // actual ISO_Level3_Shift, not Mod1
    assert!(keyboard_input(&event(&xkb, ev::KEY_RIGHTALT, false), true, &xkb).is_none());
    let input = down(&mut xkb, ev::KEY_E);
    assert_eq!(key_down(&input).keystroke.key, "e");
    assert_eq!(key_down(&input).keystroke.key_char.as_deref(), Some("€"));
    assert_eq!(key_down(&input).keystroke.modifiers, Modifiers::none());
    assert_eq!(unhandled_printable_text(&input, true), Some("€"));

    let mut xkb = tracker("us");
    xkb.update_key(ev::KEY_CAPSLOCK, true);
    xkb.update_key(ev::KEY_CAPSLOCK, false);
    assert!(xkb.modifier_active(xkb::MOD_NAME_CAPS));
    let PlatformInput::ModifiersChanged(modified) = modifiers_input(0, true) else {
        panic!()
    };
    assert!(modified.capslock.on);
    let input = down(&mut xkb, ev::KEY_A);
    assert_eq!(key_down(&input).keystroke.key, "a");
    assert_eq!(key_down(&input).keystroke.key_char.as_deref(), Some("A"));
    assert!(!key_down(&input).keystroke.modifiers.shift);

    let mut xkb = tracker("us-intl");
    let input = down(&mut xkb, KEY_APOSTROPHE);
    // The source actual IME owns compose/preedit; the mapper does not
    // manufacture a marked-text character or a second compose state.
    assert_eq!(key_down(&input).keystroke.key_char, None);
    assert_eq!(unhandled_printable_text(&input, true), None);
}
