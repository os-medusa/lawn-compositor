// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::window::Window;
use crate::compositor::sub_surface::SurfaceHierarchy;
use std::rc::{Rc, Weak};
pub struct TransientManager;
impl TransientManager {
    pub fn would_create_cycle(child: &Window, parent: &Window) -> bool {
        if child.id() == parent.id() {
            return true;
        }
        let mut ancestor = parent.transient_parent();
        while let Some(window) = ancestor {
            if window.id() == child.id() {
                return true;
            }
            ancestor = window.transient_parent();
        }
        false
    }
    pub fn set_transient_parent(
        tree: &mut SurfaceHierarchy,
        child: &Window,
        parent: Option<&Rc<Window>>,
    ) -> bool {
        if parent.is_some_and(|p| Self::would_create_cycle(child, p)) {
            return false;
        }
        let old = child.transient_parent();
        if old.as_ref().map(|w| w.id()) == parent.map(|p| p.id()) {
            return true;
        }
        if let Some(old) = &old {
            old.transient_children
                .borrow_mut()
                .retain(|w| w.upgrade().is_some_and(|w| w.id() != child.id()));
        }
        child
            .transient_parent
            .replace(parent.map(Rc::downgrade).unwrap_or_default());
        if let Some(parent) = parent {
            parent
                .transient_children
                .borrow_mut()
                .push(child.reference());
        }
        child.notify(tree, |observer, tree| {
            observer.on_window_transient_parent_changed(tree, child, old.as_deref())
        });
        if let Some(host) = child.host().filter(|h| h.has_window(child)) {
            host.restack_scene(tree);
            host.on_window_modality_inputs_changed(tree, child);
        }
        true
    }
    pub fn window_destroying(tree: &mut SurfaceHierarchy, window: &Window) {
        Self::set_transient_parent(tree, window, None);
        for child in window.transient_children() {
            Self::set_transient_parent(tree, &child, None);
        }
        window.transient_parent.replace(Weak::new());
        window.transient_children.borrow_mut().clear();
    }
}
