// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source OsdLevels. The actual platform audio/brightness owner supplies the
// asynchronous reports and setters; this does not duplicate its services.
use lawn_toolkit::base::signal::Signal;
pub trait OsdLevels {
    fn has_sink(&self) -> bool;
    fn sink_name(&self) -> String {
        String::new()
    }
    fn volume(&self) -> f64;
    fn muted(&self) -> bool;
    fn set_volume(&self, volume: f64);
    fn set_muted(&self, muted: bool);
    fn has_microphone(&self) -> bool;
    fn microphone_volume(&self) -> f64;
    fn microphone_muted(&self) -> bool;
    fn set_microphone_muted(&self, muted: bool);
    fn brightness_enabled(&self) -> bool;
    fn brightness(&self) -> i32;
    fn set_brightness(&self, value: i32);
    fn keyboard_maximum(&self) -> i32;
    fn keyboard_brightness(&self) -> i32;
    fn set_keyboard_brightness(&self, value: i32);
    fn changed(&self) -> &Signal<()>;
    fn keyboard_changed_by_firmware(&self) -> &Signal<()>;
}
