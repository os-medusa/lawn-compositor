// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use std::{
    f64::consts::PI,
    sync::atomic::{AtomicU64, Ordering},
};
const CRITICAL_TOLERANCE: f64 = 1e-4;
static DURATION_SCALE: AtomicU64 = AtomicU64::new(1f64.to_bits());
pub fn duration_scale() -> f64 {
    f64::from_bits(DURATION_SCALE.load(Ordering::Relaxed))
}
pub fn set_duration_scale(scale: f64) {
    DURATION_SCALE.store(
        if scale.is_finite() && scale > 0. {
            scale.to_bits()
        } else {
            1f64.to_bits()
        },
        Ordering::Relaxed,
    );
}
fn bezier_at(a: f64, b: f64, s: f64) -> f64 {
    3. * a * (1. - s) * (1. - s) * s + 3. * b * (1. - s) * s * s + s * s * s
}
fn bezier_slope(a: f64, b: f64, s: f64) -> f64 {
    3. * a * (1. - s) * (1. - s) + 6. * (b - a) * (1. - s) * s + 3. * (1. - b) * s * s
}
fn bezier_parameter(x1: f64, x2: f64, x: f64) -> f64 {
    let x = x.clamp(0., 1.);
    let (mut low, mut high) = (0., 1.);
    for _ in 0..32 {
        let middle = (low + high) / 2.;
        if bezier_at(x1, x2, middle) < x {
            low = middle;
        } else {
            high = middle;
        }
    }
    (low + high) / 2.
}
pub fn cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    bezier_at(y1, y2, bezier_parameter(x1, x2, x))
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimingCurve {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}
pub const ACCEL_20_DECEL_100: TimingCurve = TimingCurve {
    x1: 0.2,
    y1: 0.,
    x2: 0.,
    y2: 1.,
};
pub const QUICK_START: TimingCurve = TimingCurve {
    x1: 0.2,
    y1: 0.,
    x2: 0.4,
    y2: 1.,
};
const LINEAR: TimingCurve = TimingCurve {
    x1: 1. / 3.,
    y1: 1. / 3.,
    x2: 2. / 3.,
    y2: 2. / 3.,
};
#[derive(Clone, Copy, Debug)]
pub struct Tween {
    start: f64,
    from: f64,
    target: f64,
    duration: f64,
    curve: TimingCurve,
}
impl Default for Tween {
    fn default() -> Self {
        Self {
            start: 0.,
            from: 0.,
            target: 0.,
            duration: 0.,
            curve: ACCEL_20_DECEL_100,
        }
    }
}
impl Tween {
    pub fn new(
        time: f64,
        from: f64,
        target: f64,
        duration_ms: f64,
        velocity: f64,
        curve: TimingCurve,
    ) -> Self {
        let mut tween = Self {
            start: time,
            from,
            target,
            duration: (duration_ms * duration_scale()).max(0.),
            curve,
        };
        let distance = target - from;
        if distance == 0. || tween.duration <= 0. || velocity * distance <= 0. {
            return tween;
        }
        let max_slope = 1. / tween.curve.x1;
        let mut slope = velocity * tween.duration / 1000. / distance;
        if slope > max_slope {
            tween.duration *= max_slope / slope;
            slope = max_slope;
        }
        tween.curve.y1 = tween.curve.x1 * slope;
        tween
    }
    pub(crate) fn linear(time: f64, from: f64, target: f64, duration_ms: f64) -> Self {
        Self::new(time, from, target, duration_ms, 0., LINEAR)
    }
    pub fn value(&self, time: f64) -> f64 {
        if self.is_finished(time) {
            return self.target;
        }
        if time <= self.start {
            return self.from;
        }
        let c = self.curve;
        let progress = (time - self.start) / self.duration;
        let y = if c == LINEAR {
            progress
        } else {
            cubic_bezier(c.x1, c.y1, c.x2, c.y2, progress)
        };
        self.from + (self.target - self.from) * y
    }
    pub fn velocity(&self, time: f64) -> f64 {
        if self.is_finished(time) || time < self.start {
            return 0.;
        }
        let c = self.curve;
        let s = bezier_parameter(c.x1, c.x2, (time - self.start) / self.duration);
        let dx = bezier_slope(c.x1, c.x2, s);
        if dx <= 0. {
            return 0.;
        }
        (self.target - self.from) * bezier_slope(c.y1, c.y2, s) / dx / (self.duration / 1000.)
    }
    pub fn target(&self) -> f64 {
        self.target
    }
    pub fn is_finished(&self, time: f64) -> bool {
        time >= self.start + self.duration
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringParameters {
    pub response: f64,
    pub damping_ratio: f64,
}
impl Default for SpringParameters {
    fn default() -> Self {
        Self {
            response: 0.35,
            damping_ratio: 1.,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    omega: f64,
    zeta: f64,
    start: f64,
    displacement: f64,
    velocity: f64,
    target: f64,
}
impl Default for Spring {
    fn default() -> Self {
        Self::new(SpringParameters::default())
    }
}
impl Spring {
    pub fn new(parameters: SpringParameters) -> Self {
        let response = parameters.response * duration_scale();
        Self {
            omega: if response > 0. {
                2. * PI / response
            } else {
                0.
            },
            zeta: parameters.damping_ratio.max(0.),
            start: 0.,
            displacement: 0.,
            velocity: 0.,
            target: 0.,
        }
    }
    pub fn reset(&mut self, time: f64, value: f64, target: f64, velocity: f64) {
        self.start = time;
        self.target = target;
        self.displacement = value - target;
        self.velocity = velocity;
    }
    pub fn retarget(&mut self, time: f64, target: f64) {
        self.reset(time, self.value(time), target, self.velocity(time));
    }
    fn elapsed(&self, time: f64) -> f64 {
        (time - self.start).max(0.) / 1000.
    }
    fn displacement_at(&self, t: f64) -> f64 {
        let x0 = self.displacement;
        let v0 = self.velocity;
        let w = self.omega;
        if w <= 0. {
            return 0.;
        }
        if (self.zeta - 1.).abs() < CRITICAL_TOLERANCE {
            return (-w * t).exp() * (x0 + (v0 + w * x0) * t);
        }
        if self.zeta < 1. {
            let decay = self.zeta * w;
            let wd = w * (1. - self.zeta * self.zeta).sqrt();
            return (-decay * t).exp()
                * (x0 * (wd * t).cos() + (v0 + decay * x0) / wd * (wd * t).sin());
        }
        let root = (self.zeta * self.zeta - 1.).sqrt();
        let r1 = -w * (self.zeta - root);
        let r2 = -w * (self.zeta + root);
        let c2 = (v0 - r1 * x0) / (r2 - r1);
        let c1 = x0 - c2;
        c1 * (r1 * t).exp() + c2 * (r2 * t).exp()
    }
    fn displacement_velocity(&self, t: f64) -> f64 {
        let x0 = self.displacement;
        let v0 = self.velocity;
        let w = self.omega;
        if w <= 0. {
            return 0.;
        }
        if (self.zeta - 1.).abs() < CRITICAL_TOLERANCE {
            return (-w * t).exp() * (v0 - w * (v0 + w * x0) * t);
        }
        if self.zeta < 1. {
            let decay = self.zeta * w;
            let wd = w * (1. - self.zeta * self.zeta).sqrt();
            return (-decay * t).exp()
                * (v0 * (wd * t).cos() - (w * w * x0 + decay * v0) / wd * (wd * t).sin());
        }
        let root = (self.zeta * self.zeta - 1.).sqrt();
        let r1 = -w * (self.zeta - root);
        let r2 = -w * (self.zeta + root);
        let c2 = (v0 - r1 * x0) / (r2 - r1);
        let c1 = x0 - c2;
        c1 * r1 * (r1 * t).exp() + c2 * r2 * (r2 * t).exp()
    }
    pub fn value(&self, time: f64) -> f64 {
        self.target + self.displacement_at(self.elapsed(time))
    }
    pub fn velocity(&self, time: f64) -> f64 {
        self.displacement_velocity(self.elapsed(time))
    }
    pub fn target(&self) -> f64 {
        self.target
    }
}
pub fn settling_spring(
    time: f64,
    from: f64,
    target: f64,
    mut velocity: f64,
    response: f64,
) -> Spring {
    let omega = 2. * PI / (response * duration_scale());
    let towards = target - from;
    if velocity * towards > 0. && velocity.abs() > omega * towards.abs() {
        velocity = omega * towards;
    }
    let mut spring = Spring::new(SpringParameters {
        response,
        damping_ratio: 1.,
    });
    spring.reset(time, from, target, velocity);
    spring
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_track_matches_original_clamped_opacity_for_out_of_order_samples() {
        let track = Tween::linear(100., 0., 1., 50.);
        for elapsed in (-10..=70).rev() {
            let time = 100. + elapsed as f64;
            let expected = (elapsed as f64 / 50.).clamp(0., 1.);
            assert_eq!(track.value(time), expected);
            assert_eq!(track.is_finished(time), elapsed >= 50);
        }
    }
}
