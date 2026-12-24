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
}
impl Activation {
    pub fn new(host: &Rc<dyn WindowHost>) -> Self {
        Self {
            host: Rc::downgrade(host),
            active: RefCell::default(),
            observers: RefCell::default(),
            next_id: Cell::new(0),
            updating: Cell::new(false),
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
        if self.updating.get() {
            return;
        }
        let target = window.and_then(|w| self.activatable_for(w));
        if window.is_some() && target.is_none() {
            return;
        }
        self.set_active_window(tree, target);
    }
    pub fn deactivate(&self, tree: &mut SurfaceHierarchy, window: &Window) {
        if self.updating.get() || self.active_window().is_none_or(|w| w.id() != window.id()) {
            return;
        }
        self.set_active_window(tree, self.next_activatable_window(window));
    }
    pub fn on_window_removing(&self, tree: &mut SurfaceHierarchy, window: &Window) {
        if self.active_window().is_some_and(|w| w.id() == window.id()) {
            self.set_active_window(tree, self.next_activatable_window(window));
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
    fn set_active_window(&self, tree: &mut SurfaceHierarchy, target: Option<Rc<Window>>) {
        let old = self.active_window();
        if old.as_ref().map(|w| w.id()) == target.as_ref().map(|w| w.id()) {
            return;
        }
        self.updating.set(true);
        self.notify(tree, |o, t| {
            o.on_window_activating(t, target.as_deref(), old.as_deref())
        });
        let lost = self.active_window();
        // A synchronous observer may retire a window, so never resurrect it.
        let target = target.filter(|w| !w.is_retired());
        self.active
            .replace(target.as_ref().map(Rc::downgrade).unwrap_or_default());
        if let Some(lost) = &lost {
            lost.set_active_internal(tree, false);
        }
        if let Some(active) = self.active_window() {
            active.set_active_internal(tree, true);
            if let Some(host) = self.host.upgrade() {
                host.raise_window(tree, &active);
            }
        }
        self.updating.set(false);
        self.notify(tree, |o, t| {
            let active = self.active_window();
            o.on_window_activated(t, active.as_deref(), lost.as_deref());
        });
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
