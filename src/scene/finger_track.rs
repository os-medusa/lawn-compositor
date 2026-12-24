// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use std::collections::VecDeque;
#[derive(Clone, Copy, Debug, Default)]
pub struct Sample {
    pub time_ms: f64,
    pub position: f64,
}
#[derive(Default)]
pub struct FingerTrack {
    samples: VecDeque<Sample>,
}
impl FingerTrack {
    pub const RESAMPLE_LATENCY_MS: f64 = 5.;
    pub const RESAMPLE_MAX_PREDICTION_MS: f64 = 8.;
    pub const RESAMPLE_MIN_DELTA_MS: f64 = 2.;
    pub const VELOCITY_HORIZON_MS: f64 = 100.;
    pub const ASSUME_MOVE_STOPPED_MS: f64 = 40.;
    pub const ASSUME_RELEASE_STOPPED_MS: f64 = 80.;
    pub fn add(&mut self, mut time_ms: f64, position: f64) {
        if let Some(last) = self.samples.back() {
            time_ms = time_ms.max(last.time_ms);
        }
        self.samples.push_back(Sample { time_ms, position });
        while self.samples.len() > 2
            && time_ms - self.samples[0].time_ms > Self::VELOCITY_HORIZON_MS * 2.
        {
            self.samples.pop_front();
        }
    }
    pub fn clear(&mut self) {
        self.samples.clear();
    }
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }
    pub fn shift(&mut self, by: f64) {
        for s in &mut self.samples {
            s.position += by;
        }
    }
    /// Requires at least one sample, as in the source.
    pub fn position(&self, time: f64) -> f64 {
        let after = self.samples.partition_point(|s| s.time_ms <= time);
        if after == 0 {
            return self.samples[0].position;
        }
        let lerp = |a: Sample, b: Sample, time: f64| {
            let dt = b.time_ms - a.time_ms;
            if dt > 0. {
                a.position + (b.position - a.position) * (time - a.time_ms) / dt
            } else {
                b.position
            }
        };
        if after < self.samples.len() {
            return lerp(self.samples[after - 1], self.samples[after], time);
        }
        let newest = *self.samples.back().expect("sample");
        if self.samples.len() < 2 {
            return newest.position;
        }
        let previous = self.samples[self.samples.len() - 2];
        let dt = newest.time_ms - previous.time_ms;
        if dt < Self::RESAMPLE_MIN_DELTA_MS {
            return newest.position;
        }
        lerp(
            previous,
            newest,
            time.min(newest.time_ms + Self::RESAMPLE_MAX_PREDICTION_MS.min(dt / 2.)),
        )
    }
    pub fn release_velocity(&self, release_time_ms: f64) -> f64 {
        if self.samples.len() < 2
            || release_time_ms - self.samples.back().unwrap().time_ms
                > Self::ASSUME_RELEASE_STOPPED_MS
        {
            return 0.;
        }
        let newest = self.samples.back().unwrap().time_ms;
        let mut first = self.samples.len() - 1;
        while first > 0 {
            let previous = self.samples[first - 1];
            if newest - previous.time_ms > Self::VELOCITY_HORIZON_MS
                || self.samples[first].time_ms - previous.time_ms > Self::ASSUME_MOVE_STOPPED_MS
            {
                break;
            }
            first -= 1;
        }
        let count = (self.samples.len() - first) as f64;
        if count < 2. {
            return 0.;
        }
        let (mut mean_t, mut mean_p) = (0., 0.);
        for s in self.samples.iter().skip(first) {
            mean_t += s.time_ms / count;
            mean_p += s.position / count;
        }
        let (mut covariance, mut variance) = (0., 0.);
        for s in self.samples.iter().skip(first) {
            covariance += (s.time_ms - mean_t) * (s.position - mean_p);
            variance += (s.time_ms - mean_t) * (s.time_ms - mean_t);
        }
        if variance > 1e-6 {
            covariance / variance * 1000.
        } else {
            0.
        }
    }
    pub fn recent_velocity(&self) -> Option<f64> {
        if self.samples.len() < 2 {
            return None;
        }
        let newest = *self.samples.back().unwrap();
        let recent = self.samples[self.samples.len() - self.samples.len().min(3)];
        let dt = newest.time_ms - recent.time_ms;
        (dt >= Self::RESAMPLE_MIN_DELTA_MS)
            .then(|| (newest.position - recent.position) / dt * 1000.)
    }
    pub fn prediction_end(&self) -> f64 {
        let newest = *self.samples.back().expect("sample");
        if self.samples.len() < 2 {
            return newest.time_ms;
        }
        let dt = newest.time_ms - self.samples[self.samples.len() - 2].time_ms;
        if dt < Self::RESAMPLE_MIN_DELTA_MS {
            newest.time_ms
        } else {
            newest.time_ms + Self::RESAMPLE_MAX_PREDICTION_MS.min(dt / 2.)
        }
    }
    pub fn is_catching_up(&self, frame_time: f64) -> bool {
        self.samples.back().is_some_and(|s| {
            frame_time - Self::RESAMPLE_LATENCY_MS < s.time_ms + Self::RESAMPLE_MAX_PREDICTION_MS
        })
    }
}
