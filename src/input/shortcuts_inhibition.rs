// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use super::pointer_constraints::{PointerConstraintSeat, root_surface};
use crate::compositor::{
    sub_surface::{SurfaceHierarchy, SurfaceId},
    surface_observer::{ObserverId, SurfaceObserver},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};

pub trait ShortcutsInhibitorDelegate {
    fn inhibited_surface(&self) -> Option<SurfaceId>;
    fn on_inhibitor_activated(&self);
    fn on_inhibitor_deactivated(&self);
}
struct Entry {
    delegate: Weak<dyn ShortcutsInhibitorDelegate>,
    observer: ObserverId,
}
pub struct ShortcutsInhibition {
    inhibitors: RefCell<BTreeMap<SurfaceId, Entry>>,
    active: Cell<Option<SurfaceId>>,
    permitted: Cell<bool>,
}
impl ShortcutsInhibition {
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            inhibitors: RefCell::default(),
            active: Cell::new(None),
            permitted: Cell::new(true),
        })
    }
    fn delegate_for(&self, surface: SurfaceId) -> Option<Rc<dyn ShortcutsInhibitorDelegate>> {
        self.inhibitors.borrow().get(&surface)?.delegate.upgrade()
    }
    pub fn is_active(&self) -> bool {
        self.active
            .get()
            .is_some_and(|surface| self.delegate_for(surface).is_some())
    }
    fn prune(&self, tree: &mut SurfaceHierarchy) {
        let stale: Vec<_> = self
            .inhibitors
            .borrow()
            .iter()
            .filter(|(_, entry)| entry.delegate.strong_count() == 0)
            .map(|(&surface, _)| surface)
            .collect();
        for surface in stale {
            if self.active.get() == Some(surface) {
                self.active.set(None);
            }
            if let Some(entry) = self.inhibitors.borrow_mut().remove(&surface) {
                tree.remove_surface_observer(surface, entry.observer);
            }
        }
    }
    pub fn add(
        self: &Rc<Self>,
        tree: &mut SurfaceHierarchy,
        seat: &dyn PointerConstraintSeat,
        delegate: &Rc<dyn ShortcutsInhibitorDelegate>,
    ) -> bool {
        self.prune(tree);
        let Some(surface) = delegate
            .inhibited_surface()
            .filter(|&id| tree.surface(id).is_some())
        else {
            return false;
        };
        if self.inhibitors.borrow().contains_key(&surface) {
            return false;
        }
        let erased: Rc<dyn SurfaceObserver> = self.clone();
        let Some(observer) = tree.add_surface_observer(surface, &erased) else {
            return false;
        };
        self.inhibitors.borrow_mut().insert(
            surface,
            Entry {
                delegate: Rc::downgrade(delegate),
                observer,
            },
        );
        self.update(tree, seat);
        true
    }
    /// Removing the protocol object is not a deactivated event.
    pub fn remove(
        &self,
        tree: &mut SurfaceHierarchy,
        delegate: &Rc<dyn ShortcutsInhibitorDelegate>,
    ) {
        let expected = Rc::downgrade(delegate);
        if let Some(active) = self.active.get() {
            if self
                .inhibitors
                .borrow()
                .get(&active)
                .is_some_and(|entry| entry.delegate.ptr_eq(&expected))
            {
                self.active.set(None);
            }
        }
        let Some(surface) = delegate.inhibited_surface() else {
            return;
        };
        let matches = self
            .inhibitors
            .borrow()
            .get(&surface)
            .is_some_and(|entry| entry.delegate.ptr_eq(&expected));
        if matches {
            if let Some(entry) = self.inhibitors.borrow_mut().remove(&surface) {
                tree.remove_surface_observer(surface, entry.observer);
            }
        }
    }
    pub fn update(&self, tree: &mut SurfaceHierarchy, seat: &dyn PointerConstraintSeat) {
        self.prune(tree);
        let active = if self.permitted.get()
            && !seat.was_shutdown()
            && !seat
                .session_gate()
                .is_some_and(|gate| gate.restricts_input())
        {
            seat.focused_surface()
                .filter(|&surface| self.delegate_for(surface).is_some())
        } else {
            None
        };
        if active == self.active.get() {
            return;
        }
        if let Some(previous) = self
            .active
            .replace(active)
            .and_then(|s| self.delegate_for(s))
        {
            previous.on_inhibitor_deactivated();
        }
        if let Some(active) = self.active.get().and_then(|s| self.delegate_for(s)) {
            active.on_inhibitor_activated();
        }
    }
    pub fn break_by_user_action(
        &self,
        tree: &mut SurfaceHierarchy,
        seat: &dyn PointerConstraintSeat,
    ) -> bool {
        if !self.is_active() {
            return false;
        }
        self.permitted.set(false);
        self.update(tree, seat);
        true
    }
    pub fn on_pointer_pressed(
        &self,
        tree: &mut SurfaceHierarchy,
        seat: &dyn PointerConstraintSeat,
        surface: Option<SurfaceId>,
    ) {
        if self.permitted.get() {
            return;
        }
        let (Some(surface), Some(focused)) = (surface, seat.focused_surface()) else {
            return;
        };
        if self.delegate_for(focused).is_none()
            || root_surface(tree, focused) != root_surface(tree, surface)
        {
            return;
        }
        self.permitted.set(true);
        self.update(tree, seat);
    }
    pub fn shutdown(&self, tree: &mut SurfaceHierarchy) {
        self.active.set(None);
        for (surface, entry) in std::mem::take(&mut *self.inhibitors.borrow_mut()) {
            tree.remove_surface_observer(surface, entry.observer);
        }
    }
}
impl SurfaceObserver for ShortcutsInhibition {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, surface: SurfaceId) {
        let entry = self.inhibitors.borrow_mut().remove(&surface);
        let Some(entry) = entry else {
            return;
        };
        tree.remove_surface_observer(surface, entry.observer);
        if self.active.get() == Some(surface) {
            self.active.set(None);
            if let Some(delegate) = entry.delegate.upgrade() {
                delegate.on_inhibitor_deactivated();
            }
        }
    }
}
