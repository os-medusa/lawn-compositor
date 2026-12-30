// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/touch.cc, touch.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use super::seat::Seat;
use super::{hit_test::location_in_surface, touch_delegate::TouchDelegate, types::Timestamp};
use crate::compositor::{
    sub_surface::{SurfaceHierarchy, SurfaceId},
    surface_observer::{ObserverId, SurfaceObserver},
};
use lawn_toolkit::base::geometry::PointF;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};
struct SurfaceCount {
    count: usize,
    observer: ObserverId,
}
pub struct Touch {
    this: Weak<Touch>,
    seat: Option<Weak<Seat>>,
    delegate: Rc<dyn TouchDelegate>,
    points: RefCell<BTreeMap<i32, SurfaceId>>,
    surface_counts: RefCell<BTreeMap<SurfaceId, SurfaceCount>>,
    frame_pending: Cell<bool>,
    retired: Cell<bool>,
}
impl Touch {
    pub fn new(delegate: Rc<dyn TouchDelegate>) -> Rc<Self> {
        Self::create(None, delegate)
    }
    pub fn new_for_seat(seat: &Rc<Seat>, delegate: Rc<dyn TouchDelegate>) -> Rc<Self> {
        let touch = Self::create(Some(Rc::downgrade(seat)), delegate);
        seat.add_touch(&touch);
        touch
    }
    fn create(seat: Option<Weak<Seat>>, delegate: Rc<dyn TouchDelegate>) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            seat,
            delegate,
            points: RefCell::default(),
            surface_counts: RefCell::default(),
            frame_pending: Cell::new(false),
            retired: Cell::new(false),
        })
    }
    fn remove_from_seat(&self) {
        if let Some(seat) = self.seat.as_ref().and_then(Weak::upgrade) {
            seat.remove_touch(&self.this);
        }
    }
    pub fn delegate(&self) -> &Rc<dyn TouchDelegate> {
        &self.delegate
    }
    pub fn tracks(&self, id: i32) -> bool {
        self.points.borrow().contains_key(&id)
    }
    pub fn on_touch_down(
        self: &Rc<Self>,
        tree: &mut SurfaceHierarchy,
        target: Option<SurfaceId>,
        timestamp: Timestamp,
        id: i32,
        root_location: PointF,
    ) {
        self.on_touch_down_while(tree, target, timestamp, id, root_location, &|_| true);
    }
    pub(super) fn on_touch_down_while(
        self: &Rc<Self>,
        tree: &mut SurfaceHierarchy,
        target: Option<SurfaceId>,
        timestamp: Timestamp,
        id: i32,
        root_location: PointF,
        admitted: &impl Fn(&SurfaceHierarchy) -> bool,
    ) {
        if self.retired.get() || self.tracks(id) || !admitted(tree) {
            return;
        }
        let Some(target) = target.filter(|&s| {
            tree.surface(s).is_some() && self.delegate.can_accept_touch_events_for_surface(s)
        }) else {
            return;
        };
        // can_accept is an actual delegate callback, not authority proof.
        // It may have retired this recipient or revoked the session.
        if self.retired.get()
            || self.tracks(id)
            || tree.surface(target).is_none()
            || !admitted(tree)
        {
            return;
        }
        {
            let mut counts = self.surface_counts.borrow_mut();
            if let Some(entry) = counts.get_mut(&target) {
                entry.count += 1;
            } else {
                let erased: Rc<dyn SurfaceObserver> = self.clone();
                let Some(observer) = tree.add_surface_observer(target, &erased) else {
                    return;
                };
                counts.insert(target, SurfaceCount { count: 1, observer });
            }
        }
        self.points.borrow_mut().insert(id, target);
        self.delegate.on_touch_down(
            target,
            timestamp,
            id,
            location_in_surface(tree, Some(target), root_location),
        );
        if !self.retired.get() {
            self.frame_pending.set(true);
        }
    }
    pub fn on_touch_motion(
        &self,
        tree: &SurfaceHierarchy,
        timestamp: Timestamp,
        id: i32,
        root_location: PointF,
    ) {
        if self.retired.get() {
            return;
        }
        let target = self.points.borrow().get(&id).copied();
        let Some(target) = target else {
            return;
        };
        self.delegate.on_touch_motion(
            timestamp,
            id,
            location_in_surface(tree, Some(target), root_location),
        );
        if !self.retired.get() {
            self.frame_pending.set(true);
        }
    }
    pub fn on_touch_up(&self, tree: &mut SurfaceHierarchy, timestamp: Timestamp, id: i32) {
        if self.retired.get() {
            return;
        }
        let target = self.points.borrow_mut().remove(&id);
        let Some(target) = target else {
            return;
        };
        let mut counts = self.surface_counts.borrow_mut();
        if let Some(entry) = counts.get_mut(&target) {
            entry.count -= 1;
            if entry.count == 0 {
                let entry = counts.remove(&target).unwrap();
                tree.remove_surface_observer(target, entry.observer);
            }
        }
        drop(counts);
        self.delegate.on_touch_up(timestamp, id);
        if !self.retired.get() {
            self.frame_pending.set(true);
        }
    }
    pub fn on_touch_cancel(&self, tree: &mut SurfaceHierarchy) {
        if self.retired.get() || self.points.borrow().is_empty() {
            return;
        }
        self.cancel_all_touches(tree);
        self.delegate.on_touch_cancel();
        self.frame_pending.set(false);
    }
    pub fn on_touch_frame(&self) {
        if self.frame_pending.replace(false) {
            self.delegate.on_touch_frame();
        }
    }
    fn cancel_all_touches(&self, tree: &mut SurfaceHierarchy) {
        let entries = std::mem::take(&mut *self.surface_counts.borrow_mut());
        for (surface, entry) in entries {
            tree.remove_surface_observer(surface, entry.observer);
        }
        self.points.borrow_mut().clear();
    }
    /// Seat removes the device after this source destruction callback.
    pub fn shutdown(&self, tree: &mut SurfaceHierarchy) {
        if self.retired.replace(true) {
            return;
        }
        self.delegate.on_touch_destroying(self);
        self.cancel_all_touches(tree);
        self.frame_pending.set(false);
        self.remove_from_seat();
    }
}
impl SurfaceObserver for Touch {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, _: SurfaceId) {
        if self.retired.get() {
            return;
        }
        // Destruction of one touched surface cancels the entire session.
        self.cancel_all_touches(tree);
        self.delegate.on_touch_cancel();
        self.frame_pending.set(false);
    }
}
impl Drop for Touch {
    fn drop(&mut self) {
        // Weak SurfaceHierarchy registrations expire safely if the protocol
        // owner drops without an explicit shutdown.
        if !self.retired.replace(true) {
            self.delegate.on_touch_destroying(self);
            self.remove_from_seat();
        }
    }
}
