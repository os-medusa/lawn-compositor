// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source tests/menu_shortcut_test.cpp (source Command table used for conflicting actions).
use lawn_compositor::{
    accelerators::{accelerator::*, actions::Action, menu_shortcut::*, table::COMMAND},
    input::types::ShortcutConvention::{self, *},
};
use xkbcommon::xkb::keysyms::*;
fn lookup(k: Accelerator) -> Option<Action> {
    COMMAND.iter().find(|(a, _)| *a == k).map(|(_, v)| *v)
}
fn ctx(c: ShortcutConvention, terminal: bool, binds_command: bool) -> MenuShortcutContext<'static> {
    MenuShortcutContext {
        convention: c,
        terminal,
        binds_command,
        lookup: Some(&lookup),
    }
}
fn press(s: u32, m: u32) -> PressedKey {
    PressedKey {
        keysym: s,
        shifted: s,
        latin: s,
        modifiers: m,
    }
}
fn sym(s: u32, shifted: u32, latin: u32, m: u32) -> PressedKey {
    PressedKey {
        keysym: s,
        shifted,
        latin,
        modifiers: m,
    }
}
fn matches(c: ShortcutConvention, p: PressedKey, key: &str, m: u32) -> bool {
    MenuShortcutPress::new(ctx(c, false, false), p).matches(key, m)
}
#[test]
fn command_shortcuts_pressed_with_control() {
    let c = ctx(Command, false, false);
    for (key, m, want) in [
        ("n", CONTROL, "Command+N"),
        ("q", CONTROL, "Command+Q"),
        ("h", CONTROL, "Ctrl+H"),
        ("h", CONTROL | ALT, "Ctrl+Alt+H"),
        ("m", CONTROL, "Ctrl+M"),
    ] {
        assert_eq!(c.text(key, m), want);
    }
    assert_eq!(ctx(Pc, false, false).text("h", CONTROL), "Ctrl+H");
}
#[test]
fn programs_binding_command_keep_command() {
    let c = ctx(Command, false, true);
    for (key, m, want) in [
        ("h", CONTROL, "Command+H"),
        ("h", CONTROL | ALT, "Command+Alt+H"),
        ("m", CONTROL, "Command+M"),
        ("q", CONTROL, "Command+Q"),
        ("n", CONTROL, "Command+N"),
    ] {
        assert_eq!(c.text(key, m), want);
    }
}
#[test]
fn control_characters_show_names() {
    let c = ctx(Pc, false, false);
    assert_eq!(c.text("\x1b", SHIFT), "Shift+Escape");
    assert_eq!(c.text("\x7f", CONTROL | SHIFT), "Ctrl+Shift+Delete");
}
#[test]
fn press_matches_text() {
    for (conv, p, key, m, yes) in [
        (Command, press(KEY_n, META), "n", CONTROL, true),
        (Command, press(KEY_n, CONTROL), "n", CONTROL, false),
        (Pc, press(KEY_n, CONTROL), "n", CONTROL, true),
        (Pc, press(KEY_n, META), "n", CONTROL, false),
        (Command, press(KEY_h, CONTROL), "h", CONTROL, true),
        (Command, press(KEY_h, META), "h", CONTROL, false),
        (
            Pc,
            press(KEY_N, CONTROL | SHIFT),
            "N",
            CONTROL | SHIFT,
            true,
        ),
        (
            Command,
            press(KEY_z, META | SHIFT),
            "z",
            CONTROL | SHIFT,
            true,
        ),
        (Command, press(KEY_z, META), "z", CONTROL | SHIFT, false),
        (Pc, press(KEY_Return, CONTROL), "Return", CONTROL, true),
        (Pc, press(KEY_F5, 0), "F5", 0, true),
        (Pc, press(KEY_n, CONTROL), "m", CONTROL, false),
        (Pc, press(KEY_n, 0), "nosuchkey", 0, false),
    ] {
        assert_eq!(matches(conv, p, key, m), yes);
    }
    assert!(
        MenuShortcutPress::new(ctx(Command, true, false), press(KEY_c, CONTROL))
            .matches("c", CONTROL)
    );
}
#[test]
fn shifted_symbols_and_other_scripts() {
    let plus = sym(KEY_equal, KEY_plus, KEY_equal, CONTROL | SHIFT);
    for (key, m, yes) in [
        ("plus", CONTROL, true),
        ("+", CONTROL, true),
        ("plus", CONTROL | SHIFT, true),
        ("=", CONTROL | SHIFT, true),
        ("=", CONTROL, false),
        ("plus", CONTROL | SHIFT | ALT, false),
    ] {
        assert_eq!(matches(Pc, plus, key, m), yes)
    }
    let q = sym(KEY_slash, KEY_question, KEY_slash, CONTROL | SHIFT);
    for k in ["question", "?"] {
        assert!(matches(Pc, q, k, CONTROL));
    }
    let slash = PressedKey {
        modifiers: CONTROL,
        ..q
    };
    for m in [CONTROL, CONTROL | SHIFT, CONTROL | ALT] {
        assert!(!matches(Pc, slash, "question", m));
    }
    assert!(!matches(
        Pc,
        sym(KEY_n, KEY_N, KEY_n, CONTROL),
        "n",
        CONTROL | SHIFT
    ));
    let cyr = sym(0x044f, 0x042f, KEY_z, CONTROL);
    assert!(matches(Pc, cyr, "z", CONTROL));
    assert!(!matches(Pc, cyr, "x", CONTROL));
}
#[test]
fn bare_modifiers_and_typing_cannot_match() {
    for (s, m, yes) in [
        (KEY_Control_L, CONTROL, false),
        (KEY_Shift_L, SHIFT, false),
        (0, CONTROL, false),
        (KEY_a, 0, false),
        (KEY_a, SHIFT, false),
        (KEY_a, CONTROL, true),
        (KEY_a, META | SHIFT, true),
        (KEY_F5, 0, true),
        (KEY_Escape, 0, true),
    ] {
        assert_eq!(menu_shortcut_can_match(s, m), yes);
    }
}
#[test]
fn chromium_zoom_entries_match() {
    let eq = sym(KEY_equal, KEY_plus, KEY_equal, CONTROL);
    for p in [
        eq,
        PressedKey {
            modifiers: CONTROL | SHIFT,
            ..eq
        },
        press(KEY_KP_Add, CONTROL),
    ] {
        assert!(matches(Pc, p, "+", CONTROL));
    }
    let minus = sym(KEY_minus, KEY_underscore, KEY_minus, CONTROL);
    assert!(!matches(Pc, minus, "+", CONTROL));
    assert!(matches(Pc, minus, "-", CONTROL));
    assert!(matches(Pc, press(KEY_KP_Subtract, CONTROL), "-", CONTROL));
    assert!(!matches(Pc, eq, "-", CONTROL));
    assert!(!matches(
        Pc,
        PressedKey { modifiers: 0, ..eq },
        "+",
        CONTROL
    ));
    assert!(matches(
        Command,
        PressedKey {
            modifiers: META,
            ..eq
        },
        "+",
        CONTROL
    ));
    assert!(!matches(Command, eq, "+", CONTROL));
}
