// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

/// A short, bounded PEAK episode is allowed only on explicit opt-in and
/// consecutive measured GPU deadline misses on the *same* output.
/// Neither animation intent nor repaint frequency proves GPU pressure.
#[derive(Default)]
pub struct GpuBoostPolicy {
    active: bool,
    pressure: BTreeMap<u64, (Instant, u8)>,
    hold_started: Option<Instant>,
    hold_until: Option<Instant>,
    cooldown_until: Option<Instant>,
}
impl GpuBoostPolicy {
    pub const STREAK_GAP: Duration = Duration::from_millis(100);
    pub const MIN_PRESSURE_SAMPLES: u8 = 3;
    pub const LINGER: Duration = Duration::from_millis(150);
    pub const MAX_HOLD: Duration = Duration::from_millis(500);
    pub const COOLDOWN: Duration = Duration::from_millis(500);

    pub fn observe(&mut self, output: u64, now: Instant, pressured: bool) {
        self.expire(now);
        if !self.active || self.cooldown_until.is_some() {
            return;
        }
        if !pressured {
            self.pressure.remove(&output);
            return;
        }
        let streak = self.pressure.get(&output).map_or(1, |(last, count)| {
            if now > *last && now.duration_since(*last) <= Self::STREAK_GAP {
                count.saturating_add(1)
            } else {
                1
            }
        });
        self.pressure.insert(output, (now, streak));
        if streak >= Self::MIN_PRESSURE_SAMPLES {
            let began = *self.hold_started.get_or_insert(now);
            self.hold_until = now
                .checked_add(Self::LINGER)
                .zip(began.checked_add(Self::MAX_HOLD))
                .map(|(linger, cap)| linger.min(cap));
        }
    }

    /// Called on the one-shot release timer and before recording a new sample,
    /// so even a delayed timer cannot renew an already expired hold.
    pub fn expire(&mut self, now: Instant) {
        if let Some(until) = self.hold_until.filter(|until| now >= *until) {
            self.hold_started = None;
            self.hold_until = None;
            self.pressure.clear();
            self.cooldown_until = until.checked_add(Self::COOLDOWN);
        }
        if self.cooldown_until.is_some_and(|until| now >= until) {
            self.cooldown_until = None;
        }
    }
    pub fn set_active(&mut self, active: bool) {
        if self.active != active {
            self.active = active;
            self.reset();
        }
    }
    /// Output identities or eligibility changed. Do not retain old pressure.
    pub fn reset(&mut self) {
        self.pressure.clear();
        self.hold_started = None;
        self.hold_until = None;
        self.cooldown_until = None;
    }
    pub fn holds(&self, now: Instant) -> bool {
        self.active && self.hold_until.is_some_and(|until| now < until)
    }
    pub fn release_time(&self) -> Option<Instant> {
        self.hold_until
    }
}
