// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use std::f64::consts::PI;
// Original DockPresentation::kFrameIntervalMs, shared dock frame interval.
pub use super::dock_presentation::FRAME_INTERVAL_MS;
const SETTLED_TIME_CONSTANTS: f64 = 6.64;
const OFFSET_SNAP: f64 = 1e-2;

// Original closed-form critically damped spring. Unlike scene::motion::Spring
// this dock-specific source timing is not stretched by the global animation
// duration scale; preserve its exact step/settle behavior.
fn spring(
    value: &mut f64,
    velocity: &mut f64,
    target: f64,
    settle_ms: f64,
    seconds: f64,
    snap: f64,
) {
    let rate = SETTLED_TIME_CONSTANTS / (settle_ms / 1000.);
    let error = *value - target;
    let drive = *velocity + rate * error;
    let decay = (-rate * seconds).exp();
    *value = target + (error + drive * seconds) * decay;
    *velocity = (*velocity - rate * drive * seconds) * decay;
    if (*value - target).abs() < snap && velocity.abs() < snap * rate {
        *value = target;
        *velocity = 0.;
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct DockMagnification {
    focus: f64,
    radius: f64,
    height: f64,
}
impl DockMagnification {
    pub const RADIUS_SLOTS: f64 = 3.5;
    pub fn new(focus: f64, amount: f64, peak: f64, slot: f64) -> Self {
        let radius = Self::RADIUS_SLOTS * slot;
        let mut result = Self {
            focus,
            radius,
            height: 0.,
        };
        if amount <= 0. || peak <= 1. || slot <= 0. {
            return result;
        }
        let half = PI * slot / (2. * radius);
        let average = (1. + half.sin() / half) / 2.;
        result.height = amount.min(1.) * (peak - 1.) / average;
        result
    }
    pub fn is_identity(self) -> bool {
        self.height == 0.
    }
    pub fn map(self, position: f64) -> f64 {
        if self.is_identity() {
            position
        } else {
            position + self.displacement(position - self.focus)
        }
    }
    pub fn expansion(self) -> f64 {
        self.height * self.radius
    }
    fn displacement(self, offset: f64) -> f64 {
        if offset >= self.radius {
            return self.height * self.radius / 2.;
        }
        if offset <= -self.radius {
            return -self.height * self.radius / 2.;
        }
        self.height * (offset / 2. + self.radius / (2. * PI) * (PI * offset / self.radius).sin())
    }
}
#[derive(Clone, Copy, Debug)]
pub struct DockMagnifier {
    enabled: bool,
    tracking: bool,
    held: bool,
    suppressed: bool,
    pointer: f64,
    offset: f64,
    offset_velocity: f64,
    held_focus: f64,
    progress: f64,
    target: f64,
    last_ms: f64,
}
impl Default for DockMagnifier {
    fn default() -> Self {
        Self {
            enabled: false,
            tracking: false,
            held: false,
            suppressed: false,
            pointer: 0.,
            offset: 0.,
            offset_velocity: 0.,
            held_focus: 0.,
            progress: 0.,
            target: 0.,
            last_ms: -1.,
        }
    }
}
impl DockMagnifier {
    pub const AMOUNT_RAMP_MS: f64 = 140.;
    pub const FOCUS_SETTLE_MS: f64 = 120.;
    pub fn set_enabled(&mut self, enabled: bool) {
        if enabled == self.enabled {
            return;
        }
        self.enabled = enabled;
        if enabled {
            return;
        }
        self.tracking = false;
        self.held = false;
        self.suppressed = false;
        self.offset = 0.;
        self.offset_velocity = 0.;
        self.progress = 0.;
        self.target = 0.;
        self.last_ms = -1.;
    }
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }
    pub fn is_tracking(&self) -> bool {
        self.tracking
    }
    pub fn is_held(&self) -> bool {
        self.held
    }
    pub fn is_suppressed(&self) -> bool {
        self.suppressed
    }
    pub fn amount(&self) -> f64 {
        self.progress * self.progress * (3. - 2. * self.progress)
    }
    pub fn focus(&self) -> f64 {
        if self.held {
            self.held_focus
        } else {
            self.pointer + self.offset
        }
    }
    pub fn track(&mut self, along: f64) -> bool {
        if !self.enabled || self.held || self.suppressed {
            return false;
        }
        if self.tracking && along == self.pointer {
            return false;
        }
        if !self.tracking {
            self.offset = if self.amount() > 0. {
                self.focus() - along
            } else {
                0.
            };
            self.offset_velocity = 0.;
            self.tracking = true;
        }
        self.pointer = along;
        self.update_target();
        true
    }
    pub fn leave(&mut self) -> bool {
        if !self.tracking || self.held || self.suppressed {
            return false;
        }
        self.tracking = false;
        self.freeze_focus();
        self.update_target();
        true
    }
    pub fn set_held(&mut self, held: bool) {
        if held == self.held || !self.enabled {
            return;
        }
        if held {
            self.held_focus = self.focus();
            self.held = true;
            return;
        }
        self.held = false;
        self.tracking = false;
        self.pointer = self.held_focus;
        self.offset = 0.;
        self.offset_velocity = 0.;
        self.update_target();
    }
    pub fn set_suppressed(&mut self, suppressed: bool) {
        if suppressed == self.suppressed || !self.enabled {
            return;
        }
        self.suppressed = suppressed;
        if suppressed {
            self.tracking = false;
            self.freeze_focus();
        }
        self.update_target();
    }
    fn freeze_focus(&mut self) {
        self.pointer = self.focus();
        self.offset = 0.;
        self.offset_velocity = 0.;
    }
    fn update_target(&mut self) {
        if !self.held {
            self.target = if self.enabled && self.tracking && !self.suppressed {
                1.
            } else {
                0.
            };
        }
    }
    pub fn stop(&mut self) {
        self.last_ms = -1.;
    }
    pub fn advance(&mut self, now_ms: f64) {
        let elapsed_ms = if self.last_ms < 0. {
            FRAME_INTERVAL_MS
        } else {
            (now_ms - self.last_ms).clamp(0., FRAME_INTERVAL_MS)
        };
        self.last_ms = now_ms;
        let step = elapsed_ms / Self::AMOUNT_RAMP_MS;
        self.progress = if self.target > self.progress {
            (self.progress + step).min(self.target)
        } else {
            (self.progress - step).max(self.target)
        };
        if !self.held {
            spring(
                &mut self.offset,
                &mut self.offset_velocity,
                0.,
                Self::FOCUS_SETTLE_MS,
                elapsed_ms / 1000.,
                OFFSET_SNAP,
            );
        }
    }
    pub fn is_moving(&self) -> bool {
        self.progress != self.target
            || (!self.held && (self.offset != 0. || self.offset_velocity != 0.))
    }
}
