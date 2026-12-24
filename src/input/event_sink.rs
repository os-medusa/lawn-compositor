// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::types::Timestamp;
use lawn_toolkit::base::geometry::PointF;

/// Original compositor event sink. True consumes the event instead of
/// forwarding it to clients. The Seat owns the actual dispatch ordering.
pub trait EventSink {
    fn on_pointer_motion(&self, _: Timestamp, _: PointF) -> bool {
        false
    }
    fn on_pointer_button(&self, _: Timestamp, _: PointF, _: u32, _: bool) -> bool {
        false
    }
    fn on_pointer_axis(&self, _: Timestamp, _: PointF, _: PointF, _: bool) -> bool {
        false
    }
    fn on_pointer_axis_stop(&self, _: Timestamp, _: PointF) -> bool {
        false
    }
    fn on_key(&self, _: Timestamp, _: u32, _: bool) -> bool {
        false
    }
    /// E.g. volume/brightness before the lock screen receives a key.
    fn on_secure_key(&self, _: Timestamp, _: u32, _: bool) -> bool {
        false
    }
    fn on_touch_down(&self, _: Timestamp, _: i32, _: PointF) -> bool {
        false
    }
    fn on_touch_motion(&self, _: Timestamp, _: i32, _: PointF) -> bool {
        false
    }
    fn on_touch_up(&self, _: Timestamp, _: i32) -> bool {
        false
    }
    fn on_touch_cancel(&self, _: Timestamp) {}
}
