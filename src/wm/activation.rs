// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/wm/core/focus_controller.* and base_focus_rules.*
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    types::{FocusPolicy, WindowRole},
    window::{Window, WindowHost},
    window_modality_controller::modal_transient,
};
use crate::compositor::sub_surface::SurfaceHierarchy;
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

pub trait ActivationObserver {
    fn on_window_activating(
        &self,
        _: &mut SurfaceHierarchy,
        _: Option<&Window>,
        _: Option<&Window>,
    ) {
    }
    fn on_window_activated(
        &self,
        tree: &mut SurfaceHierarchy,
        gained: Option<&Window>,
        lost: Option<&Window>,
    );
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ActivationObserverId(u64);
struct Observer {
    id: ActivationObserverId,
    observer: Weak<dyn ActivationObserver>,
}
pub struct Activation {
    host: Weak<dyn WindowHost>,
    active: RefCell<Weak<Window>>,
    observers: RefCell<Vec<Observer>>,
    next_id: Cell<u64>,
    updating: Cell<bool>,
    // Distinguishes this change from a newer activation initiated by a
    // post-change observer, even if it selected the same window again.
    change: Cell<u64>,
}
impl Activation {
    pub fn new(host: &Rc<dyn WindowHost>) -> Self {
        Self {
            host: Rc::downgrade(host),
            active: RefCell::default(),
            observers: RefCell::default(),
            next_id: Cell::new(0),
            updating: Cell::new(false),
            change: Cell::new(0),
        }
    }
    pub fn active_window(&self) -> Option<Rc<Window>> {
        self.active.borrow().upgrade()
    }
    pub fn can_activate(&self, window: Option<&Window>) -> bool {
        let Some(window) = window else {
            return true;
        };
        if !self.host.upgrade().is_some_and(|h| h.allows_activation()) || window.is_retired() {
            return false;
        }
        if window.is_popup() || window.focus_policy() == FocusPolicy::NoFocus {
            return false;
        }
        if matches!(
            window.role(),
            WindowRole::Osd | WindowRole::Capture | WindowRole::Picker
        ) || window.is_drag_preview()
        {
            return false;
        }
        if !window.target_visibility() || window.state().is_minimized() {
            return false;
        }
        modal_transient(window).is_none()
    }
    pub fn activatable_for(&self, window: &Window) -> Option<Rc<Window>> {
        if self.can_activate(Some(window)) {
            return window.reference().upgrade();
        }
        if let Some(modal) = modal_transient(window) {
            return self.activatable_for(&modal);
        }
        if let Some(parent) = window.transient_parent() {
            // The original upstream's returning the window here would bypass a locked session.
            if modal_transient(&parent).is_some_and(|w| w.id() == window.id()) {
                return None;
            }
            return self.activatable_for(&parent);
        }
        None
    }
    pub fn activate(&self, tree: &mut SurfaceHierarchy, window: Option<&Window>) {
        self.activate_while(tree, window, &|| true);
    }
    pub(crate) fn activate_while(
        &self,
        tree: &mut SurfaceHierarchy,
        window: Option<&Window>,
        admitted: &dyn Fn() -> bool,
    ) {
        if self.updating.get() {
            return;
        }
        let target = window.and_then(|w| self.activatable_for(w));
        if window.is_some() && target.is_none() {
            return;
        }
        self.set_active_window(tree, target, admitted);
    }
    pub fn deactivate(&self, tree: &mut SurfaceHierarchy, window: &Window) {
        if self.updating.get() || self.active_window().is_none_or(|w| w.id() != window.id()) {
            return;
        }
        self.set_active_window(tree, self.next_activatable_window(window), &|| true);
    }
    pub fn on_window_removing(&self, tree: &mut SurfaceHierarchy, window: &Window) {
        if self.active_window().is_some_and(|w| w.id() == window.id()) {
            self.set_active_window(tree, self.next_activatable_window(window), &|| true);
        }
    }
    fn next_activatable_window(&self, ignore: &Window) -> Option<Rc<Window>> {
        self.host
            .upgrade()?
            .windows()
            .into_iter()
            .rev()
            .find(|w| w.id() != ignore.id() && w.is_visible() && self.can_activate(Some(w)))
    }
    fn selected_target_is_live(&self, w: &Window) -> bool {
        self.host.upgrade().is_some_and(|h| h.has_window(w)) && self.can_activate(Some(w))
    }
    fn set_active_window(
        &self,
        tree: &mut SurfaceHierarchy,
        target: Option<Rc<Window>>,
        admission: &dyn Fn() -> bool,
    ) {
        // Keep the effective target selected by activatable_for(); checking
        // it again is not permission to redirect an already admitted request.
        // Clearing focus (including trusted teardown) never needs a grant.
        let admitted = || {
            target
                .as_deref()
                .is_none_or(|w| admission() && self.selected_target_is_live(w))
        };
        let old = self.active_window();
        if !admitted() {
            if old.is_some_and(|w| !self.selected_target_is_live(&w)) {
                self.activate(tree, None);
            }
            return;
        }
        if old.as_ref().map(|w| w.id()) == target.as_ref().map(|w| w.id()) {
            return;
        }
        let before = self.change.get();
        self.updating.set(true);
        self.notify(tree, |o, t| {
            if self.change.get() == before && admitted() {
                o.on_window_activating(t, target.as_deref(), old.as_deref());
            }
        });
        // Pre-change observers may withdraw authority, remove the chosen
        // window or alter visibility/modal/focus policy. Keep the previous
        // valid selection; on_window_removing may have changed it already.
        if self.change.get() != before || !admitted() {
            self.updating.set(false);
            if self.change.get() == before
                && self
                    .active_window()
                    .is_some_and(|w| !self.selected_target_is_live(&w))
            {
                self.activate(tree, None);
            }
            return;
        }
        let change = before.checked_add(1).expect("activation change exhausted");
        self.change.set(change);
        let still_current = || self.change.get() == change && admitted();
        let lost = self.active_window();
        self.active
            .replace(target.as_ref().map(Rc::downgrade).unwrap_or_default());
        if let Some(lost) = &lost {
            lost.set_active_internal(tree, false);
        }
        if let Some(active) = self.active_window().filter(|_| still_current()) {
            active.set_active_internal(tree, true);
            if still_current()
                && let Some(host) = self.host.upgrade()
            {
                host.raise_window(tree, &active);
            }
        }
        self.updating.set(false);
        self.notify(tree, |o, t| {
            if still_current() {
                let active = self.active_window();
                o.on_window_activated(t, active.as_deref(), lost.as_deref());
            }
        });
        // A post-commit handoff can interrupt raising or keyboard focus.
        // Reconcile the partially published gain to no active window; never
        // cancel a newer change or implicitly reactivate the old window.
        if self.change.get() == change && !admitted() && self.active_window().is_some() {
            self.activate(tree, None);
        }
    }
    pub fn add_observer(&self, observer: &Rc<dyn ActivationObserver>) -> ActivationObserverId {
        let weak = Rc::downgrade(observer);
        let mut observers = self.observers.borrow_mut();
        observers.retain(|e| e.observer.strong_count() != 0);
        if let Some(entry) = observers.iter().find(|e| e.observer.ptr_eq(&weak)) {
            return entry.id;
        }
        let id = ActivationObserverId(
            self.next_id
                .get()
                .checked_add(1)
                .expect("activation observer identity exhausted"),
        );
        self.next_id.set(id.0);
        observers.push(Observer { id, observer: weak });
        id
    }
    pub fn remove_observer(&self, id: ActivationObserverId) {
        self.observers.borrow_mut().retain(|e| e.id != id);
    }
    fn notify(
        &self,
        tree: &mut SurfaceHierarchy,
        mut f: impl FnMut(&dyn ActivationObserver, &mut SurfaceHierarchy),
    ) {
        let snapshot: Vec<_> = self.observers.borrow().iter().map(|e| e.id).collect();
        for id in snapshot {
            let observer = self
                .observers
                .borrow()
                .iter()
                .find(|e| e.id == id)
                .and_then(|e| e.observer.upgrade());
            if let Some(observer) = observer {
                f(observer.as_ref(), tree);
            }
        }
    }
}
