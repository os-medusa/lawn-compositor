// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    evdev_codes as ev,
    types::{ShortcutConvention, Timestamp},
    xkb_tracker::XkbTracker,
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};
use xkbcommon::xkb::keysyms::*;

const COMMAND: u32 = 1 << 0;
const OPTION: u32 = 1 << 1;
const CONTROL: u32 = 1 << 2;
const SHIFT: u32 = 1 << 3;
const CTRL_KIND: u32 = 1 << 0;
const ALT_KIND: u32 = 1 << 1;
const SHIFT_KIND: u32 = 1 << 2;
const META_KIND: u32 = 1 << 3;
const LEVEL3_KIND: u32 = 1 << 4;
const TERMINAL_CTRL_SHIFT_KEYS: [u32; 7] = [KEY_c, KEY_v, KEY_t, KEY_w, KEY_n, KEY_f, KEY_k];
const TERMINAL_CONTROL_KEYS: [u32; 4] =
    [KEY_bracketleft, KEY_backslash, KEY_bracketright, KEY_slash];

fn us_keysym(code: u32) -> u32 {
    match code {
        ev::KEY_A => KEY_a,
        ev::KEY_B => KEY_b,
        ev::KEY_C => KEY_c,
        ev::KEY_D => KEY_d,
        ev::KEY_E => KEY_e,
        ev::KEY_F => KEY_f,
        ev::KEY_G => KEY_g,
        ev::KEY_H => KEY_h,
        ev::KEY_I => KEY_i,
        ev::KEY_J => KEY_j,
        ev::KEY_K => KEY_k,
        ev::KEY_L => KEY_l,
        ev::KEY_M => KEY_m,
        ev::KEY_N => KEY_n,
        ev::KEY_O => KEY_o,
        ev::KEY_P => KEY_p,
        ev::KEY_Q => KEY_q,
        ev::KEY_R => KEY_r,
        ev::KEY_S => KEY_s,
        ev::KEY_T => KEY_t,
        ev::KEY_U => KEY_u,
        ev::KEY_V => KEY_v,
        ev::KEY_W => KEY_w,
        ev::KEY_X => KEY_x,
        ev::KEY_Y => KEY_y,
        ev::KEY_Z => KEY_z,
        ev::KEY_LEFTBRACE => KEY_bracketleft,
        ev::KEY_BACKSLASH => KEY_backslash,
        ev::KEY_RIGHTBRACE => KEY_bracketright,
        ev::KEY_SLASH => KEY_slash,
        _ => 0,
    }
}
fn default_code(kind: u32) -> u32 {
    match kind {
        CTRL_KIND => ev::KEY_LEFTCTRL,
        ALT_KIND => ev::KEY_LEFTALT,
        SHIFT_KIND => ev::KEY_LEFTSHIFT,
        _ => 0,
    }
}
pub fn is_terminal(application_id: &str) -> bool {
    const TERMINALS: &[&str] = &[
        "cutefish-terminal",
        "alacritty",
        "kitty",
        "foot",
        "footclient",
        "org.gnome.terminal",
        "gnome-terminal",
        "gnome-terminal-server",
        "org.gnome.console",
        "kgx",
        "org.gnome.ptyxis",
        "org.kde.konsole",
        "konsole",
        "org.kde.yakuake",
        "yakuake",
        "xfce4-terminal",
        "terminator",
        "tilix",
        "com.gexperts.tilix",
        "org.wezfurlong.wezterm",
        "wezterm",
        "wezterm-gui",
        "com.mitchellh.ghostty",
        "ghostty",
        "io.elementary.terminal",
        "com.system76.cosmicterm",
        "com.raggesilver.blackbox",
        "deepin-terminal",
        "dev.warp.warp",
        "contour",
        "qterminal",
        "lxterminal",
        "mate-terminal",
        "terminology",
        "guake",
        "tilda",
        "sakura",
        "roxterm",
        "tabby",
        "hyper",
        "xterm",
        "uxterm",
        "urxvt",
        "st",
        "st-256color",
    ];
    TERMINALS.contains(&application_id.to_ascii_lowercase().as_str())
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PressedShortcut {
    pub command: bool,
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
}
/// Original rules backwards: which physical keyboard shortcut produces
/// the requested client's shortcut.
pub fn pressed_shortcut(
    convention: ShortcutConvention,
    terminal: bool,
    keysym: u32,
    ctrl: bool,
    alt: bool,
    shift: bool,
) -> PressedShortcut {
    let mut pressed = PressedShortcut {
        command: false,
        control: ctrl,
        alt,
        shift,
    };
    if convention != ShortcutConvention::Command {
        return pressed;
    }
    if terminal {
        if (ctrl && shift && !alt && TERMINAL_CTRL_SHIFT_KEYS.contains(&keysym))
            || (alt && !ctrl && !shift && (KEY_1..=KEY_9).contains(&keysym))
        {
            return PressedShortcut {
                command: true,
                ..Default::default()
            };
        }
        let control_character =
            (KEY_a..=KEY_z).contains(&keysym) || TERMINAL_CONTROL_KEYS.contains(&keysym);
        if control_character {
            return pressed;
        }
    }
    if ctrl {
        pressed.command = true;
        pressed.control = false;
    }
    pressed
}
#[derive(Clone, Copy)]
struct Press {
    delivered: u32,
    rule: bool,
}
type Provider = Box<dyn Fn() -> bool>;
type DeliverKey = Box<dyn FnMut(Timestamp, u32, bool)>;
#[derive(Default)]
struct DeliveredState {
    modifiers: BTreeSet<u32>,
    keys: BTreeMap<u32, usize>,
}
/// Read-only handle to the translator's authoritative delivered state. This
/// can be queried synchronously from delivery callbacks without reborrowing
/// the translator, just as the original Seat queries deliveredKeys().
#[derive(Clone)]
pub struct DeliveredKeys(Rc<RefCell<DeliveredState>>);
impl DeliveredKeys {
    pub fn keys(&self) -> Vec<u32> {
        let state = self.0.borrow();
        state
            .modifiers
            .iter()
            .chain(state.keys.keys())
            .copied()
            .collect()
    }
}
pub struct KeyTranslator {
    // The client's tracker is updated by the Seat's delivered-key callback.
    // Each read is a short borrow, released before invoking that callback.
    keymap: Rc<RefCell<XkbTracker>>,
    deliver: DeliverKey,
    convention: ShortcutConvention,
    terminal: Option<Provider>,
    passthrough: Option<Provider>,
    binds_command: Option<Provider>,
    pointer_buttons_held: Option<Provider>,
    held_modifiers: Vec<u32>,
    delivered: DeliveredKeys,
    presses: BTreeMap<u32, Press>,
    secondary_click: bool,
}
impl KeyTranslator {
    pub fn new(
        keymap: Rc<RefCell<XkbTracker>>,
        deliver: impl FnMut(Timestamp, u32, bool) + 'static,
    ) -> Self {
        Self {
            keymap,
            deliver: Box::new(deliver),
            convention: ShortcutConvention::Pc,
            terminal: None,
            passthrough: None,
            binds_command: None,
            pointer_buttons_held: None,
            held_modifiers: Vec::new(),
            delivered: DeliveredKeys(Rc::new(RefCell::new(DeliveredState::default()))),
            presses: BTreeMap::new(),
            secondary_click: false,
        }
    }
    pub fn convention(&self) -> ShortcutConvention {
        self.convention
    }
    pub fn set_convention(&mut self, convention: ShortcutConvention) {
        self.convention = convention;
    }
    pub fn set_terminal_provider(&mut self, provider: Option<Provider>) {
        self.terminal = provider;
    }
    pub fn terminal_focused(&self) -> bool {
        self.terminal.as_ref().is_some_and(|p| p())
    }
    pub fn set_command_binding_provider(&mut self, provider: Option<Provider>) {
        self.binds_command = provider;
    }
    pub fn set_passthrough_provider(&mut self, provider: Option<Provider>) {
        self.passthrough = provider;
    }
    pub fn set_pointer_buttons_provider(&mut self, provider: Option<Provider>) {
        self.pointer_buttons_held = provider;
    }
    fn passthrough(&self) -> bool {
        self.convention == ShortcutConvention::Pc || self.passthrough.as_ref().is_some_and(|p| p())
    }
    fn is_modifier(code: u32) -> bool {
        matches!(
            code,
            ev::KEY_LEFTSHIFT
                | ev::KEY_RIGHTSHIFT
                | ev::KEY_LEFTCTRL
                | ev::KEY_RIGHTCTRL
                | ev::KEY_LEFTALT
                | ev::KEY_RIGHTALT
                | ev::KEY_LEFTMETA
                | ev::KEY_RIGHTMETA
        )
    }
    fn is_held_back(&self, code: u32) -> bool {
        match code {
            ev::KEY_LEFTCTRL
            | ev::KEY_RIGHTCTRL
            | ev::KEY_LEFTALT
            | ev::KEY_LEFTMETA
            | ev::KEY_RIGHTMETA => true,
            ev::KEY_RIGHTALT => {
                self.keymap.borrow().base_keysym(ev::KEY_RIGHTALT) != KEY_ISO_Level3_Shift
            }
            _ => false,
        }
    }
    fn delivered_at_once(&self, code: u32) -> bool {
        self.binds_command.as_ref().is_some_and(|p| p())
            && !matches!(code, ev::KEY_LEFTCTRL | ev::KEY_RIGHTCTRL)
    }
    fn delivered_modifier(&self, code: u32, passthrough: bool) -> u32 {
        if passthrough {
            return code;
        }
        if code == ev::KEY_LEFTMETA {
            return ev::KEY_LEFTCTRL;
        }
        if code == ev::KEY_RIGHTMETA {
            return ev::KEY_RIGHTCTRL;
        }
        if self.binds_command.as_ref().is_some_and(|p| p()) {
            if code == ev::KEY_LEFTCTRL {
                return ev::KEY_LEFTMETA;
            }
            if code == ev::KEY_RIGHTCTRL {
                return ev::KEY_RIGHTMETA;
            }
        }
        code
    }
    fn held_roles(&self) -> u32 {
        self.held_modifiers.iter().fold(0, |roles, &code| {
            roles
                | match code {
                    ev::KEY_LEFTMETA | ev::KEY_RIGHTMETA => COMMAND,
                    ev::KEY_LEFTALT => OPTION,
                    ev::KEY_RIGHTALT if self.is_held_back(code) => OPTION,
                    ev::KEY_LEFTCTRL | ev::KEY_RIGHTCTRL => CONTROL,
                    ev::KEY_LEFTSHIFT | ev::KEY_RIGHTSHIFT => SHIFT,
                    _ => 0,
                }
        })
    }
    fn wanted_modifiers(&self, passthrough: bool, immediate_only: bool) -> BTreeSet<u32> {
        self.held_modifiers
            .iter()
            .copied()
            .filter(|&code| !immediate_only || passthrough || !self.is_held_back(code))
            .map(|code| self.delivered_modifier(code, passthrough))
            .collect()
    }
    fn sync_modifiers(&mut self, timestamp: Timestamp, target: BTreeSet<u32>) {
        let released: Vec<_> = self
            .delivered
            .0
            .borrow()
            .modifiers
            .difference(&target)
            .copied()
            .collect();
        for code in released {
            self.delivered.0.borrow_mut().modifiers.remove(&code);
            (self.deliver)(timestamp, code, false);
        }
        let mut order = Vec::new();
        let mut add = |code| {
            if target.contains(&code) && !order.contains(&code) {
                order.push(code);
            }
        };
        for &code in &self.held_modifiers {
            add(self.delivered_modifier(code, false));
            add(code);
        }
        for &code in &target {
            add(code);
        }
        for code in order {
            let inserted = self.delivered.0.borrow_mut().modifiers.insert(code);
            if inserted {
                (self.deliver)(timestamp, code, true);
            }
        }
    }
    fn kind_of(&self, code: u32) -> u32 {
        match code {
            ev::KEY_LEFTCTRL | ev::KEY_RIGHTCTRL => CTRL_KIND,
            ev::KEY_LEFTALT => ALT_KIND,
            ev::KEY_RIGHTALT => {
                if self.is_held_back(code) {
                    ALT_KIND
                } else {
                    LEVEL3_KIND
                }
            }
            ev::KEY_LEFTSHIFT | ev::KEY_RIGHTSHIFT => SHIFT_KIND,
            ev::KEY_LEFTMETA | ev::KEY_RIGHTMETA => META_KIND,
            _ => 0,
        }
    }
    fn sync_modifier_kinds(&mut self, timestamp: Timestamp, kinds: u32) {
        let mut target = BTreeSet::new();
        let mut covered = 0;
        for &code in &self.delivered.0.borrow().modifiers {
            let kind = self.kind_of(code);
            if kinds & kind != 0 {
                target.insert(code);
                covered |= kind;
            }
        }
        for kind in [CTRL_KIND, ALT_KIND, SHIFT_KIND] {
            if kinds & kind != 0 && covered & kind == 0 {
                target.insert(default_code(kind));
            }
        }
        self.sync_modifiers(timestamp, target);
    }
    fn press_key(&mut self, timestamp: Timestamp, code: u32) {
        let first = {
            let mut delivered = self.delivered.0.borrow_mut();
            let count = delivered.keys.entry(code).or_default();
            *count += 1;
            *count == 1
        };
        if first {
            (self.deliver)(timestamp, code, true);
        }
    }
    fn release_key(&mut self, timestamp: Timestamp, code: u32) {
        let last = {
            let mut delivered = self.delivered.0.borrow_mut();
            let Some(count) = delivered.keys.get_mut(&code) else {
                return;
            };
            *count -= 1;
            if *count == 0 {
                delivered.keys.remove(&code);
                true
            } else {
                false
            }
        };
        if last {
            (self.deliver)(timestamp, code, false);
        }
    }
    fn apply_rule(&mut self, timestamp: Timestamp, code: u32) -> bool {
        let roles = self.held_roles();
        if roles & COMMAND == 0 || !self.terminal_focused() {
            return false;
        }
        let mut keysym = self.keymap.borrow().base_keysym(code);
        if keysym >= 0x80 {
            let us = us_keysym(code);
            if us != 0 {
                keysym = us;
            }
        }
        let kinds = if roles == COMMAND && TERMINAL_CTRL_SHIFT_KEYS.contains(&keysym) {
            CTRL_KIND | SHIFT_KIND
        } else if roles == COMMAND && (ev::KEY_1..=ev::KEY_9).contains(&code) {
            ALT_KIND
        } else if (KEY_a..=KEY_z).contains(&keysym) || TERMINAL_CONTROL_KEYS.contains(&keysym) {
            // Prevent other Command shortcuts becoming terminal control characters.
            self.presses.insert(
                code,
                Press {
                    delivered: 0,
                    rule: true,
                },
            );
            return true;
        } else {
            return false;
        };
        self.sync_modifier_kinds(timestamp, kinds);
        self.press_key(timestamp, code);
        self.presses.insert(
            code,
            Press {
                delivered: code,
                rule: true,
            },
        );
        true
    }
    pub fn on_key(&mut self, timestamp: Timestamp, code: u32, pressed: bool) {
        let passthrough = self.passthrough();
        if Self::is_modifier(code) {
            if pressed {
                if self.held_modifiers.contains(&code) {
                    return;
                }
                self.held_modifiers.push(code);
                if passthrough || self.pointer_buttons_held.as_ref().is_some_and(|p| p()) {
                    self.sync_modifiers(timestamp, self.wanted_modifiers(passthrough, false));
                } else if !self.is_held_back(code) || self.delivered_at_once(code) {
                    let mut target = self.delivered.0.borrow().modifiers.clone();
                    target.insert(self.delivered_modifier(code, passthrough));
                    self.sync_modifiers(timestamp, target);
                }
                return;
            }
            self.held_modifiers.retain(|&c| c != code);
            // Release what was sent, regardless of convention changes in between.
            let mut wanted = self.wanted_modifiers(false, false);
            wanted.extend(self.wanted_modifiers(true, false));
            let target = self
                .delivered
                .0
                .borrow()
                .modifiers
                .intersection(&wanted)
                .copied()
                .collect();
            self.sync_modifiers(timestamp, target);
            return;
        }
        if pressed {
            if self.presses.contains_key(&code) {
                return;
            }
            if !passthrough && self.apply_rule(timestamp, code) {
                return;
            }
            self.sync_modifiers(timestamp, self.wanted_modifiers(passthrough, false));
            self.press_key(timestamp, code);
            self.presses.insert(
                code,
                Press {
                    delivered: code,
                    rule: false,
                },
            );
            return;
        }
        let Some(press) = self.presses.remove(&code) else {
            return;
        };
        if press.delivered != 0 {
            self.release_key(timestamp, press.delivered);
        }
        if press.rule {
            let mut target = self.wanted_modifiers(passthrough, true);
            for code in self.wanted_modifiers(passthrough, false) {
                if self.delivered.0.borrow().modifiers.contains(&code) {
                    target.insert(code);
                }
            }
            self.sync_modifiers(timestamp, target);
        }
    }
    pub fn flush_modifiers(&mut self, timestamp: Timestamp) {
        if self.secondary_click {
            return;
        }
        self.sync_modifiers(timestamp, self.wanted_modifiers(self.passthrough(), false));
    }
    pub fn translate_button(&mut self, button: u32, pressed: bool) -> u32 {
        if button != ev::BTN_LEFT {
            return button;
        }
        if !pressed {
            return if std::mem::take(&mut self.secondary_click) {
                ev::BTN_RIGHT
            } else {
                button
            };
        }
        if self.passthrough() || self.held_roles() != CONTROL {
            return button;
        }
        self.secondary_click = true;
        ev::BTN_RIGHT
    }
    pub fn delivered_keys(&self) -> Vec<u32> {
        self.delivered.keys()
    }
    pub fn delivered_state(&self) -> DeliveredKeys {
        self.delivered.clone()
    }
}
