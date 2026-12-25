// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/system/night_light/night_light_controller_impl.cc
// (ColorTemperatureAnimation, MatrixFromTemperature,
// BlueColorScaleFromTemperature, GreenColorScaleFromTemperature)
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use crate::render::color_transform::ColorTransform;
use lawn_toolkit::base::{event_loop::EventLoop, timer::Timer};
use std::{
    cell::Cell,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};
type Clock = Rc<dyn Fn() -> Instant>;
type Apply = Rc<dyn Fn(ColorTransform)>;
pub struct NightLight {
    apply: Apply,
    clock: Clock,
    timer: Rc<Timer>,
    start: Cell<f64>,
    current: Cell<f64>,
    target: Cell<f64>,
    start_time: Cell<Instant>,
    duration_ms: Cell<i64>,
}
impl NightLight {
    pub fn new(ev: &Rc<EventLoop>, apply: Apply) -> Rc<Self> {
        Self::with_clock(ev, apply, Rc::new(Instant::now))
    }
    pub fn with_clock(ev: &Rc<EventLoop>, apply: Apply, clock: Clock) -> Rc<Self> {
        Rc::new_cyclic(|weak: &Weak<Self>| {
            let timer = Timer::new(ev);
            timer.set_interval(Duration::from_millis(1000 / 15));
            let this = weak.clone();
            timer.on_timeout(move |_| {
                if let Some(this) = this.upgrade() {
                    this.step();
                }
            });
            Self {
                apply,
                start_time: Cell::new(clock()),
                clock,
                timer,
                start: Cell::new(0.),
                current: Cell::new(0.),
                target: Cell::new(0.),
                duration_ms: Cell::new(0),
            }
        })
    }
    pub fn animate_to(&self, strength: f64, duration_ms: i64) {
        self.start.set(self.current.get());
        self.target.set(strength.clamp(0., 1.));
        self.start_time.set((self.clock)());
        self.duration_ms.set(duration_ms);
        if duration_ms > 0 && self.start.get() != self.target.get() {
            let _ = self.timer.start();
            return;
        }
        self.timer.stop();
        self.current.set(self.target.get());
        (self.apply)(Self::transform_for(self.current.get()));
    }
    pub fn strength(&self) -> f64 {
        self.current.get()
    }
    pub fn target(&self) -> f64 {
        self.target.get()
    }
    pub fn is_animating(&self) -> bool {
        self.timer.is_active()
    }
    pub fn transform_for(strength: f64) -> ColorTransform {
        ColorTransform {
            red: 1.,
            green: (1. - 0.5 * strength) as f32,
            blue: (1. - strength) as f32,
        }
    }
    pub fn step_for_testing(&self) {
        self.step();
    }
    fn step(&self) {
        let now = (self.clock)();
        let start = self.start_time.get();
        let elapsed = now.checked_duration_since(start).map_or_else(
            || -start.duration_since(now).as_secs_f64(),
            |duration| duration.as_secs_f64(),
        ) * 1000.;
        let duration = self.duration_ms.get();
        let state = if duration > 0 {
            (elapsed / duration as f64).clamp(0., 1.)
        } else {
            1.
        };
        self.current
            .set(self.start.get() + (self.target.get() - self.start.get()) * state);
        if state >= 1. {
            self.current.set(self.target.get());
            self.timer.stop();
        }
        (self.apply)(Self::transform_for(self.current.get()));
    }
}
