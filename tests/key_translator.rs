// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::input::{
    evdev_codes as ev,
    key_translator::{KeyTranslator, PressedShortcut, is_terminal, pressed_shortcut},
    types::ShortcutConvention,
    xkb_tracker::XkbTracker,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use xkbcommon::xkb::keysyms::*;
fn down(code: u32) -> (u32, bool) {
    (code, true)
}
fn up(code: u32) -> (u32, bool) {
    (code, false)
}
struct Fixture {
    keymap: Rc<RefCell<XkbTracker>>,
    events: Rc<RefCell<Vec<(u32, bool)>>>,
    terminal: Rc<Cell<bool>>,
    passthrough: Rc<Cell<bool>>,
    buttons: Rc<Cell<bool>>,
    binds: Rc<Cell<bool>>,
    translator: KeyTranslator,
    time: i64,
}
impl Fixture {
    fn new() -> Self {
        let keymap = Rc::new(RefCell::new(XkbTracker::default()));
        let events = Rc::new(RefCell::new(Vec::new()));
        let capture = events.clone();
        let mut translator = KeyTranslator::new(keymap.clone(), move |_, code, pressed| {
            capture.borrow_mut().push((code, pressed))
        });
        translator.set_convention(ShortcutConvention::Command);
        let terminal = Rc::new(Cell::new(false));
        let passthrough = Rc::new(Cell::new(false));
        let buttons = Rc::new(Cell::new(false));
        let binds = Rc::new(Cell::new(false));
        let val = terminal.clone();
        translator.set_terminal_provider(Some(Box::new(move || val.get())));
        let val = passthrough.clone();
        translator.set_passthrough_provider(Some(Box::new(move || val.get())));
        let val = buttons.clone();
        translator.set_pointer_buttons_provider(Some(Box::new(move || val.get())));
        let val = binds.clone();
        translator.set_command_binding_provider(Some(Box::new(move || val.get())));
        Self {
            keymap,
            events,
            terminal,
            passthrough,
            buttons,
            binds,
            translator,
            time: 0,
        }
    }
    fn press(&mut self, code: u32) {
        self.time += 1_000_000;
        self.translator.on_key(self.time, code, true);
    }
    fn release(&mut self, code: u32) {
        self.time += 1_000_000;
        self.translator.on_key(self.time, code, false);
    }
    fn tap(&mut self, code: u32) {
        self.press(code);
        self.release(code);
    }
    fn flush(&mut self) {
        self.time += 1_000_000;
        self.translator.flush_modifiers(self.time);
    }
    fn take(&self) -> Vec<(u32, bool)> {
        std::mem::take(&mut *self.events.borrow_mut())
    }
    fn shortcut(&mut self, modifier: u32, key: u32) {
        self.press(modifier);
        self.tap(key);
        self.release(modifier);
    }
}
#[test]
fn original_pc_passthrough_and_command_alone() {
    let mut f = Fixture::new();
    f.translator.set_convention(ShortcutConvention::Pc);
    f.shortcut(ev::KEY_LEFTALT, ev::KEY_TAB);
    f.tap(ev::KEY_LEFTMETA);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTALT),
            down(ev::KEY_TAB),
            up(ev::KEY_TAB),
            up(ev::KEY_LEFTALT),
            down(ev::KEY_LEFTMETA),
            up(ev::KEY_LEFTMETA)
        ]
    );
    f.translator.set_convention(ShortcutConvention::Command);
    for code in [ev::KEY_LEFTMETA, ev::KEY_LEFTALT, ev::KEY_LEFTCTRL] {
        f.tap(code);
    }
    assert!(f.take().is_empty());
}
#[test]
fn original_command_goes_as_ctrl_and_shift_is_immediate() {
    let mut f = Fixture::new();
    f.press(ev::KEY_LEFTMETA);
    assert!(f.take().is_empty());
    f.tap(ev::KEY_C);
    f.release(ev::KEY_LEFTMETA);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTCTRL),
            down(ev::KEY_C),
            up(ev::KEY_C),
            up(ev::KEY_LEFTCTRL)
        ]
    );
    f.press(ev::KEY_LEFTSHIFT);
    assert_eq!(f.take(), [down(ev::KEY_LEFTSHIFT)]);
    f.press(ev::KEY_LEFTMETA);
    f.tap(ev::KEY_Z);
    assert_eq!(
        f.take(),
        [down(ev::KEY_LEFTCTRL), down(ev::KEY_Z), up(ev::KEY_Z)]
    );
}
#[test]
fn original_text_keys_as_ctrl_and_release_remembers_sent_key() {
    let mut f = Fixture::new();
    f.press(ev::KEY_LEFTMETA);
    f.tap(ev::KEY_LEFT);
    f.tap(ev::KEY_BACKSPACE);
    f.release(ev::KEY_LEFTMETA);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTCTRL),
            down(ev::KEY_LEFT),
            up(ev::KEY_LEFT),
            down(ev::KEY_BACKSPACE),
            up(ev::KEY_BACKSPACE),
            up(ev::KEY_LEFTCTRL)
        ]
    );
    f.press(ev::KEY_LEFTMETA);
    f.press(ev::KEY_A);
    f.translator.set_convention(ShortcutConvention::Pc);
    f.release(ev::KEY_A);
    f.release(ev::KEY_LEFTMETA);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTCTRL),
            down(ev::KEY_A),
            up(ev::KEY_A),
            up(ev::KEY_LEFTCTRL)
        ]
    );
}
#[test]
fn original_option_and_control_remain_alt_and_ctrl() {
    let mut f = Fixture::new();
    f.press(ev::KEY_LEFTALT);
    assert!(f.take().is_empty());
    f.tap(ev::KEY_LEFT);
    f.release(ev::KEY_LEFTALT);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTALT),
            down(ev::KEY_LEFT),
            up(ev::KEY_LEFT),
            up(ev::KEY_LEFTALT)
        ]
    );
    f.press(ev::KEY_LEFTCTRL);
    f.tap(ev::KEY_A);
    f.tap(ev::KEY_E);
    f.release(ev::KEY_LEFTCTRL);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTCTRL),
            down(ev::KEY_A),
            up(ev::KEY_A),
            down(ev::KEY_E),
            up(ev::KEY_E),
            up(ev::KEY_LEFTCTRL)
        ]
    );
}
fn ctrl_shift(key: u32) -> Vec<(u32, bool)> {
    vec![
        down(ev::KEY_LEFTCTRL),
        down(ev::KEY_LEFTSHIFT),
        down(key),
        up(key),
        up(ev::KEY_LEFTSHIFT),
        up(ev::KEY_LEFTCTRL),
    ]
}
#[test]
fn original_terminal_copy_paste_and_tab_rules() {
    let mut f = Fixture::new();
    f.terminal.set(true);
    for key in [ev::KEY_C, ev::KEY_V, ev::KEY_T, ev::KEY_K] {
        f.shortcut(ev::KEY_LEFTMETA, key);
        assert_eq!(f.take(), ctrl_shift(key));
    }
    f.shortcut(ev::KEY_LEFTMETA, ev::KEY_3);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTALT),
            down(ev::KEY_3),
            up(ev::KEY_3),
            up(ev::KEY_LEFTALT)
        ]
    );
    f.press(ev::KEY_LEFTCTRL);
    f.tap(ev::KEY_C);
    f.tap(ev::KEY_A);
    f.release(ev::KEY_LEFTCTRL);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTCTRL),
            down(ev::KEY_C),
            up(ev::KEY_C),
            down(ev::KEY_A),
            up(ev::KEY_A),
            up(ev::KEY_LEFTCTRL)
        ]
    );
    f.terminal.set(false);
    f.shortcut(ev::KEY_LEFTMETA, ev::KEY_3);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTCTRL),
            down(ev::KEY_3),
            up(ev::KEY_3),
            up(ev::KEY_LEFTCTRL)
        ]
    );
}
#[test]
fn original_terminal_command_control_characters_do_not_leak() {
    let mut f = Fixture::new();
    f.terminal.set(true);
    f.press(ev::KEY_LEFTMETA);
    for key in [
        ev::KEY_D,
        ev::KEY_Z,
        ev::KEY_LEFTBRACE,
        ev::KEY_BACKSLASH,
        ev::KEY_RIGHTBRACE,
        ev::KEY_SLASH,
    ] {
        f.tap(key);
    }
    f.release(ev::KEY_LEFTMETA);
    assert!(f.take().is_empty());
    f.press(ev::KEY_LEFTSHIFT);
    f.shortcut(ev::KEY_LEFTMETA, ev::KEY_D);
    f.release(ev::KEY_LEFTSHIFT);
    assert_eq!(f.take(), [down(ev::KEY_LEFTSHIFT), up(ev::KEY_LEFTSHIFT)]);
    f.shortcut(ev::KEY_LEFTMETA, ev::KEY_LEFT);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTCTRL),
            down(ev::KEY_LEFT),
            up(ev::KEY_LEFT),
            up(ev::KEY_LEFTCTRL)
        ]
    );
    f.terminal.set(false);
    f.shortcut(ev::KEY_LEFTMETA, ev::KEY_D);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTCTRL),
            down(ev::KEY_D),
            up(ev::KEY_D),
            up(ev::KEY_LEFTCTRL)
        ]
    );
}
#[test]
fn original_terminal_rules_use_latin_positions_on_non_latin_layout() {
    let mut f = Fixture::new();
    assert!(f.keymap.borrow_mut().update_keyboard_layout("ru"));
    f.terminal.set(true);
    f.shortcut(ev::KEY_LEFTMETA, ev::KEY_C);
    assert_eq!(f.take(), ctrl_shift(ev::KEY_C));
    f.press(ev::KEY_LEFTMETA);
    f.tap(ev::KEY_D);
    f.tap(ev::KEY_LEFTBRACE);
    f.release(ev::KEY_LEFTMETA);
    assert!(f.take().is_empty());
}
#[test]
fn original_application_shortcuts_and_shared_ctrl() {
    let mut f = Fixture::new();
    f.press(ev::KEY_LEFTMETA);
    for key in [ev::KEY_LEFTBRACE, ev::KEY_1, ev::KEY_DOT] {
        f.tap(key);
    }
    f.release(ev::KEY_LEFTMETA);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTCTRL),
            down(ev::KEY_LEFTBRACE),
            up(ev::KEY_LEFTBRACE),
            down(ev::KEY_1),
            up(ev::KEY_1),
            down(ev::KEY_DOT),
            up(ev::KEY_DOT),
            up(ev::KEY_LEFTCTRL)
        ]
    );
    f.press(ev::KEY_LEFTMETA);
    f.press(ev::KEY_LEFTCTRL);
    f.tap(ev::KEY_X);
    f.release(ev::KEY_LEFTCTRL);
    f.tap(ev::KEY_X);
    f.release(ev::KEY_LEFTMETA);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTCTRL),
            down(ev::KEY_X),
            up(ev::KEY_X),
            down(ev::KEY_X),
            up(ev::KEY_X),
            up(ev::KEY_LEFTCTRL)
        ]
    );
}
#[test]
fn original_command_binding_changes_ctrl_and_delivers_command_option_immediately() {
    let mut f = Fixture::new();
    f.binds.set(true);
    f.shortcut(ev::KEY_LEFTMETA, ev::KEY_C);
    f.shortcut(ev::KEY_LEFTCTRL, ev::KEY_C);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTCTRL),
            down(ev::KEY_C),
            up(ev::KEY_C),
            up(ev::KEY_LEFTCTRL),
            down(ev::KEY_LEFTMETA),
            down(ev::KEY_C),
            up(ev::KEY_C),
            up(ev::KEY_LEFTMETA)
        ]
    );
    f.press(ev::KEY_LEFTMETA);
    assert_eq!(f.take(), [down(ev::KEY_LEFTCTRL)]);
    f.tap(ev::KEY_C);
    f.release(ev::KEY_LEFTMETA);
    f.tap(ev::KEY_LEFTALT);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_C),
            up(ev::KEY_C),
            up(ev::KEY_LEFTCTRL),
            down(ev::KEY_LEFTALT),
            up(ev::KEY_LEFTALT)
        ]
    );
    f.press(ev::KEY_LEFTCTRL);
    assert!(f.take().is_empty());
    assert_eq!(
        f.translator.translate_button(ev::BTN_LEFT, true),
        ev::BTN_RIGHT
    );
    f.flush();
    assert_eq!(
        f.translator.translate_button(ev::BTN_LEFT, false),
        ev::BTN_RIGHT
    );
    f.release(ev::KEY_LEFTCTRL);
    assert!(f.take().is_empty());
}
#[test]
fn original_passthrough_and_click_flush_and_drag() {
    let mut f = Fixture::new();
    f.passthrough.set(true);
    f.shortcut(ev::KEY_LEFTMETA, ev::KEY_C);
    assert_eq!(
        f.take(),
        [
            down(ev::KEY_LEFTMETA),
            down(ev::KEY_C),
            up(ev::KEY_C),
            up(ev::KEY_LEFTMETA)
        ]
    );
    f.passthrough.set(false);
    f.press(ev::KEY_LEFTMETA);
    f.flush();
    assert_eq!(f.take(), [down(ev::KEY_LEFTCTRL)]);
    f.release(ev::KEY_LEFTMETA);
    assert_eq!(f.take(), [up(ev::KEY_LEFTCTRL)]);
    f.buttons.set(true);
    f.press(ev::KEY_LEFTALT);
    assert_eq!(f.take(), [down(ev::KEY_LEFTALT)]);
}
#[test]
fn original_control_click_is_secondary_without_ctrl_and_remembers_release() {
    let mut f = Fixture::new();
    f.press(ev::KEY_LEFTCTRL);
    assert_eq!(
        f.translator.translate_button(ev::BTN_LEFT, true),
        ev::BTN_RIGHT
    );
    f.flush();
    assert!(f.take().is_empty());
    f.release(ev::KEY_LEFTCTRL);
    assert_eq!(
        f.translator.translate_button(ev::BTN_LEFT, false),
        ev::BTN_RIGHT
    );
    f.press(ev::KEY_LEFTMETA);
    assert_eq!(
        f.translator.translate_button(ev::BTN_LEFT, true),
        ev::BTN_LEFT
    );
    assert_eq!(
        f.translator.translate_button(ev::BTN_LEFT, false),
        ev::BTN_LEFT
    );
}
#[test]
fn original_altgr_is_character_modifier_and_delivered_keys_include_modifiers() {
    let mut f = Fixture::new();
    assert!(f.keymap.borrow_mut().update_keyboard_layout("de"));
    f.press(ev::KEY_RIGHTALT);
    assert_eq!(f.take(), [down(ev::KEY_RIGHTALT)]);
    f.tap(ev::KEY_Q);
    f.release(ev::KEY_RIGHTALT);
    assert_eq!(
        f.take(),
        [down(ev::KEY_Q), up(ev::KEY_Q), up(ev::KEY_RIGHTALT)]
    );
    f.press(ev::KEY_LEFTMETA);
    f.press(ev::KEY_C);
    let mut delivered = f.translator.delivered_keys();
    delivered.sort_unstable();
    assert_eq!(delivered, [ev::KEY_LEFTCTRL, ev::KEY_C]);
}
#[test]
fn original_terminal_names_and_reverse_shortcut_rules() {
    use ShortcutConvention::*;
    assert!(is_terminal("cutefish-terminal"));
    assert!(is_terminal("org.gnome.Console"));
    assert!(!is_terminal("google-chrome"));
    assert!(!is_terminal("code"));
    let s = |command, control, alt, shift| PressedShortcut {
        command,
        control,
        alt,
        shift,
    };
    for (mode, terminal, sym, ctrl, alt, shift, expected) in [
        (
            Pc,
            false,
            KEY_s,
            true,
            false,
            true,
            s(false, true, false, true),
        ),
        (
            Command,
            false,
            KEY_s,
            true,
            false,
            true,
            s(true, false, false, true),
        ),
        (
            Command,
            false,
            KEY_Up,
            false,
            true,
            false,
            s(false, false, true, false),
        ),
        (
            Command,
            true,
            KEY_c,
            true,
            false,
            true,
            s(true, false, false, false),
        ),
        (
            Command,
            true,
            KEY_3,
            false,
            true,
            false,
            s(true, false, false, false),
        ),
        (
            Command,
            true,
            KEY_q,
            true,
            false,
            true,
            s(false, true, false, true),
        ),
        (
            Command,
            true,
            KEY_equal,
            true,
            false,
            false,
            s(true, false, false, false),
        ),
    ] {
        assert_eq!(
            pressed_shortcut(mode, terminal, sym, ctrl, alt, shift),
            expected
        );
    }
}
#[test]
fn delivered_key_callback_feeds_real_xkb_state_and_duplicate_events_are_ignored() {
    let keymap = Rc::new(RefCell::new(XkbTracker::default()));
    let delivered = keymap.clone();
    let events = Rc::new(RefCell::new(Vec::new()));
    let capture = events.clone();
    let mut t = KeyTranslator::new(keymap.clone(), move |stamp, code, pressed| {
        delivered.borrow_mut().update_key(code, pressed);
        capture.borrow_mut().push((stamp, code, pressed));
    });
    t.set_convention(ShortcutConvention::Command);
    t.on_key(1, ev::KEY_LEFTMETA, true);
    t.on_key(2, ev::KEY_LEFTMETA, true);
    assert_eq!(keymap.borrow().modifiers().depressed, 0);
    t.on_key(3, ev::KEY_C, true);
    assert!(
        keymap
            .borrow()
            .modifier_pressed(xkbcommon::xkb::MOD_NAME_CTRL)
    );
    t.on_key(4, ev::KEY_C, true);
    t.on_key(5, ev::KEY_C, false);
    t.on_key(6, ev::KEY_C, false);
    t.on_key(7, ev::KEY_LEFTMETA, false);
    assert_eq!(keymap.borrow().modifiers().depressed, 0);
    assert!(t.delivered_keys().is_empty());
    assert_eq!(
        *events.borrow(),
        [
            (3, ev::KEY_LEFTCTRL, true),
            (3, ev::KEY_C, true),
            (5, ev::KEY_C, false),
            (7, ev::KEY_LEFTCTRL, false)
        ]
    );
}
