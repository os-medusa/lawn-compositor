// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use std::time::{Duration, Instant};

/// Source policy: only compositor animation frames (not client frames) count
/// toward the hold. The caller selects those frames.
pub struct GpuBoostPolicy {
    active: bool,
    last_frame: Option<Instant>,
    hold_until: Option<Instant>,
}
impl Default for GpuBoostPolicy {
    fn default() -> Self {
        Self {
            active: true,
            last_frame: None,
            hold_until: None,
        }
    }
}
impl GpuBoostPolicy {
    pub const STREAK_GAP: Duration = Duration::from_millis(100);
    pub const LINGER: Duration = Duration::from_millis(500);
    pub fn compositor_frame(&mut self, now: Instant) {
        if !self.active {
            return;
        }
        if self
            .last_frame
            .is_some_and(|last| now.saturating_duration_since(last) <= Self::STREAK_GAP)
        {
            self.hold_until = now.checked_add(Self::LINGER);
        }
        self.last_frame = Some(now);
    }
    pub fn expect_animation(&mut self, now: Instant) {
        if self.active {
            self.hold_until = now.checked_add(Self::LINGER);
        }
    }
    pub fn set_active(&mut self, active: bool) {
        self.active = active;
        if !active {
            self.last_frame = None;
            self.hold_until = None;
        }
    }
    pub fn holds(&self, now: Instant) -> bool {
        self.hold_until.is_some_and(|until| now < until)
    }
    pub fn release_time(&self) -> Option<Instant> {
        self.hold_until
    }
}
