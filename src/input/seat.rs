// Copyright 2015 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/seat.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Seat's native keyboard, focus/observer and shared input policy. Pointer and
//! touch dispatch, drag/selection and device/protocol binding are other source
//! sections; they must use this same Seat, never another keyboard state.
use super::{
    cursor_shape::CursorShape,
    key_translator::{DeliveredKeys, KeyTranslator},
    keyboard::Keyboard,
    keyboard_delegate::PressedKeys,
    pointer_constraints::{PointerConstraintSeat, PointerConstraints},
    seat_observer::{SeatObserver, SeatObserverId},
    session_gate::SessionGate,
    shortcuts_inhibition::ShortcutsInhibition,
    types::{
        ButtonFlags, KeyRepeatSettings, KeyState, ShortcutConvention, Timestamp,
        button_flag_from_evdev,
    },
    xkb_tracker::{SharedKeymap, XkbTracker},
};
use crate::compositor::{
    sub_surface::{SurfaceHierarchy, SurfaceId},
    surface_observer::{ObserverId, SurfaceObserver},
};
use lawn_toolkit::base::geometry::PointF;
use std::{
    cell::{Cell, Ref, RefCell, RefMut},
    collections::{BTreeMap, BTreeSet},
    rc::{Rc, Weak},
};
type KeyFilter = Rc<dyn Fn(Timestamp, u32, bool) -> bool>;
struct ObserverEntry {
    id: SeatObserverId,
    observer: Weak<dyn SeatObserver>,
}
pub struct Seat {
    this: Weak<Seat>,
    pointer_constraints: Rc<PointerConstraints>,
    shortcuts_inhibition: Rc<ShortcutsInhibition>,
    physical_xkb: RefCell<XkbTracker>,
    client_xkb: Rc<RefCell<XkbTracker>>,
    key_translator: RefCell<KeyTranslator>,
    delivered: DeliveredKeys,
    key_repeat_settings: Cell<KeyRepeatSettings>,
    observers: RefCell<Vec<ObserverEntry>>,
    next_observer: Cell<u64>,
    keyboards: RefCell<Vec<Weak<Keyboard>>>,
    session_gate: RefCell<Option<Rc<dyn SessionGate>>>,
    focused_surface: Cell<Option<SurfaceId>>,
    focus_borrowed: Cell<bool>,
    surface_observers: RefCell<BTreeMap<SurfaceId, ObserverId>>,
    pointer_grab_surface: Cell<Option<SurfaceId>>,
    cursor_position: Cell<PointF>,
    compositor_cursor_shape: Cell<CursorShape>,
    cursor_override: Cell<Option<CursorShape>>,
    pressed_buttons: Cell<ButtonFlags>,
    drag_serials: RefCell<BTreeMap<u32, ButtonFlags>>,
    pressed_keys: RefCell<PressedKeys>,
    input_method_filter: RefCell<Option<KeyFilter>>,
    input_method_keys: RefCell<BTreeSet<u32>>,
    suppressed_keys: RefCell<BTreeSet<u32>>,
    was_shutdown: Cell<bool>,
}
impl Seat {
    pub fn new() -> Rc<Self> {
        let physical_xkb = XkbTracker::default();
        let client_xkb = Rc::new(RefCell::new(XkbTracker::new(physical_xkb.shared_keymap())));
        Rc::new_cyclic(|this: &Weak<Self>| {
            let weak = this.clone();
            let mut key_translator =
                KeyTranslator::new(client_xkb.clone(), move |timestamp, code, pressed| {
                    if let Some(seat) = weak.upgrade() {
                        seat.deliver_key(timestamp, code, pressed);
                    }
                });
            let weak = this.clone();
            key_translator.set_pointer_buttons_provider(Some(Box::new(move || {
                weak.upgrade().is_some_and(|s| s.pressed_buttons() != 0)
            })));
            let delivered = key_translator.delivered_state();
            Self {
                this: this.clone(),
                pointer_constraints: PointerConstraints::new(),
                shortcuts_inhibition: ShortcutsInhibition::new(),
                physical_xkb: RefCell::new(physical_xkb),
                client_xkb,
                key_translator: RefCell::new(key_translator),
                delivered,
                key_repeat_settings: Cell::new(KeyRepeatSettings::default()),
                observers: RefCell::default(),
                next_observer: Cell::new(0),
                keyboards: RefCell::default(),
                session_gate: RefCell::default(),
                focused_surface: Cell::new(None),
                focus_borrowed: Cell::new(false),
                surface_observers: RefCell::default(),
                pointer_grab_surface: Cell::new(None),
                cursor_position: Cell::new(PointF::default()),
                compositor_cursor_shape: Cell::new(CursorShape::Default),
                cursor_override: Cell::new(None),
                pressed_buttons: Cell::new(0),
                drag_serials: RefCell::default(),
                pressed_keys: RefCell::default(),
                input_method_filter: RefCell::default(),
                input_method_keys: RefCell::default(),
                suppressed_keys: RefCell::default(),
                was_shutdown: Cell::new(false),
            }
        })
    }
    pub fn was_shutdown(&self) -> bool {
        self.was_shutdown.get()
    }
    pub fn shutdown(&self, tree: &mut SurfaceHierarchy) {
        if self.was_shutdown.replace(true) {
            return;
        }
        self.pointer_grab_surface.set(None);
        self.focused_surface.set(None);
        self.focus_borrowed.set(false);
        let observers = std::mem::take(&mut *self.surface_observers.borrow_mut());
        for (surface, id) in observers {
            tree.remove_surface_observer(surface, id);
        }
        self.pointer_constraints.shutdown(tree);
        self.shortcuts_inhibition.shutdown(tree);
    }
    pub fn xkb_tracker(&self) -> Ref<'_, XkbTracker> {
        self.physical_xkb.borrow()
    }
    pub fn xkb_tracker_mut(&self) -> RefMut<'_, XkbTracker> {
        self.physical_xkb.borrow_mut()
    }
    pub fn client_xkb_tracker(&self) -> Ref<'_, XkbTracker> {
        self.client_xkb.borrow()
    }
    pub fn key_translator(&self) -> RefMut<'_, KeyTranslator> {
        self.key_translator.borrow_mut()
    }
    pub fn shortcut_convention(&self) -> ShortcutConvention {
        self.key_translator.borrow().convention()
    }
    pub fn set_shortcut_convention(&self, convention: ShortcutConvention) {
        self.key_translator.borrow_mut().set_convention(convention);
    }
    pub fn add_observer(&self, observer: &Rc<dyn SeatObserver>) -> SeatObserverId {
        let weak = Rc::downgrade(observer);
        let mut list = self.observers.borrow_mut();
        list.retain(|entry| entry.observer.strong_count() != 0);
        if let Some(entry) = list.iter().find(|entry| entry.observer.ptr_eq(&weak)) {
            return entry.id;
        }
        let next = self.next_observer.get() + 1;
        self.next_observer.set(next);
        let id = SeatObserverId(next);
        list.push(ObserverEntry { id, observer: weak });
        id
    }
    pub fn remove_observer(&self, id: SeatObserverId) {
        self.observers.borrow_mut().retain(|entry| entry.id != id);
    }
    fn notify_observers(&self, mut callback: impl FnMut(&dyn SeatObserver)) {
        let ids: Vec<_> = self
            .observers
            .borrow()
            .iter()
            .map(|entry| entry.id)
            .collect();
        for id in ids {
            let live = self
                .observers
                .borrow()
                .iter()
                .find(|entry| entry.id == id)
                .and_then(|entry| entry.observer.upgrade());
            if let Some(live) = live {
                callback(live.as_ref());
            }
        }
    }
    pub(super) fn add_keyboard(&self, keyboard: &Rc<Keyboard>) {
        let weak = Rc::downgrade(keyboard);
        let mut keyboards = self.keyboards.borrow_mut();
        keyboards.retain(|k| k.strong_count() != 0);
        if !keyboards.iter().any(|k| k.ptr_eq(&weak)) {
            keyboards.push(weak);
        }
    }
    pub(super) fn remove_keyboard(&self, keyboard: &Weak<Keyboard>) {
        self.keyboards.borrow_mut().retain(|k| !k.ptr_eq(keyboard));
    }
    pub fn set_keyboard_layout(&self, name: &str) -> bool {
        let keymap = self.physical_xkb.borrow().compile_keymap(name);
        keymap.is_some_and(|k| self.apply_keymap(k, name))
    }
    pub fn set_keyboard_layouts(&self, layouts: &[String], active: &str) -> bool {
        if !XkbTracker::is_valid_layout_list(layouts)
            || (!active.is_empty() && !layouts.iter().any(|s| s == active))
        {
            return false;
        }
        if self.physical_xkb.borrow().has_layouts(layouts)
            && self.client_xkb.borrow().has_layouts(layouts)
        {
            let group = self.physical_xkb.borrow().group_for(active);
            let Some(group) = group else {
                return false;
            };
            let physical = self.physical_xkb.borrow_mut().set_group(group);
            let client = self.client_xkb.borrow_mut().set_group(group);
            if client || physical {
                self.notify_keyboard_modifiers();
            }
            return true;
        }
        let keymap = self.physical_xkb.borrow().compile_keymaps(layouts);
        keymap.is_some_and(|k| self.apply_keymap(k, active))
    }
    fn apply_keymap(&self, keymap: SharedKeymap, active: &str) -> bool {
        let Some(group) = keymap.group_for(active) else {
            return false;
        };
        let held: Vec<_> = self.pressed_keys.borrow().keys().copied().collect();
        let client_held = self.delivered.keys();
        let state = self
            .physical_xkb
            .borrow()
            .prepare_state(&keymap, &held, group);
        let client = self
            .client_xkb
            .borrow()
            .prepare_state(&keymap, &client_held, group);
        let (Some(state), Some(client)) = (state, client) else {
            return false;
        };
        self.physical_xkb
            .borrow_mut()
            .apply_keymap(keymap.clone(), state);
        self.client_xkb.borrow_mut().apply_keymap(keymap, client);
        self.notify_observers(|o| o.on_keyboard_layout_updated(self));
        true
    }
    pub fn set_num_lock(&self, enabled: bool) {
        let first = self.physical_xkb.borrow_mut().set_num_lock(enabled);
        let second = self.client_xkb.borrow_mut().set_num_lock(enabled);
        if first || second {
            self.notify_keyboard_modifiers();
        }
    }
    pub fn key_repeat_settings(&self) -> KeyRepeatSettings {
        self.key_repeat_settings.get()
    }
    pub fn set_key_repeat_settings(&self, settings: KeyRepeatSettings) {
        if self.key_repeat_settings.replace(settings) != settings {
            self.notify_observers(|o| o.on_key_repeat_settings_changed(self));
        }
    }
    pub fn pointer_constraints(&self) -> &Rc<PointerConstraints> {
        &self.pointer_constraints
    }
    pub fn shortcuts_inhibition(&self) -> &Rc<ShortcutsInhibition> {
        &self.shortcuts_inhibition
    }
    pub fn break_input_capture(&self, tree: &mut SurfaceHierarchy) -> bool {
        let inhibited = self.shortcuts_inhibition.break_by_user_action(tree, self);
        let constrained = self.pointer_constraints.break_by_user_action(tree, self);
        inhibited || constrained
    }
    pub fn set_session_gate(&self, gate: Option<Rc<dyn SessionGate>>) {
        *self.session_gate.borrow_mut() = gate;
    }
    pub fn session_gate(&self) -> Option<Rc<dyn SessionGate>> {
        self.session_gate.borrow().clone()
    }
    pub fn allows_focus(&self, surface: Option<SurfaceId>) -> bool {
        self.session_gate()
            .is_none_or(|gate| gate.allows_focus(surface))
    }
    pub fn focused_surface(&self) -> Option<SurfaceId> {
        self.focused_surface.get()
    }
    pub fn focus_is_borrowed(&self) -> bool {
        self.focus_borrowed.get()
    }
    fn observe_surface(&self, tree: &mut SurfaceHierarchy, surface: SurfaceId) {
        if self.surface_observers.borrow().contains_key(&surface) {
            return;
        }
        let Some(this) = self.this.upgrade() else {
            return;
        };
        let erased: Rc<dyn SurfaceObserver> = this;
        if let Some(id) = tree.add_surface_observer(surface, &erased) {
            self.surface_observers.borrow_mut().insert(surface, id);
        }
    }
    fn maybe_remove_surface_observer(
        &self,
        tree: &mut SurfaceHierarchy,
        surface: Option<SurfaceId>,
    ) {
        let Some(surface) = surface else {
            return;
        };
        if Some(surface) == self.focused_surface.get()
            || Some(surface) == self.pointer_grab_surface.get()
        {
            return;
        }
        if let Some(id) = self.surface_observers.borrow_mut().remove(&surface) {
            tree.remove_surface_observer(surface, id);
        }
    }
    pub fn set_focused_surface(
        &self,
        tree: &mut SurfaceHierarchy,
        surface: Option<SurfaceId>,
        borrowed: bool,
    ) {
        let surface =
            surface.filter(|&id| tree.surface(id).is_some() && self.allows_focus(Some(id)));
        let borrowed = borrowed && surface.is_some();
        if self.was_shutdown()
            || (surface == self.focused_surface.get() && borrowed == self.focus_borrowed.get())
        {
            return;
        }
        let lost = self.focused_surface.replace(surface);
        self.focus_borrowed.set(borrowed);
        if let Some(surface) = surface {
            self.observe_surface(tree, surface);
        }
        self.maybe_remove_surface_observer(tree, lost);
        self.notify_observers(|o| o.on_surface_focused(self, tree, surface, lost));
        self.shortcuts_inhibition.update(tree, self);
        self.pointer_constraints.update(tree, self);
    }
    pub fn update_key_state(&self, code: u32, pressed: bool) -> bool {
        if self.was_shutdown() {
            return false;
        }
        if pressed {
            let mut keys = self.pressed_keys.borrow_mut();
            if keys.contains_key(&code) {
                return false;
            }
            keys.insert(code, KeyState { code });
        } else {
            if self.pressed_keys.borrow_mut().remove(&code).is_none() {
                return false;
            }
            self.suppressed_keys.borrow_mut().remove(&code);
        }
        self.physical_xkb.borrow_mut().update_key(code, pressed);
        true
    }
    pub fn pressed_keys(&self) -> PressedKeys {
        self.pressed_keys.borrow().clone()
    }
    pub fn client_pressed_keys(&self) -> PressedKeys {
        let captured = self.input_method_keys.borrow();
        self.delivered
            .keys()
            .into_iter()
            .filter(|code| !captured.contains(code))
            .map(|code| (code, KeyState { code }))
            .collect()
    }
    pub fn key_suppressed(&self, code: u32) -> bool {
        self.suppressed_keys.borrow().contains(&code)
    }
    pub fn suppress_key(&self, code: u32) {
        self.suppressed_keys.borrow_mut().insert(code);
    }
    pub fn notify_keyboard_modifiers(&self) {
        self.notify_observers(|o| o.on_keyboard_modifier_updated(self));
    }
    pub fn sync_keyboard_locks(&self) {
        let changed = self
            .client_xkb
            .borrow_mut()
            .copy_locks(&self.physical_xkb.borrow());
        if changed {
            self.notify_keyboard_modifiers();
        }
    }
    pub fn dispatch_key(&self, timestamp: Timestamp, code: u32, pressed: bool) {
        if !self.was_shutdown() {
            self.key_translator
                .borrow_mut()
                .on_key(timestamp, code, pressed);
        }
    }
    pub fn set_input_method_filter(&self, filter: Option<KeyFilter>) {
        *self.input_method_filter.borrow_mut() = filter;
    }
    fn deliver_key(&self, timestamp: Timestamp, code: u32, pressed: bool) {
        if self.was_shutdown() {
            return;
        }
        let before = {
            let mut xkb = self.client_xkb.borrow_mut();
            let before = xkb.modifiers();
            xkb.update_key(code, pressed);
            before
        };
        let captured = self.input_method_keys.borrow().contains(&code);
        let filter = self.input_method_filter.borrow().clone();
        let accepted = (pressed || captured) && filter.is_some_and(|f| f(timestamp, code, pressed));
        if accepted {
            if pressed {
                self.input_method_keys.borrow_mut().insert(code);
            } else {
                self.input_method_keys.borrow_mut().remove(&code);
            }
        } else if pressed || !self.input_method_keys.borrow_mut().remove(&code) {
            self.dispatch_key_to_clients(timestamp, code, pressed);
        }
        if self.client_xkb.borrow().modifiers() != before {
            self.notify_keyboard_modifiers();
        }
    }
    pub fn tap_keys(&self, timestamp: Timestamp, codes: &[u32]) {
        for &code in codes {
            self.deliver_key(timestamp, code, true);
        }
        for &code in codes.iter().rev() {
            self.deliver_key(timestamp, code, false);
        }
    }
    pub fn dispatch_key_to_clients(&self, timestamp: Timestamp, code: u32, pressed: bool) {
        if self.was_shutdown() {
            return;
        }
        let snapshot = self.keyboards.borrow().clone();
        for key in snapshot {
            let live = self
                .keyboards
                .borrow()
                .iter()
                .any(|entry| entry.ptr_eq(&key));
            if live {
                if let Some(keyboard) = key.upgrade() {
                    keyboard.on_key(timestamp, code, pressed);
                }
            }
        }
    }
    /// Normal non-drag keyboard dispatch. The original DragController's
    /// interception will be attached to this same path when ported.
    pub fn on_key(&self, timestamp: Timestamp, code: u32, pressed: bool) {
        let suppressed = self.key_suppressed(code);
        if self.update_key_state(code, pressed) && !suppressed {
            self.dispatch_key(timestamp, code, pressed);
        }
    }
    pub fn cursor_position(&self) -> PointF {
        self.cursor_position.get()
    }
    pub fn update_cursor_position(&self, position: PointF) {
        if self.was_shutdown() {
            return;
        }
        self.cursor_position.set(position);
        self.notify_observers(|o| o.on_cursor_position_changed(self));
    }
    pub fn compositor_cursor_shape(&self) -> CursorShape {
        self.compositor_cursor_shape.get()
    }
    pub fn set_compositor_cursor_shape(&self, shape: CursorShape) {
        if self.compositor_cursor_shape.replace(shape) != shape {
            self.notify_cursor_changed();
        }
    }
    pub fn cursor_override(&self) -> Option<CursorShape> {
        self.cursor_override.get()
    }
    pub fn set_cursor_override(&self, shape: Option<CursorShape>) {
        if self.cursor_override.replace(shape) != shape {
            self.notify_cursor_changed();
        }
    }
    pub fn notify_cursor_changed(&self) {
        self.notify_observers(|o| o.on_cursor_changed(self));
    }
    pub fn pressed_buttons(&self) -> ButtonFlags {
        self.pressed_buttons.get()
    }
    pub fn update_pointer_button_state(&self, button: u32, pressed: bool) {
        if self.was_shutdown() {
            return;
        }
        let changed = button_flag_from_evdev(button);
        let old = self.pressed_buttons.get();
        if pressed {
            self.pressed_buttons.set(old | changed);
        } else {
            self.pressed_buttons.set(old & !changed);
            self.drag_serials
                .borrow_mut()
                .retain(|_, flags| *flags & changed == 0);
        }
    }
    pub fn pointer_grab_surface(&self) -> Option<SurfaceId> {
        self.pointer_grab_surface.get()
    }
    pub fn set_pointer_grab_surface(
        &self,
        tree: &mut SurfaceHierarchy,
        surface: Option<SurfaceId>,
    ) {
        if surface == self.pointer_grab_surface.get() {
            return;
        }
        let released = self.pointer_grab_surface.replace(surface);
        self.drag_serials.borrow_mut().clear();
        if let Some(surface) = surface {
            self.observe_surface(tree, surface);
        }
        self.maybe_remove_surface_observer(tree, released);
    }
    pub fn end_pointer_grab_if_released(&self, tree: &mut SurfaceHierarchy) {
        if self.pressed_buttons.get() == 0 {
            self.set_pointer_grab_surface(tree, None);
        }
    }
    pub fn record_drag_serial(&self, serial: u32, button: ButtonFlags) {
        if self.pointer_grab_surface.get().is_some() && self.pressed_buttons.get() & button != 0 {
            let mut serials = self.drag_serials.borrow_mut();
            if serials.len() >= 256 {
                serials.clear();
            }
            serials.insert(serial, button);
        }
    }
    pub fn drag_serial(&self, origin: Option<SurfaceId>, serial: u32) -> ButtonFlags {
        if origin.is_none() || origin != self.pointer_grab_surface.get() {
            return 0;
        }
        self.drag_serials
            .borrow()
            .get(&serial)
            .copied()
            .unwrap_or(0)
            & self.pressed_buttons.get()
    }
    pub fn consume_drag_serials(&self) {
        self.drag_serials.borrow_mut().clear();
    }
}
impl SurfaceObserver for Seat {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, surface: SurfaceId) {
        self.surface_observers.borrow_mut().remove(&surface);
        if self.pointer_grab_surface.get() == Some(surface) {
            self.pointer_grab_surface.set(None);
        }
        if self.focused_surface.get() != Some(surface) {
            return;
        }
        self.focused_surface.set(None);
        self.focus_borrowed.set(false);
        self.notify_observers(|o| o.on_surface_focused(self, tree, None, Some(surface)));
        self.shortcuts_inhibition.update(tree, self);
        self.pointer_constraints.update(tree, self);
    }
}
impl PointerConstraintSeat for Seat {
    fn was_shutdown(&self) -> bool {
        self.was_shutdown()
    }
    // These original fields become live when DragController and Pointer
    // resource registries are ported. No active pointer can be invented here.
    fn drag_grabs_input(&self) -> bool {
        false
    }
    fn session_restricts_input(&self) -> bool {
        self.session_gate()
            .is_some_and(|gate| gate.restricts_input())
    }
    fn pointer_focus(&self) -> Option<SurfaceId> {
        None
    }
    fn focused_surface(&self) -> Option<SurfaceId> {
        self.focused_surface()
    }
    fn cursor_position(&self) -> PointF {
        self.cursor_position()
    }
}
