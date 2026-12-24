// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/keyboard_delegate.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::types::{KeyRepeatSettings, KeyState, KeyboardModifiers, Timestamp};
use crate::compositor::sub_surface::SurfaceId;
use std::collections::BTreeMap;
pub type PressedKeys = BTreeMap<u32, KeyState>;
pub trait KeyboardDelegate {
    fn can_accept_keyboard_events_for_surface(&self, surface: SurfaceId) -> bool;
    fn on_keyboard_enter(&self, surface: SurfaceId, pressed_keys: &PressedKeys);
    fn on_keyboard_leave(&self, surface: SurfaceId);
    /// Serial returned by the real client-facing implementation.
    fn on_keyboard_key(&self, timestamp: Timestamp, evdev_code: u32, pressed: bool) -> u32;
    fn on_keyboard_modifiers(&self, modifiers: KeyboardModifiers);
    fn on_key_repeat_settings_changed(&self, settings: KeyRepeatSettings);
    fn on_keyboard_layout_updated(&self, keymap: &str);
}
