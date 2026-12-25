// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source LevelTrack: existing Toolkit per-window animation and geometry.
use lawn_toolkit::{
    base::signal::Signal,
    ui::{
        animation::{Animation, Easing},
        frame_client::{FrameClient, FrameClientHandle, FrameClients, FrameControl},
        geometry::{Color, RectF, SizeF},
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};
pub const LINE_THICKNESS: f64 = 4.;
pub const LINE_KNOB_WIDTH: f64 = 18.;
pub const LINE_KNOB_HEIGHT: f64 = 12.;
pub const ICON_SIZE: f64 = 14.;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LineColors {
    pub track: Option<Color>,
    pub knob: Option<Color>,
    pub knob_shadow: Option<Color>,
}
pub struct LevelTrack {
    target: Cell<f64>,
    drawn: Cell<f64>,
    from: Cell<f64>,
    animated: Cell<bool>,
    sunken: Cell<bool>,
    dark: Cell<Option<bool>>,
    knob: Cell<f64>,
    line: Cell<bool>,
    line_fill: Cell<Option<Color>>,
    line_colors: Cell<LineColors>,
    held: Cell<f64>,
    icon: RefCell<String>,
    size: Cell<SizeF>,
    scale: Cell<f64>,
    animation: RefCell<Animation>,
    frame: RefCell<Option<FrameClientHandle>>,
    pub changed: Signal<()>,
}
struct Driver(Weak<LevelTrack>);
impl FrameClient for Driver {
    fn tick(&self, ns: u64, control: &FrameControl) {
        if let Some(track) = self.0.upgrade() {
            let (t, running) = {
                let mut a = track.animation.borrow_mut();
                let t = a.tick(ns);
                (t, a.is_running())
            };
            if let Some(t) = t {
                track
                    .drawn
                    .set(track.from.get() + (track.target.get() - track.from.get()) * t);
                track.changed.emit(());
            }
            if !running {
                control.stop_ticking();
            }
        } else {
            control.stop_ticking();
        }
    }
}
impl LevelTrack {
    pub fn new(frames: Option<&FrameClients>) -> Rc<Self> {
        let mut a = Animation::new();
        a.duration = Duration::from_millis(120);
        a.easing = Easing::OutCubic;
        let t = Rc::new(Self {
            target: Default::default(),
            drawn: Default::default(),
            from: Default::default(),
            animated: Default::default(),
            sunken: Default::default(),
            dark: Default::default(),
            knob: Cell::new(1.),
            line: Default::default(),
            line_fill: Default::default(),
            line_colors: Default::default(),
            held: Default::default(),
            icon: Default::default(),
            size: Default::default(),
            scale: Cell::new(1.),
            animation: RefCell::new(a),
            frame: Default::default(),
            changed: Default::default(),
        });
        if let Some(f) = frames {
            *t.frame.borrow_mut() = Some(f.add(Driver(Rc::downgrade(&t))));
        }
        t
    }
    pub fn position(&self) -> f64 {
        self.target.get()
    }
    pub fn drawn_position(&self) -> f64 {
        self.drawn.get()
    }
    pub fn set_animated(&self, v: bool) {
        self.animated.set(v);
    }
    pub fn set_position(&self, v: f64) {
        let v = v.clamp(0., 1.);
        if self.target.replace(v) == v {
            return;
        }
        if !self.animated.get() || self.frame.borrow().is_none() {
            self.animation.borrow_mut().stop();
            if let Some(f) = self.frame.borrow().as_ref() {
                f.stop_ticking();
            }
            self.drawn.set(v);
            self.changed.emit(());
            return;
        }
        self.from.set(self.drawn.get());
        self.animation.borrow_mut().start();
        if let Some(f) = self.frame.borrow().as_ref() {
            f.start_ticking();
        }
    }
    pub fn icon(&self) -> String {
        self.icon.borrow().clone()
    }
    pub fn set_icon(&self, v: String) {
        if *self.icon.borrow() != v {
            self.icon.replace(v);
            self.changed.emit(());
        }
    }
    pub fn set_geometry(&self, size: SizeF, scale: f64) {
        self.size.set(size);
        self.scale.set(if scale > 0. { scale } else { 1. });
    }
    pub fn set_sunken(&self, v: bool) {
        if self.sunken.replace(v) != v {
            self.changed.emit(());
        }
    }
    pub fn set_dark(&self, v: Option<bool>) {
        if self.dark.replace(v) != v {
            self.changed.emit(());
        }
    }
    pub fn set_knob_opacity(&self, v: f64) {
        let v = v.clamp(0., 1.);
        if self.knob.replace(v) != v {
            self.changed.emit(());
        }
    }
    pub fn knob_opacity(&self) -> f64 {
        self.knob.get()
    }
    pub fn set_line(&self, v: bool) {
        if self.line.replace(v) != v {
            self.changed.emit(());
        }
    }
    pub fn is_line(&self) -> bool {
        self.line.get()
    }
    pub fn set_line_fill(&self, color: Color) {
        if self.line_fill.replace(Some(color)) != Some(color) {
            self.changed.emit(());
        }
    }
    pub fn set_line_colors(&self, colors: LineColors) {
        if self.line_colors.replace(colors) != colors && self.line.get() {
            self.changed.emit(());
        }
    }
    pub fn set_held(&self, v: f64) {
        let v = v.clamp(0., 1.);
        if self.held.replace(v) != v && self.line.get() {
            self.changed.emit(());
        }
    }
    pub fn fill_end(&self, p: f64) -> f64 {
        let s = self.size.get();
        if !self.line.get() {
            return s.height + (s.width - s.height) * p;
        }
        let scale = self.scale.get();
        ((s.width * p * scale).round() / scale).clamp(0., s.width.max(0.))
    }
    pub fn knob_rect(&self) -> RectF {
        let s = self.size.get();
        if self.line.get() {
            RectF {
                x: (self.fill_end(self.drawn.get()) - LINE_KNOB_WIDTH / 2.)
                    .clamp(0., (s.width - LINE_KNOB_WIDTH).max(0.)),
                y: (s.height - LINE_KNOB_HEIGHT) / 2.,
                width: LINE_KNOB_WIDTH,
                height: LINE_KNOB_HEIGHT,
            }
        } else {
            RectF {
                x: (s.width - s.height) * self.drawn.get(),
                y: 0.,
                width: s.height,
                height: s.height,
            }
        }
    }
}
