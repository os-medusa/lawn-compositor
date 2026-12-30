// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/keyboard.cc, keyboard.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    keyboard_delegate::{KeyboardDelegate, PressedKeys},
    seat::Seat,
    seat_observer::{SeatObserver, SeatObserverId},
    types::{KeyState, Timestamp},
};
use crate::compositor::{
    sub_surface::{SurfaceHierarchy, SurfaceId},
    surface_observer::{ObserverId, SurfaceObserver},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    rc::{Rc, Weak},
};

pub struct Keyboard {
    this: Weak<Keyboard>,
    delegate: Rc<dyn KeyboardDelegate>,
    seat: Weak<Seat>,
    seat_observer: Cell<Option<SeatObserverId>>,
    focus: Cell<Option<SurfaceId>>,
    surface_observer: Cell<Option<ObserverId>>,
    lent: Cell<bool>,
    borrowed_keys: RefCell<BTreeSet<u32>>,
    pressed_keys: RefCell<PressedKeys>,
    retired: Cell<bool>,
}
impl Keyboard {
    pub fn new(
        tree: &mut SurfaceHierarchy,
        seat: &Rc<Seat>,
        delegate: Rc<dyn KeyboardDelegate>,
    ) -> Rc<Self> {
        let keyboard = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            delegate,
            seat: Rc::downgrade(seat),
            seat_observer: Cell::new(None),
            focus: Cell::new(None),
            surface_observer: Cell::new(None),
            lent: Cell::new(false),
            borrowed_keys: RefCell::default(),
            pressed_keys: RefCell::default(),
            retired: Cell::new(false),
        });
        let erased: Rc<dyn SeatObserver> = keyboard.clone();
        keyboard.seat_observer.set(Some(seat.add_observer(&erased)));
        seat.add_keyboard(&keyboard);
        let keymap = seat.client_xkb_tracker().keymap();
        keyboard.delegate.on_keyboard_layout_updated(&keymap);
        keyboard.on_key_repeat_settings_changed(seat);
        keyboard.on_surface_focused(seat, tree, seat.focused_surface(), None);
        keyboard
    }
    pub fn delegate(&self) -> &Rc<dyn KeyboardDelegate> {
        &self.delegate
    }
    pub fn focused_surface(&self) -> Option<SurfaceId> {
        self.focus.get()
    }
    fn set_focus(&self, seat: &Seat, tree: &mut SurfaceHierarchy, target: Option<SurfaceId>) {
        self.lent.set(false);
        self.borrowed_keys.borrow_mut().clear();
        if let Some(old) = self.focus.take() {
            self.delegate.on_keyboard_leave(old);
            if let Some(id) = self.surface_observer.take() {
                tree.remove_surface_observer(old, id);
            }
        }
        if self.retired.get() {
            return;
        }
        if let Some(surface) = target.filter(|&id| tree.surface(id).is_some()) {
            let pressed = seat.client_pressed_keys();
            *self.pressed_keys.borrow_mut() = pressed.clone();
            let mods = seat.client_xkb_tracker().modifiers();
            self.delegate.on_keyboard_modifiers(mods);
            self.delegate.on_keyboard_enter(surface, &pressed);
            if self.retired.get() {
                return;
            }
            let Some(this) = self.this.upgrade() else {
                return;
            };
            let erased: Rc<dyn SurfaceObserver> = this;
            if let Some(id) = tree.add_surface_observer(surface, &erased) {
                self.focus.set(Some(surface));
                self.surface_observer.set(Some(id));
            }
        }
    }
    pub fn on_key(&self, timestamp: Timestamp, evdev_code: u32, pressed: bool) {
        if self.retired.get()
            || self.focus.get().is_none()
            || self.seat.upgrade().is_none_or(|seat| seat.was_shutdown())
        {
            return;
        }
        if pressed {
            if self.borrowed_keys.borrow().contains(&evdev_code)
                || self.lent.get()
                || self.pressed_keys.borrow().contains_key(&evdev_code)
            {
                return;
            }
            // A delegate may change focus before returning. The new enter
            // snapshot, not this old press, must then own the held-key state.
            self.pressed_keys
                .borrow_mut()
                .insert(evdev_code, KeyState { code: evdev_code });
            self.delegate.on_keyboard_key(timestamp, evdev_code, true);
        } else {
            if self.borrowed_keys.borrow_mut().remove(&evdev_code) {
                return;
            }
            let entry = self.pressed_keys.borrow_mut().remove(&evdev_code);
            if let Some(entry) = entry {
                self.delegate.on_keyboard_key(timestamp, entry.code, false);
            }
        }
    }
    pub fn shutdown(&self, tree: &mut SurfaceHierarchy) {
        if self.retired.replace(true) {
            return;
        }
        if let (Some(surface), Some(id)) = (self.focus.take(), self.surface_observer.take()) {
            tree.remove_surface_observer(surface, id);
        }
        if let Some(seat) = self.seat.upgrade() {
            seat.remove_keyboard(&self.this);
            if let Some(id) = self.seat_observer.take() {
                seat.remove_observer(id);
            }
        }
    }
}
impl SeatObserver for Keyboard {
    fn on_surface_focused(
        &self,
        seat: &Seat,
        tree: &mut SurfaceHierarchy,
        gained: Option<SurfaceId>,
        _: Option<SurfaceId>,
    ) {
        if self.retired.get() {
            return;
        }
        let target = gained.filter(|&surface| {
            self.delegate
                .can_accept_keyboard_events_for_surface(surface)
        });
        if target.is_none() && self.focus.get().is_some() && seat.focus_is_borrowed() {
            self.lent.set(true);
            return;
        }
        if target != self.focus.get() {
            self.set_focus(seat, tree, target);
        } else if self.lent.replace(false) {
            for code in seat.client_pressed_keys().keys() {
                if !self.pressed_keys.borrow().contains_key(code) {
                    self.borrowed_keys.borrow_mut().insert(*code);
                }
            }
        }
    }
    fn on_keyboard_modifier_updated(&self, seat: &Seat) {
        if self.focus.get().is_some() && !self.retired.get() {
            let modifiers = seat.client_xkb_tracker().modifiers();
            self.delegate.on_keyboard_modifiers(modifiers);
        }
    }
    fn on_keyboard_layout_updated(&self, seat: &Seat) {
        if self.retired.get() {
            return;
        }
        let keymap = seat.client_xkb_tracker().keymap();
        self.delegate.on_keyboard_layout_updated(&keymap);
        self.on_keyboard_modifier_updated(seat);
    }
    fn on_key_repeat_settings_changed(&self, seat: &Seat) {
        if !self.retired.get() {
            self.delegate
                .on_key_repeat_settings_changed(seat.key_repeat_settings());
        }
    }
}
impl SurfaceObserver for Keyboard {
    fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, surface: SurfaceId) {
        if self.focus.get() != Some(surface) {
            return;
        }
        self.delegate.on_keyboard_leave(surface);
        self.focus.set(None);
        self.surface_observer.set(None);
        self.lent.set(false);
    }
}
impl Drop for Keyboard {
    fn drop(&mut self) {
        if self.retired.replace(true) {
            return;
        }
        if let Some(seat) = self.seat.upgrade() {
            seat.remove_keyboard(&self.this);
            if let Some(id) = self.seat_observer.take() {
                seat.remove_observer(id);
            }
        }
    }
}
