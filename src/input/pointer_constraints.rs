// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/pointer.cc (pointer constraints)
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use super::{
    hit_test::location_in_surface,
    pointer_constraint_delegate::{ConstraintKind, PointerConstraintDelegate},
    session_gate::SessionGate,
};
use crate::compositor::{
    sub_surface::{SurfaceHierarchy, SurfaceId},
    surface_observer::{ObserverId, SurfaceObserver},
};
use lawn_toolkit::base::{
    geometry::{PointF, Rect},
    region::Region,
    signal::Signal,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};

const EDGE_INSET: f64 = 1. / 256.;
/// Read-only projection of the original Seat state needed by PointerConstraints.
/// The actual Seat owns focus, cursor, drag and gate, never a second copy here.
pub trait PointerConstraintSeat {
    fn was_shutdown(&self) -> bool;
    fn drag_grabs_input(&self) -> bool;
    fn session_gate(&self) -> Option<&dyn SessionGate>;
    fn pointer_focus(&self) -> Option<SurfaceId>;
    fn focused_surface(&self) -> Option<SurfaceId>;
    fn cursor_position(&self) -> PointF;
}
type Warp = Rc<dyn Fn(&mut SurfaceHierarchy, PointF)>;
struct Entry {
    delegate: Weak<dyn PointerConstraintDelegate>,
    observer: ObserverId,
}
pub struct PointerConstraints {
    constraints: RefCell<BTreeMap<SurfaceId, Entry>>,
    active: Cell<Option<SurfaceId>>,
    capture_permitted: Cell<bool>,
    pub active_changed: Signal<()>,
    warp: RefCell<Option<Warp>>,
}
pub(super) fn root_surface(tree: &SurfaceHierarchy, mut surface: SurfaceId) -> SurfaceId {
    while let Some(parent) = tree.parent_surface(surface) {
        surface = parent;
    }
    surface
}
fn clamp_to_rect(point: PointF, rect: Rect) -> PointF {
    PointF::new(
        point
            .x
            .clamp(f64::from(rect.x()), f64::from(rect.right()) - EDGE_INSET),
        point
            .y
            .clamp(f64::from(rect.y()), f64::from(rect.bottom()) - EDGE_INSET),
    )
}
impl PointerConstraints {
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            constraints: RefCell::default(),
            active: Cell::new(None),
            capture_permitted: Cell::new(true),
            active_changed: Signal::default(),
            warp: RefCell::default(),
        })
    }
    pub fn set_warp(&self, warp: Option<Warp>) {
        *self.warp.borrow_mut() = warp;
    }
    fn delegate_for(&self, surface: SurfaceId) -> Option<Rc<dyn PointerConstraintDelegate>> {
        self.constraints.borrow().get(&surface)?.delegate.upgrade()
    }
    pub fn active(&self) -> Option<Rc<dyn PointerConstraintDelegate>> {
        self.active.get().and_then(|id| self.delegate_for(id))
    }
    pub fn is_locked(&self) -> bool {
        self.active()
            .is_some_and(|delegate| delegate.kind() == ConstraintKind::Lock)
    }
    fn prune(&self, tree: &mut SurfaceHierarchy) {
        let stale: Vec<_> = self
            .constraints
            .borrow()
            .iter()
            .filter(|(_, e)| e.delegate.strong_count() == 0)
            .map(|(&surface, _)| surface)
            .collect();
        for surface in stale {
            let entry = self.constraints.borrow_mut().remove(&surface);
            if let Some(entry) = entry {
                tree.remove_surface_observer(surface, entry.observer);
            }
            if self.active.get() == Some(surface) {
                self.active.set(None);
                self.active_changed.emit(());
            }
        }
    }
    pub fn add(
        self: &Rc<Self>,
        tree: &mut SurfaceHierarchy,
        seat: &dyn PointerConstraintSeat,
        delegate: &Rc<dyn PointerConstraintDelegate>,
    ) -> bool {
        self.prune(tree);
        let Some(surface) = delegate
            .constrained_surface()
            .filter(|&id| tree.surface(id).is_some())
        else {
            delegate.on_defunct();
            return false;
        };
        if self.constraints.borrow().contains_key(&surface) {
            delegate.on_already_constrained();
            delegate.on_defunct();
            return false;
        }
        let erased: Rc<dyn SurfaceObserver> = self.clone();
        let Some(observer) = tree.add_surface_observer(surface, &erased) else {
            delegate.on_defunct();
            return false;
        };
        self.constraints.borrow_mut().insert(
            surface,
            Entry {
                delegate: Rc::downgrade(delegate),
                observer,
            },
        );
        self.update(tree, seat);
        true
    }
    fn erase(
        &self,
        tree: &mut SurfaceHierarchy,
        surface: SurfaceId,
        delegate: &Rc<dyn PointerConstraintDelegate>,
    ) {
        let expected = Rc::downgrade(delegate);
        let matches = self
            .constraints
            .borrow()
            .get(&surface)
            .is_some_and(|e| e.delegate.ptr_eq(&expected));
        if matches {
            if let Some(entry) = self.constraints.borrow_mut().remove(&surface) {
                tree.remove_surface_observer(surface, entry.observer);
            }
        }
    }
    fn hint_position(
        &self,
        tree: &SurfaceHierarchy,
        seat: &dyn PointerConstraintSeat,
    ) -> Option<PointF> {
        let delegate = self.active()?;
        if delegate.kind() != ConstraintKind::Lock {
            return None;
        }
        let hint = delegate.cursor_position_hint()?;
        let surface = delegate.constrained_surface()?;
        let location = seat.cursor_position();
        Some(location - location_in_surface(tree, Some(surface), location) + hint)
    }
    fn warp_to(&self, tree: &mut SurfaceHierarchy, position: Option<PointF>) {
        let warp = self.warp.borrow().clone();
        if let (Some(warp), Some(position)) = (warp, position) {
            warp(tree, position);
        }
    }
    pub fn remove(
        &self,
        tree: &mut SurfaceHierarchy,
        seat: &dyn PointerConstraintSeat,
        delegate: &Rc<dyn PointerConstraintDelegate>,
    ) {
        let Some(surface) = delegate.constrained_surface() else {
            return;
        };
        let was_active = self
            .active()
            .is_some_and(|active| Rc::ptr_eq(&active, delegate));
        let warp_to = if was_active {
            self.hint_position(tree, seat)
        } else {
            None
        };
        if was_active {
            self.active.set(None);
        }
        self.erase(tree, surface, delegate);
        if was_active {
            self.active_changed.emit(());
        }
        self.warp_to(tree, warp_to);
    }
    fn effective_region(
        tree: &SurfaceHierarchy,
        delegate: &dyn PointerConstraintDelegate,
    ) -> Region {
        let Some(surface) = delegate
            .constrained_surface()
            .and_then(|id| tree.surface(id))
        else {
            return Region::default();
        };
        let input = surface.local_hit_test_region();
        delegate
            .region()
            .map_or_else(|| input.clone(), |region| input.intersected(&region))
    }
    fn can_activate(
        &self,
        tree: &SurfaceHierarchy,
        seat: &dyn PointerConstraintSeat,
        delegate: &Rc<dyn PointerConstraintDelegate>,
    ) -> bool {
        if !self.capture_permitted.get()
            || seat.was_shutdown()
            || seat.drag_grabs_input()
            || seat
                .session_gate()
                .is_some_and(|gate| gate.restricts_input())
        {
            return false;
        }
        let Some(surface) = delegate.constrained_surface() else {
            return false;
        };
        if !tree.is_mapped(surface)
            || tree.is_hidden(surface)
            || seat.pointer_focus() != Some(surface)
        {
            return false;
        }
        let Some(focus) = seat.focused_surface() else {
            return false;
        };
        if root_surface(tree, focus) != root_surface(tree, surface) {
            return false;
        }
        if self
            .active()
            .is_some_and(|active| Rc::ptr_eq(&active, delegate))
        {
            return true;
        }
        let location = location_in_surface(tree, Some(surface), seat.cursor_position());
        Self::effective_region(tree, delegate.as_ref()).contains(location.to_floored_point())
    }
    pub fn update(&self, tree: &mut SurfaceHierarchy, seat: &dyn PointerConstraintSeat) {
        self.prune(tree);
        if let Some(active) = self.active() {
            if !self.can_activate(tree, seat, &active) {
                let warp_to = self.hint_position(tree, seat);
                self.deactivate(tree);
                // Warp motion can re-enter this function. No borrow held.
                self.warp_to(tree, warp_to);
            }
        }
        if self.active().is_some() {
            return;
        }
        let Some(surface) = seat.pointer_focus() else {
            return;
        };
        let Some(delegate) = self.delegate_for(surface) else {
            return;
        };
        if !self.can_activate(tree, seat, &delegate) {
            return;
        }
        self.active.set(Some(surface));
        delegate.on_constraint_activated();
        self.active_changed.emit(());
    }
    fn deactivate(&self, tree: &mut SurfaceHierarchy) {
        let Some(surface) = self.active.take() else {
            return;
        };
        let Some(delegate) = self.delegate_for(surface) else {
            return;
        };
        delegate.on_constraint_broken();
        if !delegate.is_persistent() {
            self.erase(tree, surface, &delegate);
            delegate.on_defunct();
        }
        self.active_changed.emit(());
    }
    pub fn confine(&self, tree: &SurfaceHierarchy, from: PointF, to: PointF) -> PointF {
        let Some(delegate) = self
            .active()
            .filter(|d| d.kind() == ConstraintKind::Confine)
        else {
            return to;
        };
        let origin = from - location_in_surface(tree, delegate.constrained_surface(), from);
        let region = Self::effective_region(tree, delegate.as_ref());
        if region.is_empty() {
            return from;
        }
        let target = to - origin;
        if region.contains(target.to_floored_point()) {
            return to;
        }
        let current = from - origin;
        let mut nearest = None;
        let mut distance = f64::MAX;
        for &rect in &region {
            let delta = current - clamp_to_rect(current, rect);
            let d = delta.x * delta.x + delta.y * delta.y;
            if d < distance {
                nearest = Some(rect);
                distance = d;
            }
        }
        nearest.map_or(from, |rect| origin + clamp_to_rect(target, rect))
    }
    pub fn break_by_user_action(
        &self,
        tree: &mut SurfaceHierarchy,
        seat: &dyn PointerConstraintSeat,
    ) -> bool {
        self.capture_permitted.set(false);
        if self.active().is_none() {
            return false;
        }
        self.update(tree, seat);
        true
    }
    pub fn on_pointer_pressed(
        &self,
        tree: &mut SurfaceHierarchy,
        seat: &dyn PointerConstraintSeat,
        surface: Option<SurfaceId>,
    ) {
        if self.capture_permitted.get()
            || !surface.is_some_and(|id| self.constraints.borrow().contains_key(&id))
        {
            return;
        }
        self.capture_permitted.set(true);
        self.update(tree, seat);
    }
    /// Source destruction cleanup while the hierarchy is still live. Weak
    /// registrations also safely expire if an owner drops unexpectedly.
    pub fn shutdown(&self, tree: &mut SurfaceHierarchy) {
        let entries = std::mem::take(&mut *self.constraints.borrow_mut());
        for (surface, entry) in entries {
            tree.remove_surface_observer(surface, entry.observer);
            if let Some(delegate) = entry.delegate.upgrade() {
                delegate.on_defunct();
            }
        }
        self.active.set(None);
    }
}
impl SurfaceObserver for PointerConstraints {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, surface: SurfaceId) {
        let entry = self.constraints.borrow_mut().remove(&surface);
        let Some(entry) = entry else {
            return;
        };
        tree.remove_surface_observer(surface, entry.observer);
        let was_active = self.active.get() == Some(surface);
        if was_active {
            self.active.set(None);
        }
        if let Some(delegate) = entry.delegate.upgrade() {
            if was_active {
                delegate.on_constraint_broken();
            }
            delegate.on_defunct();
        }
        if was_active {
            self.active_changed.emit(());
        }
    }
}
impl Drop for PointerConstraints {
    fn drop(&mut self) {
        for (_, entry) in std::mem::take(self.constraints.get_mut()) {
            if let Some(delegate) = entry.delegate.upgrade() {
                delegate.on_defunct();
            }
        }
    }
}
