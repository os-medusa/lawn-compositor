// Copyright 2013 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/wm/mru_window_tracker.cc
// Revision: 8abbac30b9cf2fe976422c58c000c94685648b65
use super::{
    activation::{Activation, ActivationObserver, ActivationObserverId},
    types::FocusPolicy,
    window::{Window, WindowHost},
};
use crate::compositor::sub_surface::SurfaceHierarchy;
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

pub fn can_include_window_in_mru_list(tree: &SurfaceHierarchy, window: &Window) -> bool {
    !window.is_retired()
        && !window.skip_taskbar(tree)
        && window.focus_policy() != FocusPolicy::NoFocus
        && window.transient_parent().is_none()
        && (window.target_visibility() || window.state().is_minimized() || window.is_hidden())
}
pub struct MruWindowTracker {
    host: Weak<dyn WindowHost>,
    activation: Weak<Activation>,
    observer: Cell<Option<ActivationObserverId>>,
    windows: RefCell<Vec<Weak<Window>>>,
}
impl MruWindowTracker {
    pub fn new(host: &Rc<dyn WindowHost>, activation: &Rc<Activation>) -> Rc<Self> {
        let tracker = Rc::new(Self {
            host: Rc::downgrade(host),
            activation: Rc::downgrade(activation),
            observer: Cell::new(None),
            windows: RefCell::default(),
        });
        let observer: Rc<dyn ActivationObserver> = tracker.clone();
        tracker
            .observer
            .set(Some(activation.add_observer(&observer)));
        tracker
    }
    pub fn build_mru_window_list(&self, tree: &SurfaceHierarchy) -> Vec<Rc<Window>> {
        let mut windows: Vec<_> = self
            .windows
            .borrow()
            .iter()
            .rev()
            .filter_map(Weak::upgrade)
            .filter(|w| can_include_window_in_mru_list(tree, w))
            .collect();
        if let Some(host) = self.host.upgrade() {
            for w in host.windows().into_iter().rev() {
                if can_include_window_in_mru_list(tree, &w)
                    && !windows.iter().any(|x| x.id() == w.id())
                {
                    windows.push(w);
                }
            }
        }
        windows
    }
    pub fn build_window_list_for_cycling(&self, tree: &SurfaceHierarchy) -> Vec<Rc<Window>> {
        let mut windows = self.build_mru_window_list(tree);
        if let Some(activation) = self.activation.upgrade() {
            windows.retain(|w| {
                w.state().is_minimized() || w.is_hidden() || activation.activatable_for(w).is_some()
            });
        }
        windows
    }
    pub fn on_window_removed(&self, w: &Window) {
        self.windows
            .borrow_mut()
            .retain(|x| x.upgrade().is_some_and(|x| x.id() != w.id()));
    }
    pub fn on_window_moved_out_from_removing_desk(&self, w: &Window) {
        let mut windows = self.windows.borrow_mut();
        if let Some(i) = windows
            .iter()
            .position(|x| x.upgrade().is_some_and(|x| x.id() == w.id()))
        {
            let moved = windows.remove(i);
            windows.insert(0, moved);
        }
    }
    fn set_active_window(&self, w: Option<&Window>) {
        let Some(w) = w else {
            return;
        };
        self.on_window_removed(w);
        self.windows.borrow_mut().push(w.reference());
    }
}
impl ActivationObserver for MruWindowTracker {
    fn on_window_activated(
        &self,
        _: &mut SurfaceHierarchy,
        gained: Option<&Window>,
        _: Option<&Window>,
    ) {
        let mut gained = gained.and_then(|w| w.reference().upgrade());
        while let Some(parent) = gained
            .as_ref()
            .filter(|w| w.is_modal())
            .and_then(|w| w.transient_parent())
        {
            gained = Some(parent);
        }
        self.set_active_window(gained.as_deref());
    }
}
impl Drop for MruWindowTracker {
    fn drop(&mut self) {
        if let Some((activation, id)) = self.activation.upgrade().zip(self.observer.take()) {
            activation.remove_observer(id);
        }
    }
}
