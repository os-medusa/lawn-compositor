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
use super::types::fuzzy_equal;
use super::{
    cursor_shape::CursorShape,
    drag_controller::DragController,
    hit_test::{TargetSurface, find_target_surface_in},
    key_translator::{DeliveredKeys, KeyTranslator},
    keyboard::Keyboard,
    keyboard_delegate::PressedKeys,
    pointer::Pointer,
    pointer_constraints::{PointerConstraintSeat, PointerConstraints},
    pointer_gesture_delegate::{GestureType, GestureUpdate},
    relative_pointer_delegate::RelativeMotion,
    seat_observer::{SeatObserver, SeatObserverId},
    session_gate::SessionGate,
    shortcuts_inhibition::ShortcutsInhibition,
    touch::Touch,
    types::{
        ButtonFlags, KeyRepeatSettings, KeyState, ShortcutConvention, Timestamp,
        button_flag_from_evdev,
    },
    xkb_tracker::{SharedKeymap, XkbTracker},
};
use crate::clipboard::selection::SelectionController;
use crate::compositor::{
    sub_surface::{SurfaceHierarchy, SurfaceId},
    surface_observer::{ObserverId, SurfaceObserver},
};
use crate::scene::node::NodeRef;
use lawn_toolkit::base::{auto_reset::ScopeGuard, geometry::PointF};
use std::{
    cell::{Cell, Ref, RefCell, RefMut},
    collections::{BTreeMap, BTreeSet},
    rc::{Rc, Weak},
};
type KeyFilter = Rc<dyn Fn(Timestamp, u32, bool) -> bool>;
#[derive(Clone, Copy)]
struct DeliveredTouch {
    surface: SurfaceId,
    location: PointF,
    order: u64,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TouchPoint {
    pub id: i32,
    pub location: PointF,
}
struct PointerTarget {
    root: Option<NodeRef>,
    location: PointF,
    target: Option<TargetSurface>,
}
struct ObserverEntry {
    id: SeatObserverId,
    observer: Weak<dyn SeatObserver>,
    delivered_focus: (Option<SurfaceId>, bool),
}
pub struct Seat {
    this: Weak<Seat>,
    drag: Rc<DragController>,
    pointer_constraints: Rc<PointerConstraints>,
    shortcuts_inhibition: Rc<ShortcutsInhibition>,
    selection: Rc<SelectionController>,
    primary_selection: Rc<SelectionController>,
    physical_xkb: RefCell<XkbTracker>,
    client_xkb: Rc<RefCell<XkbTracker>>,
    key_translator: RefCell<KeyTranslator>,
    delivered: DeliveredKeys,
    key_repeat_settings: Cell<KeyRepeatSettings>,
    observers: RefCell<Vec<ObserverEntry>>,
    next_observer: Cell<u64>,
    keyboards: RefCell<Vec<Weak<Keyboard>>>,
    pointers: RefCell<Vec<Weak<Pointer>>>,
    touches: RefCell<Vec<Weak<Touch>>>,
    has_touch: Cell<bool>,
    touch_points: RefCell<BTreeMap<i32, DeliveredTouch>>,
    touch_order: Cell<u64>,
    dispatching_touch_motion: Cell<Option<i32>>,
    cursor_container: RefCell<Option<NodeRef>>,
    drag_icon_container: RefCell<Option<NodeRef>>,
    pointer_location: Cell<PointF>,
    in_pointer_motion: Cell<bool>,
    pointer_target: RefCell<Option<PointerTarget>>,
    cursor_hidden_by_touch: Cell<bool>,
    session_gate: RefCell<Option<Rc<dyn SessionGate>>>,
    focused_surface: Cell<Option<SurfaceId>>,
    focus_change: Cell<u64>,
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
                drag: DragController::new(this.clone()),
                pointer_constraints: PointerConstraints::new(),
                shortcuts_inhibition: ShortcutsInhibition::new(),
                selection: SelectionController::new(),
                primary_selection: SelectionController::new(),
                physical_xkb: RefCell::new(physical_xkb),
                client_xkb,
                key_translator: RefCell::new(key_translator),
                delivered,
                key_repeat_settings: Cell::new(KeyRepeatSettings::default()),
                observers: RefCell::default(),
                next_observer: Cell::new(0),
                keyboards: RefCell::default(),
                pointers: RefCell::default(),
                touches: RefCell::default(),
                has_touch: Cell::new(false),
                touch_points: RefCell::default(),
                touch_order: Cell::new(0),
                dispatching_touch_motion: Cell::new(None),
                cursor_container: RefCell::default(),
                drag_icon_container: RefCell::default(),
                pointer_location: Cell::new(PointF::default()),
                in_pointer_motion: Cell::new(false),
                pointer_target: RefCell::default(),
                cursor_hidden_by_touch: Cell::new(false),
                session_gate: RefCell::default(),
                focused_surface: Cell::new(None),
                focus_change: Cell::new(0),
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
        self.drag.shutdown(tree);
        self.primary_selection.set_recipient(None);
        self.primary_selection.set_source(None);
        self.selection.set_recipient(None);
        self.selection.set_source(None);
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
        list.push(ObserverEntry {
            id,
            observer: weak,
            delivered_focus: (self.focused_surface.get(), self.focus_borrowed.get()),
        });
        id
    }
    pub fn remove_observer(&self, id: SeatObserverId) {
        self.observers.borrow_mut().retain(|entry| entry.id != id);
    }
    fn observer_ids(&self) -> Vec<SeatObserverId> {
        self.observers
            .borrow()
            .iter()
            .map(|entry| entry.id)
            .collect()
    }
    fn notify_observers(&self, mut callback: impl FnMut(&dyn SeatObserver)) {
        for id in self.observer_ids() {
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
        self.set_keyboard_layouts_with_options(layouts, active, "")
    }
    pub fn set_keyboard_layouts_with_options(
        &self,
        layouts: &[String],
        active: &str,
        options: &str,
    ) -> bool {
        if !XkbTracker::is_valid_layout_list(layouts)
            || (!active.is_empty() && !layouts.iter().any(|s| s == active))
        {
            return false;
        }
        if self
            .physical_xkb
            .borrow()
            .has_layouts_with_options(layouts, options)
            && self
                .client_xkb
                .borrow()
                .has_layouts_with_options(layouts, options)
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
        let keymap = self
            .physical_xkb
            .borrow()
            .compile_keymaps_with_options(layouts, options);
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
    // The Wayland seat adapter supplies client identity and serials from the
    // events it has actually delivered; these controllers never infer them
    // from a surface's internal ID or raw physical event.
    pub fn selection(&self) -> &Rc<SelectionController> {
        &self.selection
    }
    pub fn primary_selection(&self) -> &Rc<SelectionController> {
        &self.primary_selection
    }
    pub fn drag(&self) -> &Rc<DragController> {
        &self.drag
    }
    pub fn drag_icon_container(&self) -> Option<NodeRef> {
        self.drag_icon_container.borrow().clone()
    }
    pub fn set_drag_icon_container(&self, container: Option<NodeRef>) {
        *self.drag_icon_container.borrow_mut() = container;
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
        let restricted = gate.as_ref().is_some_and(|gate| gate.restricts_input());
        *self.session_gate.borrow_mut() = gate;
        if restricted {
            self.drag.request_cancel();
        }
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
        // An observer can synchronously redirect focus, even back to the
        // same surface. Only the latest transition may notify later observers.
        let change = self
            .focus_change
            .get()
            .checked_add(1)
            .expect("focus change exhausted");
        self.focus_change.set(change);
        self.notify_focus_change(tree, change, surface, borrowed);
        self.shortcuts_inhibition.update(tree, self);
        self.pointer_constraints.update(tree, self);
    }
    fn notify_focus_change(
        &self,
        tree: &mut SurfaceHierarchy,
        change: u64,
        surface: Option<SurfaceId>,
        borrowed: bool,
    ) {
        for id in self.observer_ids() {
            if self.focus_change.get() != change || self.was_shutdown() {
                break;
            }
            // A redirection may skip an intermediate surface for this
            // observer. Report the surface it actually saw leave.
            let recipient = self
                .observers
                .borrow_mut()
                .iter_mut()
                .find(|entry| entry.id == id)
                .and_then(|entry| {
                    let observer = entry.observer.upgrade()?;
                    let next = (surface, borrowed);
                    let last = std::mem::replace(&mut entry.delivered_focus, next);
                    (next != last).then_some((observer, last.0))
                });
            if let Some((observer, lost)) = recipient {
                observer.on_surface_focused(self, tree, surface, lost);
            }
        }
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
        let _modifiers = ScopeGuard::new(|| {
            if self.client_xkb.borrow().modifiers() != before {
                self.notify_keyboard_modifiers();
            }
        });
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
    }
    pub fn tap_keys(&self, timestamp: Timestamp, codes: &[u32]) {
        self.tap_keys_while(timestamp, codes, || true);
    }
    pub(crate) fn tap_keys_while(
        &self,
        timestamp: Timestamp,
        codes: &[u32],
        allowed: impl Fn() -> bool,
    ) {
        let mut pressed = 0;
        for &code in codes {
            if !allowed() {
                break;
            }
            self.deliver_key(timestamp, code, true);
            pressed += 1;
        }
        for &code in codes[..pressed].iter().rev() {
            self.deliver_key(timestamp, code, false);
        }
    }
    pub fn dispatch_key_to_clients(&self, timestamp: Timestamp, code: u32, pressed: bool) {
        if self.was_shutdown() {
            return;
        }
        let focus_change = self.focus_change.get();
        let snapshot = self.keyboards.borrow().clone();
        for key in snapshot {
            // A press belongs to the focus that started delivery. Releases
            // still drain keys already held by a lent keyboard.
            if pressed && self.focus_change.get() != focus_change {
                break;
            }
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
    /// Native key state and source grab interception. Call route_key at
    /// the mutable input boundary so cancellation also detaches scene roles.
    pub fn on_key(&self, timestamp: Timestamp, code: u32, pressed: bool) {
        let suppressed = self.key_suppressed(code);
        if !self.update_key_state(code, pressed) {
            return;
        }
        if self.drag.key(code, pressed) {
            if pressed {
                self.suppress_key(code);
            } else if !suppressed {
                self.dispatch_key(timestamp, code, false);
            }
            self.sync_keyboard_locks();
            return;
        }
        if !suppressed {
            self.dispatch_key(timestamp, code, pressed);
        }
    }
    pub fn route_key(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        code: u32,
        pressed: bool,
    ) {
        self.drag.flush_pending(tree);
        self.on_key(timestamp, code, pressed);
        self.drag.flush_pending(tree);
    }
    pub fn cursor_position(&self) -> PointF {
        self.cursor_position.get()
    }
    pub fn update_cursor_position(&self, tree: &mut SurfaceHierarchy, position: PointF) {
        if self.was_shutdown() {
            return;
        }
        self.cursor_position.set(position);
        self.for_pointers(|p| p.set_cursor_position(tree, position));
        self.finish_pointer_resource_destruction(tree);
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

    pub(super) fn add_touch(&self, touch: &Rc<Touch>) {
        let weak = Rc::downgrade(touch);
        let mut touches = self.touches.borrow_mut();
        touches.retain(|t| t.strong_count() != 0);
        if !touches.iter().any(|t| t.ptr_eq(&weak)) {
            touches.push(weak);
        }
    }
    pub(super) fn remove_touch(&self, touch: &Weak<Touch>) {
        self.touches.borrow_mut().retain(|t| !t.ptr_eq(touch));
    }
    fn for_touches(&self, mut callback: impl FnMut(&Rc<Touch>)) {
        let snapshot = self.touches.borrow().clone();
        for weak in snapshot {
            let live = self.touches.borrow().iter().any(|t| t.ptr_eq(&weak));
            if live {
                if let Some(touch) = weak.upgrade() {
                    callback(&touch);
                }
            }
        }
    }
    pub fn has_touch(&self) -> bool {
        self.has_touch.get()
    }
    pub fn set_has_touch(&self, has_touch: bool) {
        if self.has_touch.replace(has_touch) != has_touch {
            self.notify_observers(|o| o.on_capabilities_changed(self));
        }
    }
    pub fn on_touch_down(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        id: i32,
        root_location: PointF,
    ) {
        self.drag.flush_pending(tree);
        if self.was_shutdown() || self.drag.grabs_input() {
            return;
        }
        let gate = self.session_gate();
        let epoch = match &gate {
            Some(gate) => {
                let Some(epoch) = gate.touch_down_epoch() else {
                    return;
                };
                Some(epoch)
            }
            None => None,
        };
        let root = super::hit_test::input_root_for(Some(tree), gate.as_deref());
        let Some(surface) =
            find_target_surface_in(tree, root.as_ref(), root_location).map(|target| target.surface)
        else {
            return;
        };
        // Down is a grant for each *new* recipient. A synchronous earlier
        // delegate may revoke the seat (and even return it) or change the
        // targeted scene. Preserve already admitted contacts, not permission
        // to deliver this old Down to delegates that have not seen it.
        let admitted = |tree: &SurfaceHierarchy| {
            if self.was_shutdown() {
                return false;
            }
            let current = self.session_gate();
            let same_gate = match (&gate, &current) {
                (None, None) => true,
                (Some(issuer), Some(current)) => {
                    Rc::ptr_eq(issuer, current) && current.touch_down_epoch() == epoch
                }
                _ => false,
            };
            same_gate
                && root == super::hit_test::input_root_for(Some(tree), current.as_deref())
                && find_target_surface_in(tree, root.as_ref(), root_location)
                    .is_some_and(|target| target.surface == surface)
        };
        if !admitted(tree) {
            return;
        }
        let order = self.touch_order.get().wrapping_add(1);
        self.touch_order.set(order);
        self.touch_points.borrow_mut().insert(
            id,
            DeliveredTouch {
                surface,
                location: root_location,
                order,
            },
        );
        self.for_touches(|touch| {
            touch.on_touch_down_while(tree, Some(surface), timestamp, id, root_location, &admitted);
        });
        if !admitted(tree)
            && !self
                .touches
                .borrow()
                .iter()
                .filter_map(Weak::upgrade)
                .any(|touch| touch.tracks(id))
        {
            // No delegate claimed the revoked hit. Remove only this attempt,
            // not an earlier accepted contact or a replacement on the slot.
            self.touch_points.borrow_mut().retain(|&contact, point| {
                contact != id || point.order != order || point.surface != surface
            });
        }
    }
    pub fn on_touch_motion(
        &self,
        tree: &SurfaceHierarchy,
        timestamp: Timestamp,
        id: i32,
        root_location: PointF,
    ) {
        if self.was_shutdown() || (self.drag.grabs_input() && self.drag.touch_id() == Some(id)) {
            return;
        }
        if let Some(point) = self.touch_points.borrow_mut().get_mut(&id) {
            point.location = root_location;
        }
        let previous = self.dispatching_touch_motion.replace(Some(id));
        let _dispatch = ScopeGuard::new(|| self.dispatching_touch_motion.set(previous));
        self.for_touches(|touch| touch.on_touch_motion(tree, timestamp, id, root_location));
    }
    /// Mutable device-dispatch entry for drags. The read-only contact
    /// routing above preserves reentrant touchPointOn queries in delegates.
    pub fn route_touch_motion(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        id: i32,
        root_location: PointF,
    ) {
        self.drag.flush_pending(tree);
        if self.was_shutdown() {
            return;
        }
        if self.drag.grabs_input() && self.drag.touch_id() == Some(id) {
            self.drag.motion(tree, timestamp, root_location);
        } else {
            self.on_touch_motion(tree, timestamp, id, root_location);
        }
        self.drag.flush_pending(tree);
    }
    pub fn on_touch_up(&self, tree: &mut SurfaceHierarchy, timestamp: Timestamp, id: i32) {
        self.drag.flush_pending(tree);
        if self.was_shutdown() {
            return;
        }
        if self.drag.grabs_input() && self.drag.touch_id() == Some(id) {
            self.drag.perform_drop(tree);
            return;
        }
        self.touch_points.borrow_mut().remove(&id);
        self.for_touches(|touch| touch.on_touch_up(tree, timestamp, id));
    }
    pub fn on_touch_cancel(&self, tree: &mut SurfaceHierarchy) {
        self.drag.flush_pending(tree);
        if self.was_shutdown() {
            return;
        }
        if self.drag.grabs_input() && self.drag.touch_id().is_some() {
            self.drag.cancel(tree);
        }
        self.touch_points.borrow_mut().clear();
        self.for_touches(|touch| touch.on_touch_cancel(tree));
    }
    pub fn touch_point_on(
        &self,
        tree: &SurfaceHierarchy,
        root: Option<SurfaceId>,
        contact: Option<i32>,
    ) -> Option<TouchPoint> {
        let root = root?;
        if tree.surface(root).is_none() {
            return None;
        }
        let dispatching = self.dispatching_touch_motion.get();
        let mut newest = None;
        let mut order = 0;
        for (&id, point) in self.touch_points.borrow().iter() {
            if contact.is_some_and(|c| c != id)
                || dispatching.is_some_and(|c| c != id)
                || tree.surface(point.surface).is_none()
            {
                continue;
            }
            let mut ancestor = Some(point.surface);
            while let Some(s) = ancestor {
                if s == root {
                    break;
                }
                ancestor = tree.parent_surface(s);
            }
            if ancestor.is_none() || point.order < order {
                continue;
            }
            newest = Some(TouchPoint {
                id,
                location: point.location,
            });
            order = point.order;
        }
        newest
    }
    /// A single source Touch retired its own contacts. Withdraw only their
    /// exact grants; sibling Wayland Touch resources may still own a contact.
    /// The cancelling owner can still track the ID until safe tree cleanup.
    pub(crate) fn retire_touch_points_for(&self, owner: &Touch, points: &[(i32, SurfaceId)]) {
        let others = self
            .touches
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|touch| !std::ptr::eq(touch.as_ref(), owner))
            .collect::<Vec<_>>();
        let mut delivered = self.touch_points.borrow_mut();
        for &(id, surface) in points {
            if delivered
                .get(&id)
                .is_some_and(|point| point.surface == surface)
                && !others.iter().any(|touch| touch.tracks(id))
            {
                delivered.remove(&id);
            }
        }
    }
    /// An exact compositor-owned native surface mounted late or refused a
    /// touch. After dispatch, no unclaimed old hit may authorize its drag.
    /// Never remove a slot still tracked by any native Touch resource.
    pub(crate) fn retire_unclaimed_touch_points_on(&self, surface: SurfaceId) {
        let live = self
            .touches
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect::<Vec<_>>();
        self.touch_points.borrow_mut().retain(|&id, point| {
            point.surface != surface || live.iter().any(|touch| touch.tracks(id))
        });
    }
    pub fn take_touch_point(&self, tree: &mut SurfaceHierarchy, id: i32) {
        if self.was_shutdown() || !self.touch_points.borrow().contains_key(&id) {
            return;
        }
        self.for_touches(|touch| {
            if touch.tracks(id) {
                touch.on_touch_cancel(tree);
            }
        });
        // A client cancel ends all its contacts; remove any no longer owned.
        let live: Vec<_> = self
            .touches
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        self.touch_points
            .borrow_mut()
            .retain(|&id, _| live.iter().any(|touch| touch.tracks(id)));
    }
    pub fn on_touch_frame(&self) {
        if !self.was_shutdown() {
            self.for_touches(|touch| touch.on_touch_frame());
        }
    }
    pub(super) fn add_pointer(&self, pointer: &Rc<Pointer>) {
        let weak = Rc::downgrade(pointer);
        let mut pointers = self.pointers.borrow_mut();
        pointers.retain(|p| p.strong_count() != 0);
        if !pointers.iter().any(|p| p.ptr_eq(&weak)) {
            pointers.push(weak);
        }
    }
    pub(super) fn remove_pointer(&self, pointer: &Weak<Pointer>) {
        self.pointers.borrow_mut().retain(|p| !p.ptr_eq(pointer));
    }
    fn for_pointers(&self, mut callback: impl FnMut(&Pointer)) {
        let snapshot = self.pointers.borrow().clone();
        for key in snapshot {
            let live = self.pointers.borrow().iter().any(|p| p.ptr_eq(&key));
            if live {
                if let Some(pointer) = key.upgrade() {
                    callback(&pointer);
                }
            }
        }
    }
    pub fn finish_pointer_resource_destruction(&self, tree: &mut SurfaceHierarchy) {
        self.for_pointers(|pointer| {
            if pointer.destruction_requested() {
                pointer.shutdown(tree);
            }
        });
    }
    pub fn pointer_focus(&self) -> Option<SurfaceId> {
        self.pointers
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .find_map(|p| p.focused_surface())
    }
    pub fn cursor_container(&self) -> Option<NodeRef> {
        self.cursor_container.borrow().clone()
    }
    pub fn set_cursor_container(&self, container: Option<NodeRef>) {
        *self.cursor_container.borrow_mut() = container;
    }
    pub fn has_client_cursor(&self) -> bool {
        self.pointers
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .any(|p| p.cursor_surface().is_some())
    }
    pub fn has_client_cursor_request(&self) -> bool {
        self.pointers
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .any(|p| p.has_cursor_request())
    }
    pub fn client_cursor_shape(&self) -> Option<CursorShape> {
        self.pointers
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .find(|p| p.has_cursor_request())
            .and_then(|p| p.cursor_shape())
    }
    pub fn cursor_hidden_by_touch(&self) -> bool {
        self.cursor_hidden_by_touch.get()
    }
    pub fn set_cursor_hidden_by_touch(&self, tree: &mut SurfaceHierarchy, hidden: bool) {
        if self.cursor_hidden_by_touch.replace(hidden) == hidden {
            return;
        }
        if hidden {
            self.clear_pointer_focus(tree);
        }
        self.notify_cursor_changed();
    }
    pub fn clear_pointer_focus(&self, tree: &mut SurfaceHierarchy) {
        if self.was_shutdown() {
            return;
        }
        self.for_pointers(|p| p.clear_focus(tree));
        self.finish_pointer_resource_destruction(tree);
        self.pointer_constraints.update(tree, self);
    }
    pub fn pointer_location(&self) -> PointF {
        self.pointer_location.get()
    }
    pub fn begin_pointer_motion(&self) {
        self.in_pointer_motion.set(true);
        self.pointer_target.borrow_mut().take();
    }
    pub fn end_pointer_motion(&self) {
        self.in_pointer_motion.set(false);
        self.pointer_target.borrow_mut().take();
    }
    pub fn pointer_target_at(
        &self,
        tree: &SurfaceHierarchy,
        root: Option<&NodeRef>,
        location: PointF,
    ) -> Option<TargetSurface> {
        if self.in_pointer_motion.get() {
            if let Some(cached) = self.pointer_target.borrow().as_ref() {
                if cached.root.as_ref() == root
                    && fuzzy_equal(cached.location, location)
                    && cached
                        .target
                        .is_none_or(|t| tree.surface(t.surface).is_some())
                {
                    return cached.target;
                }
            }
        }
        let target = find_target_surface_in(tree, root, location);
        if self.in_pointer_motion.get() {
            *self.pointer_target.borrow_mut() = Some(PointerTarget {
                root: root.cloned(),
                location,
                target,
            });
        }
        target
    }
    pub fn on_pointer_motion(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        location: PointF,
        relative: Option<&RelativeMotion>,
    ) {
        self.drag.flush_pending(tree);
        if self.was_shutdown() {
            return;
        }
        self.pointer_location.set(location);
        if self.drag.grabs_input() {
            if self.drag.touch_id().is_none() {
                self.drag.motion(tree, timestamp, location);
            }
            return;
        }
        self.for_pointers(|p| p.on_pointer_motion(tree, timestamp, location, relative));
        self.finish_pointer_resource_destruction(tree);
        self.pointer_constraints.update(tree, self);
    }
    pub fn on_pointer_button(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        location: PointF,
        button: u32,
        pressed: bool,
    ) {
        self.drag.flush_pending(tree);
        if self.was_shutdown() {
            return;
        }
        self.pointer_location.set(location);
        if pressed {
            self.key_translator.borrow_mut().flush_modifiers(timestamp);
        }
        if self.drag.grabs_input() {
            self.drag.button(tree, timestamp, button, pressed);
            return;
        }
        let changed = button_flag_from_evdev(button);
        if changed == 0 {
            return;
        }
        self.update_pointer_button_state(button, pressed);
        if pressed && self.pointer_grab_surface.get().is_none() {
            // Use the actual input root when restricted so an activation or
            // implicit grab cannot inspect or retain a desktop surface.
            let gate = self.session_gate();
            let root = super::hit_test::input_root_for(Some(tree), gate.as_deref());
            let target = find_target_surface_in(tree, root.as_ref(), location)
                .map(|t| t.surface)
                .filter(|&s| self.allows_focus(Some(s)));
            self.set_pointer_grab_surface(tree, target);
        }
        self.for_pointers(|p| {
            p.on_pointer_button(
                tree,
                timestamp,
                self.pointer_location.get(),
                changed,
                pressed,
            )
        });
        self.finish_pointer_resource_destruction(tree);
        if pressed {
            self.shortcuts_inhibition.on_pointer_pressed(
                tree,
                self,
                self.pointer_grab_surface.get(),
            );
            self.pointer_constraints.on_pointer_pressed(
                tree,
                self,
                self.pointer_grab_surface.get(),
            );
        }
        self.pointer_constraints.update(tree, self);
        self.end_pointer_grab_if_released(tree);
    }
    pub fn release_pointer_button(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        button: u32,
    ) {
        if self.was_shutdown() {
            return;
        }
        let changed = button_flag_from_evdev(button);
        self.update_pointer_button_state(button, false);
        self.for_pointers(|p| p.release_pressed_buttons(timestamp, changed));
        self.finish_pointer_resource_destruction(tree);
        self.end_pointer_grab_if_released(tree);
    }
    pub fn on_pointer_axis(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        location: PointF,
        offset: PointF,
        discrete: bool,
    ) {
        if self.was_shutdown() {
            return;
        }
        self.pointer_location.set(location);
        self.key_translator.borrow_mut().flush_modifiers(timestamp);
        self.for_pointers(|p| {
            p.on_pointer_axis(
                tree,
                timestamp,
                self.pointer_location.get(),
                offset,
                discrete,
            )
        });
        self.finish_pointer_resource_destruction(tree);
        self.pointer_constraints.update(tree, self);
    }
    pub fn on_pointer_axis_stop(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        location: PointF,
    ) {
        if self.was_shutdown() {
            return;
        }
        self.pointer_location.set(location);
        self.for_pointers(|p| p.on_pointer_axis_stop(tree, timestamp, self.pointer_location.get()));
        self.finish_pointer_resource_destruction(tree);
    }
    pub fn on_pointer_gesture_begin(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        location: PointF,
        kind: GestureType,
        fingers: u32,
    ) {
        self.drag.flush_pending(tree);
        if self.was_shutdown() || self.drag.grabs_input() {
            return;
        }
        self.pointer_location.set(location);
        self.for_pointers(|p| {
            p.on_pointer_gesture_begin(tree, timestamp, self.pointer_location.get(), kind, fingers)
        });
        self.finish_pointer_resource_destruction(tree);
    }
    pub fn on_pointer_gesture_update(
        &self,
        timestamp: Timestamp,
        kind: GestureType,
        update: &GestureUpdate,
    ) {
        if self.was_shutdown() {
            return;
        }
        self.for_pointers(|p| p.on_pointer_gesture_update(timestamp, kind, update));
    }
    pub fn on_pointer_gesture_end(&self, timestamp: Timestamp, kind: GestureType, cancelled: bool) {
        if self.was_shutdown() {
            return;
        }
        self.for_pointers(|p| p.on_pointer_gesture_end(timestamp, kind, cancelled));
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
        self.set_focused_surface(tree, None, false);
    }
}
impl PointerConstraintSeat for Seat {
    fn was_shutdown(&self) -> bool {
        self.was_shutdown()
    }
    fn drag_grabs_input(&self) -> bool {
        self.drag.grabs_input()
    }
    fn session_restricts_input(&self) -> bool {
        self.session_gate()
            .is_some_and(|gate| gate.restricts_input())
    }
    fn pointer_focus(&self) -> Option<SurfaceId> {
        self.pointer_focus()
    }
    fn focused_surface(&self) -> Option<SurfaceId> {
        self.focused_surface()
    }
    fn cursor_position(&self) -> PointF {
        self.cursor_position()
    }
}
