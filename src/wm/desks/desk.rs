// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/ash/wm/desks/desk.cc, revision 8abbac30b9cf2fe976422c58c000c94685648b65.
// Rust translation of Cutefish's Desk (transient roots owned by WindowManager).
use super::desks_controller::DesksController;
use crate::{compositor::sub_surface::SurfaceHierarchy, wm::window::Window};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    sync::atomic::{AtomicU32, Ordering},
};

pub struct Desk {
    pub(super) owner: Weak<DesksController>,
    id: u32,
    roots: RefCell<Vec<Weak<Window>>>,
    name: RefCell<String>,
    named: Cell<bool>,
    pub(super) active: Cell<bool>,
}
impl Desk {
    pub(super) fn new(owner: Weak<DesksController>) -> Rc<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        Rc::new(Self {
            owner,
            id: NEXT.fetch_add(1, Ordering::Relaxed).wrapping_add(1),
            roots: Default::default(),
            name: Default::default(),
            named: Cell::new(false),
            active: Cell::new(false),
        })
    }
    pub fn id(&self) -> u32 {
        self.id
    }
    pub fn name(&self) -> String {
        self.name.borrow().clone()
    }
    pub fn is_name_set_by_user(&self) -> bool {
        self.named.get()
    }
    pub fn is_active(&self) -> bool {
        self.active.get()
    }
    pub fn windows(&self) -> Vec<Rc<Window>> {
        self.roots
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }
    pub fn contains(&self, w: &Window) -> bool {
        self.roots.borrow().iter().any(|r| r.ptr_eq(&w.reference()))
    }
    pub(super) fn set_name(&self, s: &str, by_user: bool) {
        if *self.name.borrow() == s && self.named.get() == by_user {
            return;
        }
        self.name.replace(s.to_owned());
        self.named.set(by_user && !s.is_empty());
        if let Some(c) = self.owner.upgrade() {
            c.notify(|o| o.on_desk_name_changed(self));
        }
    }
    pub(super) fn add_window(&self, w: &Window) {
        if !self.contains(w) {
            self.roots.borrow_mut().push(w.reference());
        }
    }
    pub(super) fn remove_window(&self, w: &Window) {
        self.roots
            .borrow_mut()
            .retain(|r| !r.ptr_eq(&w.reference()));
    }
    pub(super) fn activate(&self, t: &mut SurfaceHierarchy, update: bool) {
        self.active.set(true);
        let Some(c) = self.owner.upgrade() else {
            return;
        };
        c.update_all_visibility(t);
        if !update || self.roots.borrow().is_empty() {
            return;
        }
        let Some(m) = c.manager.upgrade() else { return };
        for w in m.mru_tracker().build_mru_window_list(t) {
            if c.desk_of(&w).is_some_and(|d| d.id() == self.id)
                && !w.state().is_minimized()
                && !w.is_hidden()
            {
                m.activation().activate(t, Some(&w));
                break;
            }
        }
    }
    pub(super) fn deactivate(&self, t: &mut SurfaceHierarchy, update: bool) {
        let Some(c) = self.owner.upgrade() else {
            return;
        };
        let Some(m) = c.manager.upgrade() else { return };
        let active = m.activation().active_window();
        self.active.set(false);
        c.update_all_visibility(t);
        if let Some(w) = active.filter(|w| {
            update
                && m.activation()
                    .active_window()
                    .is_some_and(|a| a.id() == w.id())
                && c.desk_of(w).is_some_and(|d| d.id() == self.id)
        }) {
            m.activation().deactivate(t, &w);
        }
    }
    pub(super) fn move_windows_to_desk(&self, t: &mut SurfaceHierarchy, target: &Rc<Desk>) {
        let Some(c) = self.owner.upgrade() else {
            return;
        };
        let Some(m) = c.manager.upgrade() else { return };
        let windows = m
            .windows()
            .into_iter()
            .rev()
            .filter(|w| self.contains(w))
            .collect::<Vec<_>>();
        for w in windows {
            if m.has_window(&w) && self.contains(&w) {
                c.assign_window(t, &w, Some(target));
                m.stack_at_bottom_of_layer(t, &w);
                m.mru_tracker().on_window_moved_out_from_removing_desk(&w);
            }
        }
    }
    pub(super) fn move_window_to_desk(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        target: &Rc<Desk>,
    ) {
        let Some(c) = self.owner.upgrade() else {
            return;
        };
        let Some(m) = c.manager.upgrade() else { return };
        let Some(root) = c.transient_root(w) else {
            return;
        };
        if !self.contains(&root) || self.id == target.id {
            return;
        }
        c.assign_window(t, &root, Some(target));
        m.raise(t, &root);
        if root.state().is_minimized() {
            root.restore(t);
        }
    }
}
