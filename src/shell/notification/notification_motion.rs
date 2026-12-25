// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source notification_motion.{h,cpp}. Toolkit's existing per-window
// FrameClients drives the same easing, including the source restart policy.
use lawn_toolkit::{
    base::signal::Signal,
    ui::frame_client::{FrameClient, FrameClientHandle, FrameClients, FrameControl},
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};
pub const MOTION_DURATION: Duration = Duration::from_millis(380);
pub fn motion_easing(x: f64) -> f64 {
    if x <= 0. {
        return 0.;
    }
    if x >= 1. {
        return 1.;
    }
    let at = |a: f64, b: f64, t: f64| {
        let u = 1. - t;
        3. * u * u * t * a + 3. * u * t * t * b + t * t * t
    };
    let slope = |a: f64, b: f64, t: f64| {
        let u = 1. - t;
        3. * u * u * a + 6. * u * t * (b - a) + 3. * t * t * (1. - b)
    };
    let mut t = x;
    for _ in 0..8 {
        let error = at(0.25, 0.5, t) - x;
        if error.abs() < 1e-7 {
            return at(1., 1., t);
        }
        let d = slope(0.25, 0.5, t);
        if d.abs() < 1e-6 {
            break;
        }
        t -= error / d;
    }
    let (mut low, mut high) = (0., 1.);
    t = x;
    for _ in 0..40 {
        let value = at(0.25, 0.5, t);
        if (value - x).abs() < 1e-7 {
            break;
        }
        if value < x {
            low = t;
        } else {
            high = t;
        }
        t = (low + high) / 2.;
    }
    at(1., 1., t)
}
pub fn out_cubic(p: f64) -> f64 {
    let t = p.clamp(0., 1.) - 1.;
    t * t * t + 1.
}
pub type Easing = fn(f64) -> f64;
pub struct Tween {
    frame: RefCell<Option<FrameClientHandle>>,
    duration: Cell<Duration>,
    easing: Easing,
    value: Cell<f64>,
    from: Cell<f64>,
    to: Cell<f64>,
    start_ns: Cell<u64>,
    pub changed: Signal<()>,
    pub finished: Signal<()>,
}
struct Driver(Weak<Tween>);
impl FrameClient for Driver {
    fn tick(&self, ns: u64, control: &FrameControl) {
        if let Some(t) = self.0.upgrade() {
            t.tick(ns, control);
        } else {
            control.stop_ticking();
        }
    }
}
impl Tween {
    pub fn new(frames: Option<&FrameClients>, duration: Duration, easing: Easing) -> Rc<Self> {
        let t = Rc::new(Self {
            frame: Default::default(),
            duration: Cell::new(duration),
            easing,
            value: Cell::new(0.),
            from: Cell::new(0.),
            to: Cell::new(0.),
            start_ns: Cell::new(0),
            changed: Default::default(),
            finished: Default::default(),
        });
        if let Some(frames) = frames {
            *t.frame.borrow_mut() = Some(frames.add(Driver(Rc::downgrade(&t))));
        }
        t
    }
    pub fn value(&self) -> f64 {
        self.value.get()
    }
    pub fn target(&self) -> f64 {
        self.to.get()
    }
    pub fn set_duration(&self, d: Duration) {
        self.duration.set(d);
    }
    pub fn is_ticking(&self) -> bool {
        self.frame.borrow().as_ref().is_some_and(|f| f.is_ticking())
    }
    pub fn snap(&self, v: f64) {
        if let Some(f) = &*self.frame.borrow() {
            f.stop_ticking();
        }
        self.from.set(v);
        self.to.set(v);
        if self.value.replace(v) != v {
            self.changed.emit(());
        }
    }
    pub fn set_target(&self, target: f64, animate: bool) {
        if !animate || self.duration.get().is_zero() || self.frame.borrow().is_none() {
            self.snap(target);
            return;
        }
        if target == self.to.get() && (self.is_ticking() || self.value.get() == target) {
            return;
        }
        self.from.set(self.value.get());
        self.to.set(target);
        self.start_ns.set(0);
        if let Some(f) = &*self.frame.borrow() {
            if self.from.get() == target {
                f.stop_ticking();
            } else {
                f.start_ticking();
            }
        }
    }
    fn tick(&self, ns: u64, control: &FrameControl) {
        if self.start_ns.get() == 0 {
            self.start_ns.set(ns);
        }
        let p = ((ns.saturating_sub(self.start_ns.get())) as f64
            / 1e9
            / self.duration.get().as_secs_f64())
        .min(1.);
        self.value
            .set(self.from.get() + (self.to.get() - self.from.get()) * (self.easing)(p));
        if p >= 1. {
            self.value.set(self.to.get());
            control.stop_ticking();
        }
        self.changed.emit(());
        if p >= 1. {
            self.finished.emit(());
        }
    }
}
