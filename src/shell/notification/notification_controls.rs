// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source notification_controls: common glass ink and nonvisual ClearButton
// interaction state. Uses the host's Tween frame clock and Label measurement.
use super::notification_motion::{Tween, out_cubic};
use crate::{
    render::glass::GlassParams,
    shell::shell_data::{glass_fixed, popup_glass},
    toolkit::close_button_style::{CLOSE_BUTTON_BLUR_SIGMA, CLOSE_BUTTON_GLASS_ALPHA},
};
use lawn_toolkit::{
    base::signal::Signal,
    ui::{event::MouseButton, frame_client::FrameClients, geometry::Color},
};
use std::{cell::Cell, rc::Rc, time::Duration};
fn linear(c: u8) -> f64 {
    let c = f64::from(c) / 255.;
    if c <= 0.03928 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}
pub fn ink_is_dark(surface: Color) -> bool {
    let luminance =
        0.2126 * linear(surface.r) + 0.7152 * linear(surface.g) + 0.0722 * linear(surface.b);
    1.05 / (luminance + 0.05) >= 3.
}
pub fn ink_on(surface: Color, alpha: f64) -> Color {
    if ink_is_dark(surface) {
        Color::rgb(0xffffff)
    } else {
        Color::rgb(0)
    }
    .with_alpha(alpha)
}
pub fn rgba(r: f64, g: f64, b: f64, a: f64) -> Color {
    let channel = |v: f64| (v.clamp(0., 1.) * 255.).round() as u8;
    Color {
        r: channel(r),
        g: channel(g),
        b: channel(b),
        a: channel(a),
    }
}
pub fn pill_fill(surface: Color, hovered: bool, pressed: bool) -> Color {
    let a = if ink_is_dark(surface) {
        if pressed {
            0.3
        } else if hovered {
            0.24
        } else {
            0.16
        }
    } else if pressed {
        0.16
    } else if hovered {
        0.12
    } else {
        0.07
    };
    ink_on(surface, a)
}
pub fn close_button_glass(dark: bool) -> GlassParams {
    let mut glass = if dark {
        popup_glass(0.17, 0.17, 0.19, CLOSE_BUTTON_GLASS_ALPHA)
    } else {
        popup_glass(1., 1., 1., CLOSE_BUTTON_GLASS_ALPHA)
    };
    glass.blur_sigma = glass_fixed(CLOSE_BUTTON_BLUR_SIGMA);
    glass
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClearKind {
    CardClose,
    Clear,
}
pub struct ClearButton {
    kind: ClearKind,
    confirm: Cell<bool>,
    armed: Cell<bool>,
    hovered: Cell<bool>,
    pressed: Cell<bool>,
    pub progress: Rc<Tween>,
    pub clicked: Signal<()>,
    pub armed_changed: Signal<()>,
}
impl ClearButton {
    pub fn new(kind: ClearKind, frames: Option<&FrameClients>) -> Self {
        Self {
            kind,
            confirm: Cell::new(kind == ClearKind::Clear),
            armed: Default::default(),
            hovered: Default::default(),
            pressed: Default::default(),
            progress: Tween::new(frames, Duration::from_millis(240), out_cubic),
            clicked: Default::default(),
            armed_changed: Default::default(),
        }
    }
    pub fn is_armed(&self) -> bool {
        self.armed.get()
    }
    pub fn set_confirm(&self, v: bool) {
        self.confirm.set(v);
        if !v {
            self.set_armed(false);
        }
    }
    pub fn set_armed(&self, v: bool) {
        if self.armed.replace(v) != v {
            self.progress.set_target(if v { 1. } else { 0. }, true);
            self.armed_changed.emit(());
        }
    }
    pub fn disarm_unless(&self, visible: bool, contains: bool) {
        if !visible || !contains {
            self.set_armed(false);
        }
    }
    pub fn reset(&self) {
        self.armed.set(false);
        self.hovered.set(false);
        self.pressed.set(false);
        self.progress.snap(0.);
    }
    pub fn button_height(&self) -> f64 {
        if self.kind == ClearKind::Clear {
            28.
        } else {
            22.
        }
    }
    pub fn current_width(&self, label: f64) -> f64 {
        let h = self.button_height();
        h + (label + 20. - h) * self.progress.value()
    }
    pub fn label_opacity(&self) -> f64 {
        ((self.progress.value() - 0.3) / 0.7).max(0.)
    }
    pub fn pointer_enter(&self) {
        self.hovered.set(true);
        if self.kind == ClearKind::Clear {
            self.set_armed(true);
        }
    }
    pub fn pointer_leave(&self) {
        self.hovered.set(false);
        if self.kind == ClearKind::Clear {
            self.set_armed(false);
        }
    }
    pub fn pointer_press(&self, button: MouseButton) {
        if button == MouseButton::Left {
            self.pressed.set(true);
        }
    }
    pub fn pointer_release(&self, inside: bool) {
        if !self.pressed.replace(false) || !inside {
            return;
        }
        if self.confirm.get() && !self.armed.get() {
            self.set_armed(true);
            return;
        }
        self.set_armed(false);
        self.clicked.emit(());
    }
    pub fn enabled_changed(&self, enabled: bool) {
        if !enabled && self.kind == ClearKind::Clear {
            self.set_armed(false);
        }
    }
}
