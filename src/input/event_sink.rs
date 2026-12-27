// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::types::Timestamp;
use crate::compositor::sub_surface::SurfaceHierarchy;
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
    // Source callbacks are synchronous before the Seat. Scene-mutating
    // owners receive the currently borrowed hierarchy; secure-only or
    // presentation sinks can continue using the original stateless hooks.
    fn pointer_motion_in_tree(
        &self,
        _: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        location: PointF,
    ) -> bool {
        self.on_pointer_motion(timestamp, location)
    }
    fn pointer_button_in_tree(
        &self,
        _: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        location: PointF,
        button: u32,
        pressed: bool,
    ) -> bool {
        self.on_pointer_button(timestamp, location, button, pressed)
    }
    fn pointer_axis_in_tree(
        &self,
        _: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        location: PointF,
        offset: PointF,
        discrete: bool,
    ) -> bool {
        self.on_pointer_axis(timestamp, location, offset, discrete)
    }
    fn pointer_axis_stop_in_tree(
        &self,
        _: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        location: PointF,
    ) -> bool {
        self.on_pointer_axis_stop(timestamp, location)
    }
    fn key_in_tree(
        &self,
        _: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        code: u32,
        pressed: bool,
    ) -> bool {
        self.on_key(timestamp, code, pressed)
    }
    /// A native data drag owns keyboard input. An installed shortcut owner
    /// may still cycle applications, but this notification never forwards a
    /// key to another sink or to a client.
    fn drag_key_in_tree(&self, _: &mut SurfaceHierarchy, _: Timestamp, _: u32, _: bool) {}
    fn secure_key_in_tree(
        &self,
        _: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        code: u32,
        pressed: bool,
    ) -> bool {
        self.on_secure_key(timestamp, code, pressed)
    }
    fn touch_down_in_tree(
        &self,
        _: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        id: i32,
        location: PointF,
    ) -> bool {
        self.on_touch_down(timestamp, id, location)
    }
    fn touch_motion_in_tree(
        &self,
        _: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        id: i32,
        location: PointF,
    ) -> bool {
        self.on_touch_motion(timestamp, id, location)
    }
    fn touch_up_in_tree(&self, _: &mut SurfaceHierarchy, timestamp: Timestamp, id: i32) -> bool {
        self.on_touch_up(timestamp, id)
    }
    fn touch_cancel_in_tree(&self, _: &mut SurfaceHierarchy, timestamp: Timestamp) {
        self.on_touch_cancel(timestamp);
    }
}
