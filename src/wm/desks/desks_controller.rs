// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: ash/wm/desks/desks_controller.cc and desks_util.cc
// Revision: 8abbac30b9cf2fe976422c58c000c94685648b65
//! Cutefish controller policy, including its synchronous no-screenshot path.
use super::desk::Desk;
use crate::{
    compositor::sub_surface::SurfaceHierarchy as Tree,
    wm::{
        activation::ActivationObserver,
        stacking::{StackingLayer, layer_for},
        types::WindowRole,
        window::{Window, WindowHost, WindowObserverId},
        window_manager::WindowManager,
        window_observer::WindowObserver,
    },
};
use lawn_toolkit::base::{auto_reset::ScopeGuard, strings::trimmed};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::{Rc, Weak},
};
pub const MAX_DESKS: usize = 8;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DesksCreationRemovalSource {
    Keyboard,
    Api,
    DesksRestore,
    Button,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DesksSwitchSource {
    NewDeskShortcut,
    DeskSwitchShortcut,
    WindowActivated,
    DeskSwitchTouchpad,
    IndexedDeskSwitchShortcut,
    ApiSwitch,
    DeskRestored,
    MiniViewButton,
}
pub trait DesksObserver {
    fn on_desk_added(&self, _: &Desk) {}
    fn on_desk_removed(&self, _: &Desk) {}
    fn on_desk_reordered(&self, _: i32, _: i32) {}
    fn on_desk_activation_changed(&self, _: &Desk, _: &Desk) {}
    fn on_desk_name_changed(&self, _: &Desk) {}
    fn on_desk_switch_animation_launching(&self) {}
    fn on_desk_switch_animation_finished(&self) {}
    fn on_chosen_desk_changed(&self) {}
    fn on_window_desk_changed(&self, _: &Window) {}
}
pub struct DesksController {
    pub(super) this: Weak<Self>,
    pub(super) manager: Weak<WindowManager>,
    desks: RefCell<Vec<Rc<Desk>>>,
    active: RefCell<Rc<Desk>>,
    to_activate: RefCell<Option<Rc<Desk>>>,
    window_desks: RefCell<HashMap<u64, Rc<Desk>>>,
    pinned: RefCell<HashSet<u64>>,
    modifying: Cell<bool>,
    pub(super) anim: super::desk_animation::AnimationState,
    window_observers: RefCell<HashMap<u64, WindowObserverId>>,
    observers: RefCell<Vec<Weak<dyn DesksObserver>>>,
}
impl DesksController {
    pub(crate) fn new(m: &Rc<WindowManager>) -> Rc<Self> {
        let c = Rc::new_cyclic(|s| {
            let d = Desk::new(s.clone());
            d.active.set(true);
            Self {
                this: s.clone(),
                manager: Rc::downgrade(m),
                desks: RefCell::new(vec![d.clone()]),
                active: RefCell::new(d),
                to_activate: Default::default(),
                window_desks: Default::default(),
                pinned: Default::default(),
                modifying: Cell::new(false),
                anim: Default::default(),
                window_observers: Default::default(),
                observers: Default::default(),
            }
        });
        let observer: Rc<dyn ActivationObserver> = c.clone();
        m.activation().add_observer(&observer);
        c
    }
    pub fn add_observer(&self, o: &Rc<dyn DesksObserver>) {
        let w = Rc::downgrade(o);
        let mut obs = self.observers.borrow_mut();
        obs.retain(|r| r.strong_count() > 0);
        if !obs.iter().any(|r| r.ptr_eq(&w)) {
            obs.push(w);
        }
    }
    pub fn remove_observer(&self, o: &Rc<dyn DesksObserver>) {
        let w = Rc::downgrade(o);
        self.observers.borrow_mut().retain(|r| !r.ptr_eq(&w));
    }
    pub(super) fn notify(&self, mut f: impl FnMut(&dyn DesksObserver)) {
        let observers = self.observers.borrow().clone();
        for w in observers {
            if self.observers.borrow().iter().any(|r| r.ptr_eq(&w)) {
                if let Some(o) = w.upgrade() {
                    f(o.as_ref());
                }
            }
        }
    }
    pub fn desks(&self) -> Vec<Rc<Desk>> {
        self.desks.borrow().clone()
    }
    pub fn active_desk(&self) -> Rc<Desk> {
        self.active.borrow().clone()
    }
    pub fn active_desk_index(&self) -> i32 {
        self.desk_index(&self.active_desk())
    }
    pub fn desk_index(&self, d: &Desk) -> i32 {
        self.desks
            .borrow()
            .iter()
            .position(|x| x.id() == d.id())
            .map_or(-1, |i| i as i32)
    }
    pub fn desk_at(&self, i: i32) -> Option<Rc<Desk>> {
        self.desks.borrow().get(usize::try_from(i).ok()?).cloned()
    }
    pub fn desk_by_id(&self, id: u32) -> Option<Rc<Desk>> {
        self.desks.borrow().iter().find(|x| x.id() == id).cloned()
    }
    pub fn target_active_desk(&self) -> Rc<Desk> {
        if let Some(d) = self
            .animation()
            .and_then(|a| self.desk_at(a.ending_desk_index()))
        {
            return d;
        }
        self.to_activate
            .borrow()
            .clone()
            .unwrap_or_else(|| self.active_desk())
    }
    pub fn chosen_desk(&self) -> Rc<Desk> {
        self.animation()
            .and_then(|a| self.desk_at(a.chosen_desk_index()))
            .unwrap_or_else(|| self.active_desk())
    }
    pub fn next_desk(&self) -> Option<Rc<Desk>> {
        self.desk_at(self.desk_index(&self.target_active_desk()) + 1)
    }
    pub fn previous_desk(&self) -> Option<Rc<Desk>> {
        self.desk_at(self.desk_index(&self.target_active_desk()) - 1)
    }
    pub fn can_create_desks(&self) -> bool {
        self.desks.borrow().len() < MAX_DESKS
    }
    pub fn can_remove_desks(&self) -> bool {
        self.desks.borrow().len() > 1
    }
    pub fn are_desks_being_modified(&self) -> bool {
        self.modifying.get() || self.animation().is_some()
    }
    fn modifying(&self) -> impl Drop + '_ {
        let old = self.modifying.replace(true);
        ScopeGuard::new(move || self.modifying.set(old))
    }
    pub fn new_desk(&self, _: DesksCreationRemovalSource, name: &str) -> Option<Rc<Desk>> {
        if !self.can_create_desks() {
            return None;
        }
        let _guard = self.modifying();
        let d = Desk::new(self.this.clone());
        self.desks.borrow_mut().push(d.clone());
        self.notify(|o| o.on_desk_added(&d));
        if !name.is_empty() {
            d.set_name(name, true)
        }
        Some(d)
    }
    pub fn set_desk_name(&self, d: &Desk, name: &str) {
        if self.desk_index(d) >= 0 {
            d.set_name(trimmed(name), true);
        }
    }
    pub fn reorder_desk(&self, from: i32, to: i32) {
        if self.animation().is_some()
            || from == to
            || self.desk_at(from).is_none()
            || self.desk_at(to).is_none()
        {
            return;
        }
        let d = self.desks.borrow_mut().remove(from as usize);
        self.desks.borrow_mut().insert(to as usize, d);
        self.notify(|o| o.on_desk_reordered(from, to));
    }
    pub fn activate_desk(&self, t: &mut Tree, d: &Rc<Desk>, src: DesksSwitchSource) {
        if self.desk_index(d) < 0 || self.animation().is_some() || d.is_active() {
            return;
        }
        if src == DesksSwitchSource::DeskRestored {
            self.activate_internal(t, d, true);
            return;
        }
        self.launch_activation(t, self.desk_index(d), src);
    }
    pub fn activate_adjacent_desk(
        &self,
        t: &mut Tree,
        left: bool,
        source: DesksSwitchSource,
    ) -> bool {
        if !self
            .manager
            .upgrade()
            .is_some_and(|m| m.allows_activation())
        {
            return false;
        }
        if self.replace_or_finish(t, left, source) {
            return true;
        }
        if let Some(d) = if left {
            self.previous_desk()
        } else {
            self.next_desk()
        } {
            self.activate_desk(t, &d, source);
        } else {
            self.perform_hit_the_wall_animation_in_tree(t, left);
        }
        true
    }
    pub(super) fn activate_internal(&self, t: &mut Tree, d: &Rc<Desk>, update: bool) {
        let old = self.active_desk();
        if old.id() == d.id() {
            return;
        }
        let Some(m) = self.manager.upgrade() else {
            return;
        };
        let _g = self.modifying();
        let prev = self.to_activate.replace(Some(d.clone()));
        let _reset = ScopeGuard::new(|| {
            self.to_activate.replace(prev);
        });
        m.dismiss_popup_grabs(t);
        if let Some(w) = m
            .event_handler()
            .dragged_window()
            .and_then(|w| self.transient_root(&w))
            .filter(|w| {
                self.window_desks
                    .borrow()
                    .get(&w.id())
                    .is_some_and(|a| a.id() == old.id())
            })
        {
            self.assign_window(t, &w, Some(d));
        }
        self.active.replace(d.clone());
        d.activate(t, update);
        old.deactivate(t, update);
        self.notify(|o| o.on_desk_activation_changed(d, &old));
    }
    pub fn remove_desk(&self, t: &mut Tree, d: &Rc<Desk>, src: DesksCreationRemovalSource) {
        if !self.can_remove_desks() || self.desk_index(d) < 0 {
            return;
        }
        if let Some(a) = self.animation() {
            a.finish_now(t);
            if !self.can_remove_desks() || self.desk_index(d) < 0 {
                return;
            }
        }
        if d.is_active()
            && src != DesksCreationRemovalSource::DesksRestore
            && !self
                .manager
                .upgrade()
                .is_some_and(|m| m.overview().is_active())
        {
            self.launch_removal(t, self.desk_index(d));
        } else {
            self.remove_internal(t, d, false);
        }
    }
    pub(super) fn remove_internal(&self, t: &mut Tree, d: &Rc<Desk>, switched: bool) {
        let index = self.desk_index(d);
        if index < 0 || !self.can_remove_desks() {
            return;
        }
        let _g = self.modifying();
        self.desks.borrow_mut().remove(index as usize);
        let target = if d.is_active() || switched {
            let dest = self.desk_at((index - 1).max(0)).unwrap();
            if !switched {
                self.activate_internal(t, &dest, true);
            }
            dest
        } else {
            self.active_desk()
        };
        d.move_windows_to_desk(t, &target);
        self.window_desks
            .borrow_mut()
            .retain(|_, v| v.id() != d.id());
        self.update_all_visibility(t);
        self.notify(|o| o.on_desk_removed(d));
    }
    pub(super) fn transient_root(&self, w: &Window) -> Option<Rc<Window>> {
        let m = self.manager.upgrade()?;
        let mut r = w.reference().upgrade()?;
        while let Some(p) = r.transient_parent().filter(|p| m.has_window(p)) {
            r = p;
        }
        Some(r)
    }
    pub fn desk_of(&self, w: &Window) -> Option<Rc<Desk>> {
        self.window_desks
            .borrow()
            .get(&self.transient_root(w)?.id())
            .cloned()
    }
    pub fn belongs_to_active_desk(&self, w: &Window) -> bool {
        self.desk_of(w)
            .is_some_and(|d| d.id() == self.active_desk().id())
    }
    pub fn is_visible_on_all_desks(&self, w: &Window) -> bool {
        self.transient_root(w)
            .is_some_and(|r| self.pinned.borrow().contains(&r.id()))
    }
    fn is_desk_window(w: &Window) -> bool {
        w.role() == WindowRole::Normal
            && !w.is_popup()
            && layer_for(Some(w)) == StackingLayer::Normal
    }
    pub fn set_visible_on_all_desks(&self, t: &mut Tree, w: &Window, visible: bool) {
        let Some(root) = self.transient_root(w) else {
            return;
        };
        if self.is_visible_on_all_desks(&root) == visible {
            return;
        }
        if visible {
            if self.desk_of(&root).is_none() {
                return;
            }
            self.pinned.borrow_mut().insert(root.id());
            self.assign_window(t, &root, None);
        } else {
            self.pinned.borrow_mut().remove(&root.id());
            if Self::is_desk_window(&root) {
                self.assign_window(t, &root, Some(&self.active_desk()));
            }
        }
    }
    pub fn move_window_from_active_desk_to(
        &self,
        t: &mut Tree,
        w: &Window,
        target: &Rc<Desk>,
    ) -> bool {
        self.move_from(t, w, &self.active_desk(), target)
    }
    fn move_from(&self, t: &mut Tree, w: &Window, source: &Rc<Desk>, target: &Rc<Desk>) -> bool {
        if self.desk_index(target) < 0 || source.id() == target.id() {
            return false;
        }
        let Some(root) = self.transient_root(w).filter(|r| source.contains(r)) else {
            return false;
        };
        let _g = self.modifying();
        source.move_window_to_desk(t, &root, target);
        true
    }
    pub fn send_to_desk_at_index(&self, t: &mut Tree, w: &Window, i: i32) {
        let Some(target) = self.desk_at(i) else {
            return;
        };
        if self.is_visible_on_all_desks(w) {
            self.set_visible_on_all_desks(t, w, false);
        }
        if target.id() == self.active_desk().id() {
            return;
        }
        if self.belongs_to_active_desk(w) {
            self.perform_window_move(t, w, i < self.active_desk_index());
        }
        if let Some(source) = self.desk_of(w) {
            self.move_from(t, w, &source, &target);
        }
    }
    pub(crate) fn on_window_added(&self, t: &mut Tree, w: &Window) {
        if let Some(c) = self.this.upgrade() {
            let o: Rc<dyn WindowObserver> = c;
            self.window_observers
                .borrow_mut()
                .insert(w.id(), w.add_observer(&o));
        }
        self.update_window(t, w);
    }
    pub(crate) fn on_window_removing(&self, t: &mut Tree, w: &Window) {
        if let Some(o) = self.window_observers.borrow_mut().remove(&w.id()) {
            w.remove_observer(o);
        }
        let Some(m) = self.manager.upgrade() else {
            return;
        };
        let d = self.desk_of(w);
        let all = self.is_visible_on_all_desks(w);
        for c in w.transient_children() {
            if m.has_window(&c) && Self::is_desk_window(&c) {
                if all {
                    self.pinned.borrow_mut().insert(c.id());
                } else if let Some(d) = &d {
                    self.assign_window(t, &c, Some(d));
                }
            }
        }
        self.pinned.borrow_mut().remove(&w.id());
        if let Some(d) = self.window_desks.borrow_mut().remove(&w.id()) {
            d.remove_window(w);
        }
    }
    pub(crate) fn update_window(&self, t: &mut Tree, w: &Window) {
        if !self.manager.upgrade().is_some_and(|m| m.has_window(w)) {
            return;
        }
        let Some(root) = self.transient_root(w) else {
            return;
        };
        if w.id() != root.id() {
            if let Some(d) = self.window_desks.borrow_mut().remove(&w.id()) {
                d.remove_window(w);
            }
            self.pinned.borrow_mut().remove(&w.id());
        } else if !Self::is_desk_window(w) {
            self.pinned.borrow_mut().remove(&w.id());
            if self.window_desks.borrow().contains_key(&w.id()) {
                self.assign_window(t, w, None);
            }
        } else if !self.window_desks.borrow().contains_key(&w.id())
            && !self.pinned.borrow().contains(&w.id())
        {
            let desk = self
                .to_activate
                .borrow()
                .clone()
                .unwrap_or_else(|| self.active_desk());
            self.assign_window(t, w, Some(&desk));
            return;
        }
        self.update_visibility(t, w);
    }
    pub(super) fn assign_window(&self, t: &mut Tree, w: &Window, d: Option<&Rc<Desk>>) {
        let prev = self.window_desks.borrow().get(&w.id()).cloned();
        if prev.as_ref().map(|v| v.id()) == d.map(|v| v.id()) {
            return;
        }
        if let Some(prev) = prev {
            prev.remove_window(w);
            self.window_desks.borrow_mut().remove(&w.id());
        }
        if let Some(d) = d {
            d.add_window(w);
            self.window_desks.borrow_mut().insert(w.id(), d.clone());
        }
        self.update_visibility(t, w);
        self.notify(|o| o.on_window_desk_changed(w));
    }
    fn update_visibility(&self, t: &mut Tree, w: &Window) {
        w.set_desk_hidden(t, self.desk_of(w).is_some_and(|d| !d.is_active()));
        if let Some(m) = self.manager.upgrade() {
            for c in w.transient_children() {
                if m.has_window(&c) {
                    self.update_visibility(t, &c);
                }
            }
        }
    }
    pub(super) fn update_all_visibility(&self, t: &mut Tree) {
        if let Some(m) = self.manager.upgrade() {
            for w in m.windows() {
                if m.has_window(&w) {
                    w.set_desk_hidden(t, self.desk_of(&w).is_some_and(|d| !d.is_active()));
                }
            }
        }
    }
}
impl WindowObserver for DesksController {
    fn on_window_transient_parent_changed(&self, t: &mut Tree, w: &Window, _: Option<&Window>) {
        self.update_window(t, w);
    }
}
impl ActivationObserver for DesksController {
    fn on_window_activating(&self, t: &mut Tree, gaining: Option<&Window>, _: Option<&Window>) {
        if self.modifying.get() {
            return;
        }
        if let Some(d) = gaining
            .and_then(|w| self.desk_of(w))
            .filter(|d| !d.is_active())
        {
            if let Some(a) = self.animation() {
                a.finish_now(t);
            }
            self.activate_desk(t, &d, DesksSwitchSource::WindowActivated);
        }
    }
    fn on_window_activated(&self, _: &mut Tree, _: Option<&Window>, _: Option<&Window>) {}
}
