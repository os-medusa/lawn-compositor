// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Copyright 2012 The Chromium Authors
// See LICENSE and LICENSE.chromium. Based on Cutefish accelerator_filter.cpp:
// the physical layout shortcut is observed before Command remaps the key.
use crate::input::{evdev_codes as ev, xkb_tracker::XkbTracker};
use std::collections::BTreeSet;
use xkbcommon::xkb::keysyms::KEY_ISO_Level3_Shift;
const SUPER: u32 = 1;
const ALT: u32 = 2;
const SHIFT: u32 = 4;
const CTRL: u32 = 8;
const SPACE: u32 = 57;
fn parse(name: &str) -> Option<(u32, u32)> {
    match name {
        "Super+Space" => Some((SUPER, SPACE)),
        "Alt+Shift" => Some((ALT | SHIFT, 0)),
        "Ctrl+Shift" => Some((CTRL | SHIFT, 0)),
        _ => None,
    }
}
fn modifier(code: u32, xkb: Option<&XkbTracker>) -> u32 {
    match code {
        ev::KEY_LEFTMETA | ev::KEY_RIGHTMETA => SUPER,
        ev::KEY_LEFTALT => ALT,
        ev::KEY_RIGHTALT
            if xkb.is_some_and(|x| x.base_keysym(ev::KEY_RIGHTALT) == KEY_ISO_Level3_Shift) =>
        {
            0
        }
        ev::KEY_RIGHTALT => ALT,
        ev::KEY_LEFTSHIFT | ev::KEY_RIGHTSHIFT => SHIFT,
        ev::KEY_LEFTCTRL | ev::KEY_RIGHTCTRL => CTRL,
        _ => 0,
    }
}
fn matches(keys: &BTreeSet<u32>, mods: u32, key: Option<u32>, xkb: Option<&XkbTracker>) -> bool {
    let mut held = 0;
    for &code in keys {
        let m = modifier(code, xkb);
        if m == 0 {
            if Some(code) != key {
                return false;
            }
            continue;
        }
        if held & m != 0 {
            return false;
        }
        held |= m
    }
    held == mods
}
#[derive(Default, Debug, PartialEq, Eq)]
enum Chord {
    #[default]
    Idle,
    Armed,
    Spent,
}
#[derive(Default)]
pub struct LayoutChordFilter {
    event: Option<(u32, bool)>,
    physical: BTreeSet<u32>,
    chord: Chord,
    chord_keys: BTreeSet<u32>,
    fire: bool,
}
impl LayoutChordFilter {
    pub fn physical_key(
        &mut self,
        code: u32,
        pressed: bool,
        xkb: Option<&XkbTracker>,
        shortcut: impl FnOnce() -> Option<String>,
    ) {
        self.event = Some((code, pressed));
        self.fire = false;
        if !pressed {
            self.physical.remove(&code);
            if self.chord == Chord::Armed {
                self.fire = self.chord_keys.contains(&code);
                self.chord = Chord::Spent;
            }
            if self.chord == Chord::Spent {
                self.chord_keys.remove(&code);
                if self.chord_keys.is_empty() {
                    self.chord = Chord::Idle
                }
            }
            return;
        }
        if !self.physical.insert(code) {
            return;
        }
        if self.chord != Chord::Idle {
            self.chord = Chord::Spent;
            return;
        }
        let Some((mods, 0)) = shortcut().as_deref().and_then(parse) else {
            return;
        };
        if matches(&self.physical, mods, None, xkb) {
            self.chord = Chord::Armed;
            self.chord_keys.clone_from(&self.physical);
        }
    }
    pub fn switch_for_key(
        &mut self,
        secure: bool,
        inhibited: bool,
        xkb: Option<&XkbTracker>,
        shortcut: impl FnOnce() -> Option<String>,
        cycle: impl FnOnce() -> bool,
    ) -> bool {
        let event = self.event.take();
        let fire = std::mem::take(&mut self.fire);
        let Some((code, pressed)) = event else {
            return false;
        };
        if !secure && inhibited {
            return false;
        }
        let Some((mods, key)) = shortcut().as_deref().and_then(parse) else {
            return false;
        };
        if key == 0 {
            if fire {
                cycle();
            }
            return false;
        }
        if !pressed || code != key || !matches(&self.physical, mods, Some(key), xkb) {
            return false;
        }
        cycle();
        true
    }
}
/// Keeps callbacks outside the mutable chord borrow, because cycling the keyboard
/// layout synchronously replaces the active keymap and notifies the shell.
pub struct LayoutSwitch {
    state: std::cell::RefCell<LayoutChordFilter>,
    seat: std::rc::Weak<crate::input::seat::Seat>,
    shortcut: Box<dyn Fn() -> Option<String>>,
    cycle: Box<dyn Fn() -> bool>,
}
impl LayoutSwitch {
    pub fn new(
        seat: &std::rc::Rc<crate::input::seat::Seat>,
        shortcut: impl Fn() -> Option<String> + 'static,
        cycle: impl Fn() -> bool + 'static,
    ) -> std::rc::Rc<Self> {
        std::rc::Rc::new(Self {
            state: Default::default(),
            seat: std::rc::Rc::downgrade(seat),
            shortcut: Box::new(shortcut),
            cycle: Box::new(cycle),
        })
    }
    pub fn for_settings(
        seat: &std::rc::Rc<crate::input::seat::Seat>,
        settings: &std::rc::Rc<crate::input::keyboard_settings::KeyboardSettings>,
    ) -> std::rc::Rc<Self> {
        let s = std::rc::Rc::downgrade(settings);
        let c = s.clone();
        Self::new(
            seat,
            move || {
                s.upgrade()
                    .and_then(|s| (s.layouts().len() > 1).then(|| s.layout_switch_shortcut()))
            },
            move || c.upgrade().is_some_and(|s| s.cycle_layout()),
        )
    }
    pub fn install_physical(
        self: &std::rc::Rc<Self>,
        input: &crate::input::input_manager::InputManager,
    ) {
        let sink: std::rc::Rc<dyn crate::input::input_manager::PhysicalKeySink> = self.clone();
        input.set_physical_key_sink(Some(&sink));
    }
    pub fn switch_for_key(&self, secure: bool) -> bool {
        let do_cycle = std::cell::Cell::new(false);
        let consumed = {
            let s = self.seat.upgrade();
            let x = s.as_ref().map(|s| s.xkb_tracker());
            let inhibited = !secure
                && s.as_ref()
                    .is_some_and(|s| s.shortcuts_inhibition().is_active());
            self.state.borrow_mut().switch_for_key(
                secure,
                inhibited,
                x.as_deref(),
                || (self.shortcut)(),
                || {
                    do_cycle.set(true);
                    true
                },
            )
        };
        if do_cycle.get() {
            (self.cycle)();
        }
        consumed
    }
}
impl crate::input::input_manager::PhysicalKeySink for LayoutSwitch {
    fn on_physical_key(&self, code: u32, pressed: bool) {
        let seat = self.seat.upgrade();
        let x = seat.as_ref().map(|s| s.xkb_tracker());
        self.state
            .borrow_mut()
            .physical_key(code, pressed, x.as_deref(), || (self.shortcut)());
    }
}
