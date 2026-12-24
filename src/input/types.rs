// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/key_state.h
//           chromium/src/components/exo/keyboard_modifiers.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use super::evdev_codes as ev;
use lawn_toolkit::base::geometry::{PointF, fuzzy_compare, fuzzy_is_null};
use std::time::Duration;

/// CLOCK_MONOTONIC nanoseconds, matching the compositor's existing scheduler
/// and libinput's monotonic timestamps. No wall-clock conversion.
pub type Timestamp = crate::render::output_scheduler::Time;
pub const AXIS_UNITS_PER_CLICK: f64 = 10.;
pub type ButtonFlags = u32;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum ButtonFlag {
    #[default]
    NoButton = 0,
    LeftButton = 1 << 0,
    RightButton = 1 << 1,
    MiddleButton = 1 << 2,
    ForwardButton = 1 << 3,
    BackButton = 1 << 4,
}
/// Linux UAPI input-event-codes.h BTN_* values, independent of keyboard mapping.
pub const fn button_flag_from_evdev(code: u32) -> ButtonFlags {
    match code {
        ev::BTN_LEFT => ButtonFlag::LeftButton as u32,
        ev::BTN_RIGHT => ButtonFlag::RightButton as u32,
        ev::BTN_MIDDLE => ButtonFlag::MiddleButton as u32,
        ev::BTN_EXTRA => ButtonFlag::ForwardButton as u32,
        ev::BTN_SIDE => ButtonFlag::BackButton as u32,
        _ => ButtonFlag::NoButton as u32,
    }
}
pub mod keyboard_led {
    pub const NUM_LOCK: u32 = 1 << 0;
    pub const CAPS_LOCK: u32 = 1 << 1;
    pub const SCROLL_LOCK: u32 = 1 << 2;
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyboardModifiers {
    pub depressed: u32,
    pub locked: u32,
    pub latched: u32,
    pub group: u32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyState {
    /// Delivered evdev code.
    pub code: u32,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyboardModifierLayout {
    #[default]
    Pc,
    Apple,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShortcutConvention {
    #[default]
    Pc,
    Command,
}
pub const DEFAULT_KEY_REPEAT_DELAY_MS: u64 = 500;
pub const DEFAULT_KEY_REPEAT_INTERVAL_MS: u64 = 40;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyRepeatSettings {
    pub enabled: bool,
    pub delay: Duration,
    pub interval: Duration,
}
impl Default for KeyRepeatSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            delay: Duration::from_millis(DEFAULT_KEY_REPEAT_DELAY_MS),
            interval: Duration::from_millis(DEFAULT_KEY_REPEAT_INTERVAL_MS),
        }
    }
}
pub fn fuzzy_equal(a: PointF, b: PointF) -> bool {
    let equal = |x: f64, y: f64| {
        if x == 0. || y == 0. {
            fuzzy_is_null(x - y)
        } else {
            fuzzy_compare(x, y)
        }
    };
    equal(a.x, b.x) && equal(a.y, b.y)
}
