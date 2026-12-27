// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/pointer.cc, pointer.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    cursor_shape::CursorShape,
    hit_test::{TargetSurface, input_root_for, location_in_surface},
    pointer_delegate::PointerDelegate,
    pointer_gesture_delegate::{GestureType, GestureUpdate, PointerGestureDelegate},
    relative_pointer_delegate::{RelativeMotion, RelativePointerDelegate},
    seat::Seat,
    types::{ButtonFlags, Timestamp},
};
use crate::{
    compositor::{
        sub_surface::{AuxiliaryRoleKind, SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    core::client_work::ClientWorkScope,
    render::output_scheduler::monotonic_now,
    scene::node::NodeRef,
};
use lawn_toolkit::base::geometry::{Point, PointF, round_to_int};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};
const LOCATED_EVENT_EPSILON_SQUARED: f64 = 1. / (2000. * 2000.);
fn same_location(a: PointF, b: PointF) -> bool {
    let d = a - b;
    d.x * d.x + d.y * d.y < 2. * LOCATED_EVENT_EPSILON_SQUARED
}
pub struct Pointer {
    this: Weak<Pointer>,
    delegate: Rc<dyn PointerDelegate>,
    relative_delegates: RefCell<Vec<Weak<dyn RelativePointerDelegate>>>,
    gesture_delegates: RefCell<Vec<Weak<dyn PointerGestureDelegate>>>,
    gesture: Cell<Option<GestureType>>,
    seat: Weak<Seat>,
    focus: Cell<Option<SurfaceId>>,
    cursor_surface: Cell<Option<SurfaceId>>,
    cursor_node: RefCell<Option<NodeRef>>,
    hotspot: Cell<Point>,
    cursor_offset: Cell<Point>,
    has_cursor_request: Cell<bool>,
    cursor_shape: Cell<Option<CursorShape>>,
    delivered_buttons: Cell<ButtonFlags>,
    cursor_position: Cell<PointF>,
    location_in_root: Cell<PointF>,
    location_in_surface: Cell<PointF>,
    has_location: Cell<bool>,
    surface_observers: RefCell<BTreeMap<SurfaceId, ObserverId>>,
    retired: Cell<bool>,
    retire_requested: Cell<bool>,
}
impl Pointer {
    pub fn new(seat: &Rc<Seat>, delegate: Rc<dyn PointerDelegate>) -> Rc<Self> {
        let pointer = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            delegate,
            relative_delegates: RefCell::default(),
            gesture_delegates: RefCell::default(),
            gesture: Cell::new(None),
            seat: Rc::downgrade(seat),
            focus: Cell::new(None),
            cursor_surface: Cell::new(None),
            cursor_node: RefCell::default(),
            hotspot: Cell::new(Point::default()),
            cursor_offset: Cell::new(Point::default()),
            has_cursor_request: Cell::new(false),
            cursor_shape: Cell::new(None),
            delivered_buttons: Cell::new(0),
            cursor_position: Cell::new(PointF::default()),
            location_in_root: Cell::new(PointF::default()),
            location_in_surface: Cell::new(PointF::default()),
            has_location: Cell::new(false),
            surface_observers: RefCell::default(),
            retired: Cell::new(false),
            retire_requested: Cell::new(false),
        });
        seat.add_pointer(&pointer);
        pointer
    }
    pub fn delegate(&self) -> &Rc<dyn PointerDelegate> {
        &self.delegate
    }
    pub fn focused_surface(&self) -> Option<SurfaceId> {
        self.focus.get()
    }
    pub fn cursor_surface(&self) -> Option<SurfaceId> {
        self.cursor_surface.get()
    }
    pub fn has_cursor_request(&self) -> bool {
        self.has_cursor_request.get()
    }
    pub fn cursor_shape(&self) -> Option<CursorShape> {
        self.cursor_shape.get()
    }
    pub fn hotspot(&self) -> Point {
        self.hotspot.get()
    }
    pub fn add_relative_pointer_delegate(&self, delegate: &Rc<dyn RelativePointerDelegate>) {
        self.relative_delegates
            .borrow_mut()
            .push(Rc::downgrade(delegate));
    }
    pub fn remove_relative_pointer_delegate(&self, delegate: &Rc<dyn RelativePointerDelegate>) {
        let weak = Rc::downgrade(delegate);
        self.relative_delegates
            .borrow_mut()
            .retain(|d| !d.ptr_eq(&weak));
    }
    pub fn add_gesture_delegate(&self, delegate: &Rc<dyn PointerGestureDelegate>) {
        self.gesture_delegates
            .borrow_mut()
            .push(Rc::downgrade(delegate));
    }
    pub fn remove_gesture_delegate(&self, delegate: &Rc<dyn PointerGestureDelegate>) {
        let weak = Rc::downgrade(delegate);
        self.gesture_delegates
            .borrow_mut()
            .retain(|d| !d.ptr_eq(&weak));
    }
    fn notify_cursor_changed(&self) {
        if let Some(seat) = self.seat.upgrade() {
            seat.notify_cursor_changed();
        }
    }
    fn observe(&self, tree: &mut SurfaceHierarchy, surface: SurfaceId) {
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
    fn maybe_remove_observer(&self, tree: &mut SurfaceHierarchy, surface: SurfaceId) {
        if Some(surface) == self.focus.get() || Some(surface) == self.cursor_surface.get() {
            return;
        }
        if let Some(id) = self.surface_observers.borrow_mut().remove(&surface) {
            tree.remove_surface_observer(surface, id);
        }
    }
    pub fn set_cursor(
        &self,
        tree: &mut SurfaceHierarchy,
        surface: Option<SurfaceId>,
        hotspot: Point,
    ) {
        if (self.retired.get() || self.retire_requested.get()) || self.focus.get().is_none() {
            return;
        }
        let mut changed = !self.has_cursor_request.get() || self.cursor_shape.get().is_some();
        if surface != self.cursor_surface.get() {
            if surface
                .is_some_and(|id| !tree.can_assign_auxiliary_role(id, AuxiliaryRoleKind::Cursor))
            {
                return;
            }
            self.update_pointer_surface(tree, surface);
            changed = true;
        }
        self.cursor_offset.set(
            surface
                .and_then(|id| tree.surface(id).map(|s| s.offset()))
                .unwrap_or_default(),
        );
        if self.hotspot.replace(hotspot) != hotspot {
            changed = true;
        }
        self.cursor_shape.set(None);
        self.has_cursor_request.set(true);
        if changed {
            self.update_cursor(tree);
            self.notify_cursor_changed();
        }
    }
    pub fn set_cursor_shape(&self, tree: &mut SurfaceHierarchy, shape: CursorShape) {
        if self.retired.get()
            || self.focus.get().is_none()
            || (self.has_cursor_request.get() && self.cursor_shape.get() == Some(shape))
        {
            return;
        }
        self.update_pointer_surface(tree, None);
        self.cursor_shape.set(Some(shape));
        self.has_cursor_request.set(true);
        self.notify_cursor_changed();
    }
    fn update_pointer_surface(&self, tree: &mut SurfaceHierarchy, surface: Option<SurfaceId>) {
        if let Some(old) = self.cursor_surface.take() {
            // An old cursor is detached, not turned back into a normal window.
            self.cursor_node.borrow_mut().take();
            if tree.release_auxiliary_role(old, AuxiliaryRoleKind::Cursor) {
                tree.reparent_surface_node(old, None);
            }
            self.maybe_remove_observer(tree, old);
        }
        if let Some(surface) = surface {
            if !tree.assign_auxiliary_role(surface, AuxiliaryRoleKind::Cursor) {
                return;
            }
            self.observe(tree, surface);
            let container = self.seat.upgrade().and_then(|s| s.cursor_container());
            tree.reparent_surface_node(surface, container.as_ref());
            tree.set_hidden(surface, false);
            self.cursor_surface.set(Some(surface));
            *self.cursor_node.borrow_mut() = tree.surface_node(surface);
        }
    }
    fn update_cursor(&self, tree: &mut SurfaceHierarchy) {
        let Some(surface) = self.cursor_surface.get() else {
            return;
        };
        let top_left = self.cursor_position.get() - PointF::from(self.hotspot.get());
        let position = Point::new(round_to_int(top_left.x), round_to_int(top_left.y));
        if tree.position(surface) != Some(position) {
            // Repositioning a client's cursor surface must still damage the
            // scene, but it is not compositor animation/deadline pressure.
            let _client_work = ClientWorkScope::new();
            tree.set_surface_position(surface, position);
        }
    }
    pub fn set_cursor_position(&self, tree: &mut SurfaceHierarchy, position: PointF) {
        self.cursor_position.set(position);
        self.update_cursor(tree);
    }
    fn effective_target_for_location(
        &self,
        tree: &SurfaceHierarchy,
        seat: &Seat,
        location: PointF,
    ) -> Option<TargetSurface> {
        if let Some(grab) = seat.pointer_grab_surface() {
            if !tree.is_mapped(grab)
                || !self.delegate.can_accept_pointer_events_for_surface(grab)
                || !seat.allows_focus(Some(grab))
            {
                return None;
            }
            return Some(TargetSurface {
                surface: grab,
                location: location_in_surface(tree, Some(grab), location),
            });
        }
        let gate = seat.session_gate();
        let root = input_root_for(Some(tree), gate.as_deref());
        let target = seat.pointer_target_at(tree, root.as_ref(), location)?;
        if !self
            .delegate
            .can_accept_pointer_events_for_surface(target.surface)
            || !seat.allows_focus(Some(target.surface))
        {
            return None;
        }
        Some(target)
    }
    fn frame(&self) {
        if !self.retired.get() && !self.retire_requested.get() {
            self.delegate.on_pointer_frame();
        }
    }
    fn set_focus(
        &self,
        tree: &mut SurfaceHierarchy,
        target: Option<TargetSurface>,
        root_location: PointF,
        seat: &Seat,
    ) {
        self.cancel_gesture();
        let cursor_owned = self.has_cursor_request.get();
        self.delivered_buttons.set(0);
        if let Some(old) = self.focus.get() {
            self.delegate.on_pointer_leave(old);
            self.frame();
            self.update_pointer_surface(tree, None);
            self.has_cursor_request.set(false);
            self.cursor_shape.set(None);
            self.focus.set(None);
            self.maybe_remove_observer(tree, old);
        }
        if self.retired.get() || self.retire_requested.get() {
            return;
        }
        if let Some(target) = target {
            self.delegate
                .on_pointer_enter(target.surface, target.location, seat.pressed_buttons());
            self.frame();
            if self.retired.get()
                || self.retire_requested.get()
                || tree.surface(target.surface).is_none()
            {
                return;
            }
            self.cursor_position.set(root_location);
            self.location_in_root.set(root_location);
            self.location_in_surface.set(target.location);
            self.has_location.set(true);
            self.focus.set(Some(target.surface));
            self.observe(tree, target.surface);
        }
        if cursor_owned {
            self.notify_cursor_changed();
        }
    }
    pub fn clear_focus(&self, tree: &mut SurfaceHierarchy) {
        if self.focus.get().is_none() {
            return;
        }
        if let Some(seat) = self.seat.upgrade() {
            self.set_focus(tree, None, self.location_in_root.get(), &seat);
        }
    }
    fn update_focus(
        &self,
        tree: &mut SurfaceHierarchy,
        seat: &Seat,
        root_location: PointF,
    ) -> Option<TargetSurface> {
        let target = self.effective_target_for_location(tree, seat, root_location);
        if target.map(|t| t.surface) != self.focus.get() {
            self.set_focus(tree, target, root_location, seat);
        }
        if self.retired.get() || self.retire_requested.get() {
            None
        } else {
            target.filter(|t| Some(t.surface) == self.focus.get())
        }
    }
    fn seat_live(&self) -> Option<Rc<Seat>> {
        self.seat.upgrade().filter(|seat| {
            !seat.was_shutdown() && !self.retired.get() && !self.retire_requested.get()
        })
    }
    pub fn on_pointer_motion(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        root_location: PointF,
        relative: Option<&RelativeMotion>,
    ) {
        let Some(seat) = self.seat_live() else {
            return;
        };
        let target = self.update_focus(tree, &seat, root_location);
        let local = target.map_or_else(PointF::default, |t| t.location);
        let same = self.has_location.get()
            && same_location(root_location, self.location_in_root.get())
            && same_location(local, self.location_in_surface.get());
        self.location_in_root.set(root_location);
        self.set_cursor_position(tree, root_location);
        if target.is_none() || self.retired.get() {
            return;
        }
        let mut needs_frame = false;
        if let Some(relative) = relative
            .filter(|r| r.delta != PointF::default() || r.unaccelerated != PointF::default())
        {
            let delegates = self.relative_delegates.borrow().clone();
            for weak in delegates {
                if self.retired.get() {
                    return;
                }
                if self
                    .relative_delegates
                    .borrow()
                    .iter()
                    .any(|d| d.ptr_eq(&weak))
                {
                    if let Some(delegate) = weak.upgrade() {
                        delegate.on_pointer_relative_motion(timestamp, relative);
                        needs_frame = true;
                    }
                }
            }
        }
        if !same && !self.retired.get() {
            self.delegate.on_pointer_motion(timestamp, local);
            self.location_in_surface.set(local);
            self.has_location.set(true);
            needs_frame = true;
        }
        if needs_frame {
            self.frame();
        }
    }
    pub fn on_pointer_button(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        root_location: PointF,
        changed: ButtonFlags,
        pressed: bool,
    ) {
        let Some(seat) = self.seat_live() else {
            return;
        };
        if self.update_focus(tree, &seat, root_location).is_none() {
            return;
        }
        let current = self.delivered_buttons.get();
        self.delivered_buttons.set(if pressed {
            current | changed
        } else {
            current & !changed
        });
        self.delegate.on_pointer_button(timestamp, changed, pressed);
        self.frame();
    }
    pub fn release_pressed_buttons(&self, timestamp: Timestamp, buttons: ButtonFlags) {
        let current = self.delivered_buttons.get();
        let released = current & buttons;
        self.delivered_buttons.set(current & !released);
        if released == 0 || self.focus.get().is_none() || self.retired.get() {
            return;
        }
        self.delegate.on_pointer_button(timestamp, released, false);
        self.frame();
    }
    pub fn on_pointer_axis(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        root_location: PointF,
        offset: PointF,
        discrete: bool,
    ) {
        let Some(seat) = self.seat_live() else {
            return;
        };
        if self.update_focus(tree, &seat, root_location).is_none() {
            return;
        }
        self.delegate.on_pointer_scroll(timestamp, offset, discrete);
        self.frame();
    }
    pub fn on_pointer_axis_stop(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        root_location: PointF,
    ) {
        let Some(seat) = self.seat_live() else {
            return;
        };
        if self.update_focus(tree, &seat, root_location).is_none() {
            return;
        }
        self.delegate.on_finger_scroll_stop(timestamp);
        self.frame();
    }
    fn gesture_delegates(
        &self,
        kind: GestureType,
        mut callback: impl FnMut(&dyn PointerGestureDelegate),
    ) {
        let snapshot = self.gesture_delegates.borrow().clone();
        for weak in snapshot {
            if self.retired.get() {
                return;
            }
            if self
                .gesture_delegates
                .borrow()
                .iter()
                .any(|d| d.ptr_eq(&weak))
            {
                if let Some(delegate) = weak.upgrade() {
                    if delegate.gesture_type() == kind {
                        callback(delegate.as_ref());
                    }
                }
            }
        }
    }
    pub fn on_pointer_gesture_begin(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        root_location: PointF,
        kind: GestureType,
        fingers: u32,
    ) {
        let Some(seat) = self.seat_live() else {
            return;
        };
        self.cancel_gesture();
        let Some(target) = self.update_focus(tree, &seat, root_location) else {
            return;
        };
        self.gesture.set(Some(kind));
        self.gesture_delegates(kind, |d| {
            d.on_pointer_gesture_begin(timestamp, target.surface, fingers)
        });
        self.frame();
    }
    pub fn on_pointer_gesture_update(
        &self,
        timestamp: Timestamp,
        kind: GestureType,
        update: &GestureUpdate,
    ) {
        if self.retired.get() || self.retire_requested.get() || self.gesture.get() != Some(kind) {
            return;
        }
        self.gesture_delegates(kind, |d| d.on_pointer_gesture_update(timestamp, update));
        self.frame();
    }
    pub fn on_pointer_gesture_end(&self, timestamp: Timestamp, kind: GestureType, cancelled: bool) {
        if self.retired.get() || self.retire_requested.get() || self.gesture.get() != Some(kind) {
            return;
        }
        self.gesture.set(None);
        self.gesture_delegates(kind, |d| d.on_pointer_gesture_end(timestamp, cancelled));
        self.frame();
    }
    fn cancel_gesture(&self) {
        if let Some(kind) = self.gesture.get() {
            self.on_pointer_gesture_end(monotonic_now(), kind, true);
        }
    }
    fn destroy_callbacks(&self) {
        let relative = std::mem::take(&mut *self.relative_delegates.borrow_mut());
        for weak in relative {
            if let Some(delegate) = weak.upgrade() {
                delegate.on_pointer_destroying(self);
            }
        }
        let gestures = std::mem::take(&mut *self.gesture_delegates.borrow_mut());
        for weak in gestures {
            if let Some(delegate) = weak.upgrade() {
                delegate.on_pointer_destroying(self);
            }
        }
        self.delegate.on_pointer_destroying(self);
    }
    /// A protocol callback may destroy its pointer during a paired release.
    /// Mark immediately (no trailing frame); Seat drains this at the safe
    /// end of dispatch with the actual hierarchy, without aliasing its borrow.
    pub fn request_destroy(&self) {
        self.retire_requested.set(true);
    }
    pub(super) fn destruction_requested(&self) -> bool {
        self.retire_requested.get()
    }
    pub fn shutdown(&self, tree: &mut SurfaceHierarchy) {
        if self.retired.replace(true) {
            return;
        }
        if let Some(seat) = self.seat.upgrade() {
            seat.remove_pointer(&self.this);
        }
        self.update_pointer_surface(tree, None);
        self.notify_cursor_changed();
        self.destroy_callbacks();
        let entries = std::mem::take(&mut *self.surface_observers.borrow_mut());
        for (surface, observer) in entries {
            tree.remove_surface_observer(surface, observer);
        }
        self.focus.set(None);
    }
}
impl SurfaceObserver for Pointer {
    fn on_surface_commit(&self, tree: &mut SurfaceHierarchy, surface: SurfaceId) {
        if self.cursor_surface.get() != Some(surface) {
            return;
        }
        let Some(offset) = tree.surface(surface).map(|s| s.offset()) else {
            return;
        };
        let previous = self.cursor_offset.replace(offset);
        if offset != previous {
            // wl_surface.attach/offset moves the buffer relative to its
            // previous origin; preserve the pointer's physical hotspot.
            let old = self.hotspot.get();
            let adjust = |old: i32, before: i32, after: i32| {
                (i64::from(old) + i64::from(before) - i64::from(after))
                    .clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
            };
            self.hotspot.set(Point::new(
                adjust(old.x, previous.x, offset.x),
                adjust(old.y, previous.y, offset.y),
            ));
            self.update_cursor(tree);
            self.notify_cursor_changed();
        }
    }
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, surface: SurfaceId) {
        self.surface_observers.borrow_mut().remove(&surface);
        let affected =
            Some(surface) == self.cursor_surface.get() || Some(surface) == self.focus.get();
        if Some(surface) == self.cursor_surface.get() {
            self.cursor_surface.set(None);
            self.cursor_node.borrow_mut().take();
            self.has_cursor_request.set(false);
            self.cursor_shape.set(None);
        }
        if Some(surface) == self.focus.get() {
            self.cancel_gesture();
            self.focus.set(None);
            self.delivered_buttons.set(0);
            self.has_location.set(false);
            self.update_pointer_surface(tree, None);
            self.has_cursor_request.set(false);
            self.cursor_shape.set(None);
            self.delegate.on_pointer_leave(surface);
            self.frame();
        }
        if affected {
            self.notify_cursor_changed();
        }
    }
}
impl Drop for Pointer {
    fn drop(&mut self) {
        if self.retired.replace(true) {
            return;
        }
        if let Some(seat) = self.seat.upgrade() {
            seat.remove_pointer(&self.this);
        }
        // Explicit protocol shutdown detaches the cursor and releases its role
        // through the hierarchy. On an unexpected owner drop fail closed:
        // immediately hide its actual node, weak registrations expire.
        if let Some(node) = self.cursor_node.get_mut().take() {
            node.with(|n| n.set_visible(false));
        }
        self.notify_cursor_changed();
        self.destroy_callbacks();
    }
}
