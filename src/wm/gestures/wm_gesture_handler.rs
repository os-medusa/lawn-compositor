// Copyright 2013 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: ash/wm/gestures/wm_gesture_handler.cc
// Revision: 8abbac30b9cf2fe976422c58c000c94685648b65
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    input::{
        gesture_filter::GestureFilter,
        pointer_gesture_delegate::{GestureType, GestureUpdate},
        types::Timestamp,
    },
    wm::desks::DesksController,
};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};
const MOVE_MM: f64 = 2.;
const CATCH_UP_RATIO: f64 = 2.;
const SWIPE_PER_DESK_MM: f64 = 80.;
const OVERVIEW_SWIPE_MM: f64 = 50.;
pub const MM_PER_UNACCELERATED_UNIT: f64 = 25.4 / 1000. / (0.9 * 0.2968);
pub trait OverviewSwipe {
    fn is_transitioning(&self) -> bool;
    fn complete_transition(&self, t: &mut SurfaceHierarchy);
    fn start_swipe(&self, t: &mut SurfaceHierarchy, upward: bool) -> bool;
    fn update_swipe(&self, t: &mut SurfaceHierarchy, delta: f64, time_ms: f64);
    fn end_swipe(&self, t: &mut SurfaceHierarchy, time_ms: f64);
}
#[derive(Default)]
struct Scroll {
    x: f64,
    y: f64,
    horizontal: bool,
    vertical: bool,
    owed: f64,
    travel: f64,
    time: f64,
    ignored: bool,
}
impl Scroll {
    fn catch_up(&mut self, delta: f64) -> f64 {
        let owed = self.owed;
        if owed == 0. || delta * owed <= 0. {
            return delta;
        }
        let length = CATCH_UP_RATIO * owed.abs();
        let made_up = |travel: f64| {
            let left = 1. - travel.min(length) / length;
            owed * (1. - left * left)
        };
        let before = made_up(self.travel);
        self.travel += delta.abs();
        delta + made_up(self.travel) - before
    }
}
fn millis(ts: Timestamp) -> f64 {
    ts as f64 / 1e6
}
pub struct WmGestureHandler {
    desks: Weak<DesksController>,
    tree: SurfaceDispatcher,
    dragging: Option<Rc<dyn Fn() -> bool>>,
    overview: Option<Weak<dyn OverviewSwipe>>,
    warm_up: RefCell<Option<Rc<dyn Fn()>>>,
    scroll: RefCell<Rc<RefCell<Scroll>>>,
}
impl WmGestureHandler {
    pub fn new(
        desks: &Rc<DesksController>,
        tree: SurfaceDispatcher,
        dragging: Option<Rc<dyn Fn() -> bool>>,
        overview: Option<&Rc<dyn OverviewSwipe>>,
    ) -> Rc<Self> {
        Rc::new(Self {
            desks: Rc::downgrade(desks),
            tree,
            dragging,
            overview: overview.map(Rc::downgrade),
            warm_up: Default::default(),
            scroll: Default::default(),
        })
    }
    pub fn set_warm_up(&self, f: Option<Rc<dyn Fn()>>) {
        self.warm_up.replace(f);
    }
}
impl GestureFilter for WmGestureHandler {
    fn claim_gesture(&self, ts: Timestamp, kind: GestureType, fingers: u32) -> bool {
        if kind != GestureType::Swipe || fingers != 3 {
            return false;
        }
        let ignored = self.dragging.as_ref().is_some_and(|f| f());
        self.scroll.replace(Rc::new(RefCell::new(Scroll {
            time: millis(ts),
            ignored,
            ..Default::default()
        })));
        if !ignored {
            let f = self.warm_up.borrow().clone();
            if let Some(f) = f {
                f();
            }
        }
        true
    }
    fn on_gesture_update(&self, ts: Timestamp, update: &GestureUpdate) {
        let (Some(d), data) = (self.desks.upgrade(), self.scroll.borrow().clone()) else {
            return;
        };
        let dragging = self.dragging.clone();
        let overview = self.overview.as_ref().and_then(Weak::upgrade);
        let time = millis(ts);
        let delta = update.unaccelerated_delta * MM_PER_UNACCELERATED_UNIT;
        // The Wayland/seat path may own the live hierarchy during delivery. Queue on
        // the same dispatcher in that case; otherwise the mutation runs synchronously.
        self.tree.mutate_when_idle(move |t| {
            let mut s = data.borrow_mut();
            if s.ignored {
                return;
            }
            let prev = std::mem::replace(&mut s.time, time);
            s.x += delta.x;
            s.y += delta.y;
            if s.horizontal {
                let dx = s.catch_up(delta.x) / SWIPE_PER_DESK_MM;
                drop(s);
                d.update_swipe_animation(t, dx, time);
                return;
            }
            if s.vertical {
                if let Some(o) = overview {
                    let dy = -s.catch_up(delta.y) / OVERVIEW_SWIPE_MM;
                    drop(s);
                    o.update_swipe(t, dy, time);
                }
                return;
            }
            let x = s.x.abs();
            let y = s.y.abs();
            if x.max(y) <= MOVE_MM {
                return;
            }
            if dragging.is_some_and(|f| f()) {
                s.ignored = true;
                return;
            }
            if y > x {
                let Some(o) = overview else {
                    s.ignored = true;
                    return;
                };
                let up = s.y < 0.;
                drop(s);
                if !o.start_swipe(t, up) {
                    data.borrow_mut().ignored = true;
                    return;
                }
                let mut s = data.borrow_mut();
                s.vertical = true;
                s.owed = s.y - delta.y;
                let dy = -s.catch_up(delta.y) / OVERVIEW_SWIPE_MM;
                drop(s);
                o.update_swipe(t, 0., prev);
                o.update_swipe(t, dy, time);
                return;
            }
            let left = s.x > 0.;
            drop(s);
            if let Some(o) = overview.filter(|o| o.is_transitioning()) {
                o.complete_transition(t);
            }
            if !d.start_swipe_animation(t, left) {
                data.borrow_mut().ignored = true;
                return;
            }
            let mut s = data.borrow_mut();
            s.horizontal = true;
            s.owed = s.x - delta.x;
            let dx = s.catch_up(delta.x) / SWIPE_PER_DESK_MM;
            drop(s);
            d.update_swipe_animation(t, 0., prev);
            d.update_swipe_animation(t, dx, time);
        });
    }
    fn on_gesture_end(&self, ts: Timestamp, _cancelled: bool) {
        let data = self.scroll.replace(Default::default());
        let d = self.desks.upgrade();
        let o = self.overview.as_ref().and_then(Weak::upgrade);
        self.tree.mutate_when_idle(move |t| {
            let s = data.borrow();
            if s.horizontal {
                if let Some(d) = d {
                    d.end_swipe_animation(t, millis(ts));
                }
            }
            if s.vertical {
                if let Some(o) = o {
                    o.end_swipe(t, millis(ts));
                }
            }
        });
    }
}
