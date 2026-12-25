// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Original LaunchpadTween/Spring numerical drivers. Frame times supplied
//! by the native host; never makes a hidden fake window or animation clock.
pub fn linear(t: f64) -> f64 {
    t
}
pub fn out_cubic(t: f64) -> f64 {
    (t - 1.).powi(3) + 1.
}
pub fn out_back(t: f64) -> f64 {
    let u = t - 1.;
    u * u * ((1.70158 + 1.) * u + 1.70158) + 1.
}
pub fn in_out_quad(t: f64) -> f64 {
    if t < 0.5 {
        2. * t * t
    } else {
        -2. * t * t + 4. * t - 1.
    }
}
#[derive(Clone, Copy)]
pub struct Tween {
    value: f64,
    from: f64,
    to: f64,
    duration: f64,
    curve: fn(f64) -> f64,
    running: bool,
    elapsed: f64,
}
impl Default for Tween {
    fn default() -> Self {
        Self {
            value: 0.,
            from: 0.,
            to: 0.,
            duration: 0.,
            curve: linear,
            running: false,
            elapsed: 0.,
        }
    }
}
impl Tween {
    pub fn value(&self) -> f64 {
        self.value
    }
    pub fn target(&self) -> f64 {
        self.to
    }
    pub fn running(&self) -> bool {
        self.running
    }
    pub fn start(
        &mut self,
        from: f64,
        to: f64,
        duration_ms: f64,
        curve: fn(f64) -> f64,
        animate: bool,
    ) {
        *self = Self {
            value: from,
            from,
            to,
            duration: duration_ms,
            curve,
            running: animate && duration_ms > 0.,
            elapsed: 0.,
        };
        if !self.running {
            self.finish();
        }
    }
    pub fn tick(&mut self, delta_ms: f64) -> f64 {
        if !self.running {
            return self.value;
        }
        self.elapsed += delta_ms.max(0.);
        let t = (self.elapsed / self.duration).min(1.);
        if t >= 1. {
            self.finish();
        } else {
            self.value = self.from + (self.to - self.from) * (self.curve)(t);
        }
        self.value
    }
    pub fn finish(&mut self) {
        self.running = false;
        self.value = self.to;
    }
    pub fn stop(&mut self) {
        self.running = false;
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct Spring {
    value: f64,
    velocity: f64,
    to: f64,
    running: bool,
    last_ns: Option<u64>,
}
impl Spring {
    const FREQUENCY: f64 = std::f64::consts::TAU / 0.25;
    pub fn value(&self) -> f64 {
        self.value
    }
    pub fn target(&self) -> f64 {
        self.to
    }
    pub fn running(&self) -> bool {
        self.running
    }
    pub fn start(&mut self, from: f64, to: f64, animate: bool) {
        self.value = from;
        self.to = to;
        if !animate {
            self.finish();
            return;
        }
        if !self.running {
            self.running = true;
            self.last_ns = None;
        }
    }
    pub fn tick(&mut self, frame_ns: u64) -> f64 {
        if !self.running {
            return self.value;
        }
        let seconds = self
            .last_ns
            .replace(frame_ns)
            .map_or(1. / 60., |last| frame_ns.saturating_sub(last) as f64 / 1e9);
        let offset = self.value - self.to;
        let coeff = self.velocity + Self::FREQUENCY * offset;
        let decay = (-Self::FREQUENCY * seconds).exp();
        let next = (offset + coeff * seconds) * decay;
        self.velocity = (self.velocity - Self::FREQUENCY * coeff * seconds) * decay;
        if next.abs() < 0.1 && self.velocity.abs() < 5. {
            self.finish();
        } else {
            self.value = self.to + next;
        }
        self.value
    }
    pub fn stop(&mut self) {
        self.running = false;
        self.velocity = 0.;
        self.last_ns = None;
    }
    pub fn finish(&mut self) {
        self.stop();
        self.value = self.to;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hidden_tween_finishes_and_spring_retarget_preserves_velocity() {
        let mut t = Tween::default();
        t.start(0., 10., 200., linear, false);
        assert!(!t.running());
        assert_eq!(t.value(), 10.);
        t.start(10., 20., 200., in_out_quad, true);
        assert_eq!(t.tick(100.), 15.);
        t.finish();
        assert_eq!(t.value(), 20.);
        let mut s = Spring::default();
        s.start(0., 100., true);
        s.tick(100_000_000);
        s.tick(116_666_667);
        assert!(s.value() > 0. && s.value() < 100.);
        let a = s.value();
        let speed = s.velocity;
        s.start(a, 30., true);
        assert_eq!(s.velocity, speed);
        for i in 8..120 {
            s.tick(i * 16_666_667);
        }
        assert!(!s.running());
        assert_eq!(s.value(), 30.);
    }
}
