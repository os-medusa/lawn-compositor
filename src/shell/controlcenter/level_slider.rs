// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::base::{event_loop::EventLoop, signal::Signal, timer::Timer};
use std::{cell::Cell, rc::Rc, time::Duration};
pub struct LevelSlider {
    from: Cell<f64>,
    to: Cell<f64>,
    step: Cell<f64>,
    value: Cell<f64>,
    visual: Cell<f64>,
    pressed: Cell<bool>,
    settling: Cell<bool>,
    gliding: Cell<bool>,
    glides: Cell<bool>,
    line: Cell<bool>,
    enabled: Cell<bool>,
    settle: Rc<Timer>,
    pub moved: Signal<f64>,
    pub changed: Signal<()>,
    pub pressed_changed: Signal<()>,
}
impl LevelSlider {
    pub fn new(ev: &Rc<EventLoop>) -> Rc<Self> {
        let this = Rc::new(Self {
            from: Cell::new(0.),
            to: Cell::new(1.),
            step: Cell::new(0.),
            value: Cell::new(0.),
            visual: Cell::new(0.),
            pressed: Cell::new(false),
            settling: Cell::new(false),
            gliding: Cell::new(false),
            glides: Cell::new(false),
            line: Cell::new(false),
            enabled: Cell::new(true),
            settle: Timer::new(ev),
            moved: Default::default(),
            changed: Default::default(),
            pressed_changed: Default::default(),
        });
        this.settle.set_single_shot(true);
        this.settle.set_interval(Duration::from_millis(300));
        let weak = Rc::downgrade(&this);
        this.settle.on_timeout(move |_| {
            if let Some(s) = weak.upgrade() {
                s.finish_settling();
            }
        });
        this
    }
    pub fn set_range(&self, from: f64, to: f64, step: f64) {
        if from.is_finite() && to.is_finite() && step.is_finite() {
            self.from.set(from);
            self.to.set(to);
            self.step.set(step);
            self.changed.emit(());
        }
    }
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.set(enabled);
    }
    pub fn set_line(&self, line: bool) {
        self.line.set(line);
    }
    pub fn set_glides(&self, value: bool) {
        self.glides.set(value);
    }
    pub fn set_value(&self, value: f64) {
        if !value.is_finite() {
            return;
        }
        self.value.set(value);
        if !self.pressed.get() && !self.settling.get() {
            self.set_visual(value);
        }
    }
    pub fn value(&self) -> f64 {
        self.value.get()
    }
    pub fn visual_value(&self) -> f64 {
        self.visual.get()
    }
    pub fn pressed(&self) -> bool {
        self.pressed.get()
    }
    pub fn position(&self) -> f64 {
        if self.to.get() > self.from.get() {
            ((self.visual.get() - self.from.get()) / (self.to.get() - self.from.get()))
                .clamp(0., 1.)
        } else {
            0.
        }
    }
    pub fn animated(&self) -> bool {
        (self.gliding.get() || self.glides.get()) && !self.pressed.get()
    }
    fn set_visual(&self, v: f64) {
        self.visual.set(v);
        self.changed.emit(());
    }
    fn set_from_fraction(&self, fraction: f64) {
        if !fraction.is_finite() {
            return;
        }
        let from = self.from.get();
        let to = self.to.get();
        let step = self.step.get();
        let mut v = from + fraction.clamp(0., 1.) * (to - from);
        if step > 0. {
            v = from + ((v - from) / step).round() * step;
        }
        v = v.clamp(from.min(to), from.max(to));
        if v == self.visual.get() {
            return;
        }
        self.settling.set(true);
        self.set_visual(v);
        let _ = self.settle.start();
        self.moved.emit(v);
    }
    fn drag_to(&self, x: f64, width: f64, height: f64) {
        if self.line.get() {
            if width > 0. {
                self.set_from_fraction(x / width);
            }
        } else {
            let travel = width - height;
            if travel > 0. {
                self.set_from_fraction((x - height / 2.) / travel);
            }
        }
    }
    pub fn press(&self, x: f64, width: f64, height: f64) {
        if !self.enabled.get() {
            return;
        }
        if !self.pressed.replace(true) {
            self.pressed_changed.emit(());
        }
        self.drag_to(x, width, height);
    }
    pub fn drag(&self, x: f64, width: f64, height: f64) {
        if self.pressed.get() {
            self.drag_to(x, width, height);
        }
    }
    pub fn release(&self) {
        if self.pressed.replace(false) {
            self.pressed_changed.emit(());
            if !self.settling.get() {
                self.set_visual(self.value.get());
            }
        }
    }
    pub fn cancel_press(&self) {
        self.release();
    }
    pub fn wheel(&self, delta_x: f64, delta_y: f64, value120_x: f64, value120_y: f64) {
        let length = self.to.get() - self.from.get();
        if length == 0. || !self.enabled.get() {
            return;
        }
        let step = if self.step.get() > 0. {
            self.step.get()
        } else {
            length / 20.
        };
        let y = if value120_y != 0. {
            -value120_y
        } else {
            -delta_y * 12.
        };
        let x = if value120_x != 0. {
            -value120_x
        } else {
            -delta_x * 12.
        };
        let notches = if y != 0. { y } else { -x };
        self.gliding.set(true);
        self.set_from_fraction(self.position() + notches / 120. * step * 5. / length);
    }
    fn finish_settling(&self) {
        self.settling.set(false);
        self.gliding.set(false);
        if !self.pressed.get() {
            self.set_visual(self.value.get());
        }
    }
}
/// The held knob lens uses the existing compositor's backdrop capture. No
/// texture generation, shader, new renderer, or GPU copy path is added.
use crate::render::{
    damage::lens_bend,
    glass::{BackdropItem, GlassParams},
};
use lawn_toolkit::base::geometry::RectF;
pub const LIFT_DURATION_MS: u64 = 150;
pub const LIFTED_SCALE: f64 = 1.5;
pub const LINE_LIFTED_SCALE: f64 = 1.6;
pub fn knob_glass_params(side: f64) -> GlassParams {
    let bevel = (side / 2.) as f32;
    let mut glass = GlassParams {
        enabled: true,
        ignores_opaque_backdrop: true,
        blur_sigma: 0.,
        bevel,
        depth: (f64::from(bevel) * 16. / 14.) as f32,
        displacement: 10.,
        chroma: 0.02,
        saturation: 1.,
        rim: 1.,
        tint_alpha: 0.,
        ..Default::default()
    };
    glass.sample_reach = lens_bend(&glass).ceil() as f32 + 2.;
    glass
}
pub fn knob_glass(
    knob: RectF,
    line: bool,
    lift: f64,
    knob_opacity: f64,
    visible: bool,
) -> Option<BackdropItem> {
    if lift <= 0. || !visible {
        return None;
    }
    let lifted = if line {
        LINE_LIFTED_SCALE
    } else {
        LIFTED_SCALE
    };
    let grow = 1. + (lifted - 1.) * lift;
    let width = knob.width() * grow;
    let height = knob.height() * grow;
    Some(BackdropItem {
        rect: RectF::new(
            knob.x() + (knob.width() - width) / 2.,
            knob.y() + (knob.height() - height) / 2.,
            width,
            height,
        ),
        radius: height / 2.,
        circular: true,
        opacity: (lift * if line { knob_opacity } else { 1. }) as f32,
        glass: Some(knob_glass_params(knob.height() * lifted)),
        ..Default::default()
    })
}
