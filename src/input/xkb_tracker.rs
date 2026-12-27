// Copyright 2020 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/xkb_tracker.cc, xkb_tracker.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
//
// The shared keymap with a group per layout follows cutefishos/cutefish-compositor#110
// by belzEnn <vladimirlytvynenko1@gmail.com>, adapted to this revision.

use super::evdev_codes as ev;
use super::types::{KeyboardModifiers, keyboard_led};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use xkbcommon::xkb::{self, keysyms::*};

// Linux evdev UAPI codes. The source checks the compiled layout, not a
// hardcoded list of locale names or a handwritten translation table.
const LOCK_KEYS: [(u32, &str); 2] = [
    (ev::KEY_CAPSLOCK, xkb::MOD_NAME_CAPS),
    (ev::KEY_NUMLOCK, xkb::MOD_NAME_NUM),
];
const MAX_GROUPS: usize = 4;

/// xkbcommon 0.8 exposes UTF-32 and native state, but not keysym_to_lower.
/// Keep the exact system XKB case mapping rather than an approximate Unicode
/// conversion (legacy keysyms and function symbols are not Unicode scalars).
#[allow(unsafe_code)]
pub fn keysym_to_lower(sym: u32) -> u32 {
    unsafe extern "C" {
        fn xkb_keysym_to_lower(keysym: u32) -> u32;
    }
    // SAFETY: takes and returns a value; no pointer, state, or ownership.
    unsafe { xkb_keysym_to_lower(sym) }
}
fn keycode(code: u32) -> xkb::Keycode {
    xkb::Keycode::new(code.wrapping_add(XkbTracker::EVDEV_TO_XKB_OFFSET))
}
fn is_locked(state: Option<&xkb::State>, name: &str) -> bool {
    state.is_some_and(|s| s.mod_name_is_active(name, xkb::STATE_MODS_LOCKED))
}
fn mod_mask(keymap: &xkb::Keymap, name: &str) -> u32 {
    1u32.checked_shl(keymap.mod_get_index(name)).unwrap_or(0)
}
fn state_for(keymap: &xkb::Keymap) -> Option<xkb::State> {
    let state = xkb::State::new(keymap);
    (!state.get_raw_ptr().is_null()).then_some(state)
}
fn update_locked(state: &mut xkb::State, locked: u32) {
    state.update_mask(
        state.serialize_mods(xkb::STATE_MODS_DEPRESSED),
        state.serialize_mods(xkb::STATE_MODS_LATCHED),
        locked,
        state.serialize_layout(xkb::STATE_LAYOUT_DEPRESSED),
        state.serialize_layout(xkb::STATE_LAYOUT_LATCHED),
        state.serialize_layout(xkb::STATE_LAYOUT_LOCKED),
    );
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyStroke {
    pub key: u32,
    pub modifiers: Vec<u32>,
}
pub type SharedKeymap = Rc<CompiledKeymap>;
/// Same immutable keymap can be shared by physical and delivered-client trackers;
/// each owns its own native XKB state.
pub struct CompiledKeymap {
    handle: xkb::Keymap,
    layouts: Vec<String>,
    options: String,
    latin_groups: Vec<xkb::LayoutIndex>,
}
impl CompiledKeymap {
    pub fn group_for(&self, name: &str) -> Option<xkb::LayoutIndex> {
        if name.is_empty() {
            Some(0)
        } else {
            self.layouts
                .iter()
                .position(|id| id == name)
                .map(|i| i as u32)
        }
    }
    pub fn layouts(&self) -> &[String] {
        &self.layouts
    }
}
/// Opaque prepared state: only this tracker can construct a checked native
/// state. A seat may hold two of them until both layouts are ready.
pub struct PreparedState(xkb::State);

pub struct XkbTracker {
    context: Option<xkb::Context>,
    keymap: Option<SharedKeymap>,
    state: Option<xkb::State>,
    latin_keymap: RefCell<Option<xkb::Keymap>>,
    latin_keymap_failed: Cell<bool>,
    shift_state: RefCell<Option<xkb::State>>,
    types_latin: Cell<Option<bool>>,
    locked_before_press: [bool; 2],
    lock_on_release: [Option<bool>; 2],
}
impl Default for XkbTracker {
    fn default() -> Self {
        Self::new(None)
    }
}
impl XkbTracker {
    pub const EVDEV_TO_XKB_OFFSET: u32 = 8;
    pub fn new(keymap: Option<SharedKeymap>) -> Self {
        let context = xkb::Context::new(xkb::CONTEXT_NO_ENVIRONMENT_NAMES);
        let mut this = Self {
            context: (!context.get_raw_ptr().is_null()).then_some(context),
            keymap: None,
            state: None,
            latin_keymap: RefCell::default(),
            latin_keymap_failed: Cell::new(false),
            shift_state: RefCell::default(),
            types_latin: Cell::new(None),
            locked_before_press: [false; 2],
            lock_on_release: [None; 2],
        };
        if let Some(keymap) = keymap.or_else(|| this.compile_keymap("")) {
            if let Some(state) = this.prepare_state(&keymap, &[], 0) {
                this.apply_keymap(keymap, state);
            }
        }
        this
    }
    pub fn shared_keymap(&self) -> Option<SharedKeymap> {
        self.keymap.clone()
    }
    pub fn update_keyboard_layout(&mut self, name: &str) -> bool {
        let Some(keymap) = self.compile_keymap(name) else {
            return false;
        };
        let Some(state) = self.prepare_state(&keymap, &[], 0) else {
            return false;
        };
        self.apply_keymap(keymap, state)
    }
    pub fn update_keyboard_layouts(&mut self, layouts: &[String]) -> bool {
        let Some(keymap) = self.compile_keymaps(layouts) else {
            return false;
        };
        let Some(state) = self.prepare_state(&keymap, &[], 0) else {
            return false;
        };
        self.apply_keymap(keymap, state)
    }
    pub fn set_active_layout(&mut self, name: &str) -> bool {
        self.group_for(name)
            .is_some_and(|group| self.set_group(group))
    }
    pub fn compile_keymap(&self, name: &str) -> Option<SharedKeymap> {
        if name.is_empty() {
            return self.compile_keymap_from_names("", "", "", None, Vec::new());
        }
        let (layout, variant) = name.split_once('-').unwrap_or((name, ""));
        // Historical single-layout parsing permits an explicitly empty variant.
        self.compile_keymap_from_names(
            "pc101",
            layout,
            variant,
            Some(String::new()),
            vec![name.into()],
        )
    }
    pub fn compile_keymaps(&self, layouts: &[String]) -> Option<SharedKeymap> {
        self.compile_keymaps_with_options(layouts, "")
    }
    pub fn compile_keymaps_with_options(
        &self,
        layouts: &[String],
        options: &str,
    ) -> Option<SharedKeymap> {
        if !Self::is_valid_layout_list(layouts) {
            return None;
        }
        let (names, variants): (Vec<_>, Vec<_>) = layouts
            .iter()
            .map(|id| id.split_once('-').unwrap_or((id, "")))
            .unzip();
        let result = self.compile_keymap_from_names(
            "pc101",
            &names.join(","),
            &variants.join(","),
            Some(options.to_string()),
            layouts.to_vec(),
        )?;
        (result.handle.num_layouts() as usize == layouts.len()).then_some(result)
    }
    pub fn is_valid_layout_list(layouts: &[String]) -> bool {
        if layouts.is_empty() || layouts.len() > MAX_GROUPS {
            return false;
        }
        let name_char = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
        for (i, id) in layouts.iter().enumerate() {
            let (layout, variant) = id.split_once('-').unwrap_or((id, ""));
            if layout.is_empty()
                || !layout.bytes().all(name_char)
                || (id.contains('-') && variant.is_empty())
                || !variant.bytes().all(|c| name_char(c) || c == b'-')
                || layouts[..i].contains(id)
            {
                return false;
            }
        }
        true
    }
    fn native_keymap(
        &self,
        model: &str,
        layout: &str,
        variant: &str,
        options: Option<String>,
    ) -> Option<xkb::Keymap> {
        // wrapper uses CString::new; reject interior NUL rather than panicking.
        if [model, layout, variant].iter().any(|s| s.contains('\0'))
            || options.as_deref().is_some_and(|s| s.contains('\0'))
        {
            return None;
        }
        xkb::Keymap::new_from_names(
            self.context.as_ref()?,
            "",
            model,
            layout,
            variant,
            options,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
    }
    fn compile_keymap_from_names(
        &self,
        model: &str,
        layout: &str,
        variant: &str,
        options: Option<String>,
        layouts: Vec<String>,
    ) -> Option<SharedKeymap> {
        let handle = self.native_keymap(model, layout, variant, options.clone())?;
        let mut latin_groups = Vec::new();
        for group in 0..handle.num_layouts() {
            for code in ev::KEY_1..=ev::KEY_SLASH {
                let key = keycode(code);
                if group >= handle.num_layouts_for_key(key) {
                    continue;
                }
                let syms = handle.key_get_syms_by_level(key, group, 0);
                if syms.len() == 1 && keysym_to_lower(syms[0].raw()) == KEY_a {
                    latin_groups.push(group);
                    break;
                }
            }
        }
        Some(Rc::new(CompiledKeymap {
            handle,
            layouts,
            options: options.unwrap_or_default(),
            latin_groups,
        }))
    }
    /// Prepare a replacement state without changing the current one. Seat
    /// can prepare both physical and client states before installing either.
    pub fn prepare_state(
        &self,
        keymap: &CompiledKeymap,
        held_keys: &[u32],
        group: u32,
    ) -> Option<PreparedState> {
        let mut state = state_for(&keymap.handle)?;
        let mut named_locks = 0;
        let mut current_locks = 0;
        let mut locks_before_replay = 0;
        for (i, &(code, name)) in LOCK_KEYS.iter().enumerate() {
            let mask = mod_mask(&keymap.handle, name);
            if mask == 0 {
                continue;
            }
            named_locks |= mask;
            let locked = is_locked(self.state.as_ref(), name);
            if locked {
                current_locks |= mask;
            }
            // Lock filters remember whether an action should unlock on release.
            let held = held_keys.contains(&code);
            if if held {
                self.locked_before_press[i]
            } else {
                locked
            } {
                locks_before_replay |= mask;
            }
        }
        let group = if group < keymap.handle.num_layouts() {
            group
        } else {
            0
        };
        state.update_mask(0, 0, locks_before_replay, 0, 0, group);
        for &code in held_keys {
            state.update_key(keycode(code), xkb::KeyDirection::Down);
        }
        let locked = state.serialize_mods(xkb::STATE_MODS_LOCKED);
        if locked & named_locks != current_locks {
            update_locked(&mut state, (locked & !named_locks) | current_locks);
        }
        Some(PreparedState(state))
    }
    /// Install an already prepared state, completing a pending unlock on the
    /// discarded old map even when the replacement remaps that key.
    pub fn apply_keymap(&mut self, keymap: SharedKeymap, prepared: PreparedState) -> bool {
        let state = prepared.0;
        // The native state's underlying map is Rc/refcounted by libxkbcommon;
        // only accept the state prepared for exactly this map.
        if state.get_keymap().get_raw_ptr() != keymap.handle.get_raw_ptr() {
            return false;
        }
        if let Some(old) = &mut self.state {
            for (i, &(code, name)) in LOCK_KEYS.iter().enumerate() {
                if self.lock_on_release[i].is_none() && self.locked_before_press[i] {
                    old.update_key(keycode(code), xkb::KeyDirection::Up);
                    self.lock_on_release[i] = Some(is_locked(Some(old), name));
                }
            }
        }
        self.keymap = Some(keymap);
        self.state = Some(state);
        self.types_latin.set(None);
        self.shift_state.get_mut().take();
        true
    }
    pub fn has_layouts(&self, layouts: &[String]) -> bool {
        self.has_layouts_with_options(layouts, "")
    }
    pub fn has_layouts_with_options(&self, layouts: &[String], options: &str) -> bool {
        !layouts.is_empty()
            && self
                .keymap
                .as_ref()
                .is_some_and(|k| k.layouts == layouts && k.options == options)
    }
    pub fn group_for(&self, name: &str) -> Option<u32> {
        self.keymap.as_ref()?.group_for(name)
    }
    pub fn set_group(&mut self, group: u32) -> bool {
        let (Some(keymap), Some(state)) = (&self.keymap, &mut self.state) else {
            return false;
        };
        if group >= keymap.handle.num_layouts() {
            return false;
        }
        let before = state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE);
        state.update_mask(
            state.serialize_mods(xkb::STATE_MODS_DEPRESSED),
            state.serialize_mods(xkb::STATE_MODS_LATCHED),
            state.serialize_mods(xkb::STATE_MODS_LOCKED),
            0,
            0,
            group,
        );
        self.types_latin.set(None);
        before != state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE)
    }
    pub fn layout_name(&self) -> String {
        let (Some(keymap), Some(state)) = (&self.keymap, &self.state) else {
            return String::new();
        };
        keymap
            .layouts
            .get(state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE) as usize)
            .cloned()
            .unwrap_or_default()
    }
    pub fn update_key(&mut self, code: u32, pressed: bool) {
        let Some(state) = &mut self.state else {
            return;
        };
        if pressed {
            for (i, &(lock_code, name)) in LOCK_KEYS.iter().enumerate() {
                if code == lock_code {
                    self.locked_before_press[i] = is_locked(Some(state), name);
                }
            }
        }
        state.update_key(
            keycode(code),
            if pressed {
                xkb::KeyDirection::Down
            } else {
                xkb::KeyDirection::Up
            },
        );
        if !pressed {
            for (i, &(lock_code, name)) in LOCK_KEYS.iter().enumerate() {
                if code != lock_code {
                    continue;
                }
                self.locked_before_press[i] = false;
                if let Some(lock) = self.lock_on_release[i].take() {
                    self.set_lock(name, lock);
                }
            }
        }
    }
    pub fn keysym(&self, code: u32) -> u32 {
        self.state.as_ref().map_or(KEY_NoSymbol, |state| {
            state.key_get_one_sym(keycode(code)).raw()
        })
    }
    /// The delivered XKB state's native text, including control characters
    /// and multi-symbol UTF-8. Unlike keysym_to_utf32, this reflects the
    /// actual Ctrl/AltGr/layout state. The source Toolkit KeyEvent remains
    /// keysym-based; the GPUI Linux adapter consumes this separate snapshot.
    #[cfg(feature = "gpui-content")]
    pub(crate) fn native_key_text(&self, code: u32) -> Option<(u32, String)> {
        let state = self.state.as_ref()?;
        let key = keycode(code);
        Some((state.key_get_utf32(key), state.key_get_utf8(key)))
    }
    pub fn base_keysym(&self, code: u32) -> u32 {
        let (Some(keymap), Some(state)) = (&self.keymap, &self.state) else {
            return KEY_NoSymbol;
        };
        let key = keycode(code);
        let layout = state.key_get_layout(key);
        let syms = keymap.handle.key_get_syms_by_level(key, layout, 0);
        keysym_to_lower(
            syms.first()
                .copied()
                .unwrap_or_else(|| state.key_get_one_sym(key))
                .raw(),
        )
    }
    pub fn shifted_keysym(&self, code: u32) -> u32 {
        let (Some(keymap), Some(state)) = (&self.keymap, &self.state) else {
            return KEY_NoSymbol;
        };
        let key = keycode(code);
        let mut shift_state = self.shift_state.borrow_mut();
        if shift_state.is_none() {
            *shift_state = state_for(&keymap.handle);
        }
        let Some(shift_state) = shift_state.as_mut() else {
            return self.base_keysym(code);
        };
        let layout = state.key_get_layout(key);
        shift_state.update_mask(
            mod_mask(&keymap.handle, xkb::MOD_NAME_SHIFT),
            0,
            0,
            0,
            0,
            layout,
        );
        keysym_to_lower(shift_state.key_get_one_sym(key).raw())
    }
    pub fn latin_keysym(&self, code: u32) -> u32 {
        let base = self.base_keysym(code);
        let latin = self.types_latin.get().unwrap_or_else(|| {
            let latin = (KEY_a..=KEY_z).contains(&self.base_keysym(ev::KEY_A));
            self.types_latin.set(Some(latin));
            latin
        });
        if latin {
            base
        } else {
            self.us_base_keysym(code, base)
        }
    }
    fn us_base_keysym(&self, code: u32, base: u32) -> u32 {
        if self.latin_keymap_failed.get() {
            return base;
        }
        let mut keymap = self.latin_keymap.borrow_mut();
        if keymap.is_none() {
            *keymap = self.native_keymap("pc101", "us", "", Some(String::new()));
            if keymap.is_none() {
                self.latin_keymap_failed.set(true);
                return base;
            }
        }
        keymap
            .as_ref()
            .and_then(|k| {
                k.key_get_syms_by_level(keycode(code), 0, 0)
                    .first()
                    .copied()
            })
            .map_or(base, |sym| keysym_to_lower(sym.raw()))
    }
    pub fn shortcut_keysym(&self, code: u32, base: u32) -> u32 {
        let ascii_alnum = |sym| (KEY_a..=KEY_z).contains(&sym) || (KEY_0..=KEY_9).contains(&sym);
        let (Some(keymap), Some(state)) = (&self.keymap, &self.state) else {
            return base;
        };
        if ascii_alnum(base)
            || xkb::keysym_to_utf32(xkb::Keysym::new(base)) < 0x20
            || (KEY_KP_Space..=KEY_KP_Equal).contains(&base)
        {
            return base;
        }
        let active = state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE);
        if keymap.latin_groups.contains(&active) {
            return base;
        }
        let fallback = if let Some(&group) = keymap.latin_groups.first() {
            let syms = keymap.handle.key_get_syms_by_level(keycode(code), group, 0);
            if syms.len() == 1 {
                keysym_to_lower(syms[0].raw())
            } else {
                base
            }
        } else {
            self.us_base_keysym(code, base)
        };
        if ascii_alnum(fallback) {
            fallback
        } else {
            base
        }
    }
    pub fn key_stroke(&self, sym: u32) -> Option<KeyStroke> {
        let (Some(keymap), Some(state)) = (&self.keymap, &self.state) else {
            return None;
        };
        if sym == KEY_NoSymbol {
            return None;
        }
        let mut scratch = state_for(&keymap.handle)?;
        let mut mask_of = |code| {
            scratch.update_mask(0, 0, 0, 0, 0, 0);
            scratch.update_key(keycode(code), xkb::KeyDirection::Down);
            scratch.serialize_mods(xkb::STATE_MODS_DEPRESSED)
        };
        let mut keys = vec![(ev::KEY_LEFTSHIFT, mask_of(ev::KEY_LEFTSHIFT))];
        if self.base_keysym(ev::KEY_RIGHTALT) == KEY_ISO_Level3_Shift {
            keys.push((ev::KEY_RIGHTALT, mask_of(ev::KEY_RIGHTALT)));
        }
        let locked = state.serialize_mods(xkb::STATE_MODS_LOCKED);
        let layout = state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE);
        let first = keymap
            .handle
            .min_keycode()
            .raw()
            .max(Self::EVDEV_TO_XKB_OFFSET);
        let last = keymap.handle.max_keycode().raw();
        let combinations = 1u32 << keys.len();
        for size in 0..=keys.len() as u32 {
            for combination in 0..combinations {
                if combination.count_ones() != size {
                    continue;
                }
                let mut stroke = KeyStroke::default();
                let mut depressed = 0;
                for (i, &(code, mask)) in keys.iter().enumerate() {
                    if combination & (1 << i) != 0 {
                        stroke.modifiers.push(code);
                        depressed |= mask;
                    }
                }
                scratch.update_mask(depressed, 0, locked, 0, 0, layout);
                for code in first..=last {
                    if scratch.key_get_one_sym(xkb::Keycode::new(code)).raw() == sym {
                        stroke.key = code - Self::EVDEV_TO_XKB_OFFSET;
                        return Some(stroke);
                    }
                }
            }
        }
        None
    }
    pub fn modifier_pressed(&self, name: &str) -> bool {
        !name.contains('\0')
            && self.state.as_ref().is_some_and(|state| {
                state.mod_name_is_active(name, xkb::STATE_MODS_DEPRESSED | xkb::STATE_MODS_LATCHED)
            })
    }
    pub fn modifier_active(&self, name: &str) -> bool {
        !name.contains('\0')
            && self
                .state
                .as_ref()
                .is_some_and(|state| state.mod_name_is_active(name, xkb::STATE_MODS_EFFECTIVE))
    }
    pub fn keymap(&self) -> String {
        self.keymap.as_ref().map_or_else(String::new, |keymap| {
            keymap.handle.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1)
        })
    }
    pub fn modifiers(&self) -> KeyboardModifiers {
        let Some(state) = &self.state else {
            return KeyboardModifiers::default();
        };
        KeyboardModifiers {
            depressed: state.serialize_mods(xkb::STATE_MODS_DEPRESSED),
            locked: state.serialize_mods(xkb::STATE_MODS_LOCKED),
            latched: state.serialize_mods(xkb::STATE_MODS_LATCHED),
            group: state.serialize_layout(xkb::STATE_LAYOUT_EFFECTIVE),
        }
    }
    pub fn key_repeats(&self, code: u32) -> bool {
        self.keymap
            .as_ref()
            .is_some_and(|k| k.handle.key_repeats(keycode(code)))
    }
    pub fn leds(&self) -> u32 {
        let Some(state) = &self.state else {
            return 0;
        };
        [
            (xkb::LED_NAME_NUM, keyboard_led::NUM_LOCK),
            (xkb::LED_NAME_CAPS, keyboard_led::CAPS_LOCK),
            (xkb::LED_NAME_SCROLL, keyboard_led::SCROLL_LOCK),
        ]
        .into_iter()
        .fold(0, |leds, (name, led)| {
            if state.led_name_is_active(name) {
                leds | led
            } else {
                leds
            }
        })
    }
    pub fn num_lock(&self) -> bool {
        is_locked(self.state.as_ref(), xkb::MOD_NAME_NUM)
    }
    pub fn set_num_lock(&mut self, enabled: bool) -> bool {
        self.set_lock(xkb::MOD_NAME_NUM, enabled)
    }
    fn set_lock(&mut self, name: &str, enabled: bool) -> bool {
        let (Some(keymap), Some(state)) = (&self.keymap, &mut self.state) else {
            return false;
        };
        let mask = mod_mask(&keymap.handle, name);
        if mask == 0 {
            return false;
        }
        let current = state.serialize_mods(xkb::STATE_MODS_LOCKED);
        let updated = if enabled {
            current | mask
        } else {
            current & !mask
        };
        if current == updated {
            return false;
        }
        update_locked(state, updated);
        true
    }
    /// Source caller uses the same keymap for both trackers.
    pub fn copy_locks(&mut self, source: &XkbTracker) -> bool {
        let (Some(state), Some(source)) = (&mut self.state, &source.state) else {
            return false;
        };
        let locked = source.serialize_mods(xkb::STATE_MODS_LOCKED);
        let locked_layout = source.serialize_layout(xkb::STATE_LAYOUT_LOCKED);
        if locked == state.serialize_mods(xkb::STATE_MODS_LOCKED)
            && locked_layout == state.serialize_layout(xkb::STATE_LAYOUT_LOCKED)
        {
            return false;
        }
        state.update_mask(
            state.serialize_mods(xkb::STATE_MODS_DEPRESSED),
            state.serialize_mods(xkb::STATE_MODS_LATCHED),
            locked,
            state.serialize_layout(xkb::STATE_LAYOUT_DEPRESSED),
            state.serialize_layout(xkb::STATE_LAYOUT_LATCHED),
            locked_layout,
        );
        true
    }
}
