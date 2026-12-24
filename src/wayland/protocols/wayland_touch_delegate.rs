// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/wayland_touch_delegate.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    wayland_keyboard_delegate::timestamp_ms,
    wl_seat::{SeatContext, Wire},
};
use crate::{
    compositor::sub_surface::SurfaceId,
    input::{touch::Touch, touch_delegate::TouchDelegate, types::Timestamp},
    wayland::{serial_tracker::EventType, server_util::logical_to_client},
};
use lawn_toolkit::base::geometry::PointF;
use wayland_server::protocol::wl_touch;

pub(super) struct WaylandTouchDelegate {
    wire: Wire<wl_touch::WlTouch>,
}
impl WaylandTouchDelegate {
    pub(super) fn new(context: SeatContext, resource: &wl_touch::WlTouch) -> Self {
        Self {
            wire: Wire::new(context, resource),
        }
    }
}
impl TouchDelegate for WaylandTouchDelegate {
    fn on_touch_destroying(&self, _: &Touch) {}
    fn can_accept_touch_events_for_surface(&self, id: SurfaceId) -> bool {
        self.wire.accepts(id)
    }
    fn on_touch_down(&self, id: SurfaceId, time: Timestamp, touch_id: i32, location: PointF) {
        if let Some((resource, server, client)) = self.wire.live() {
            let Some(surface) = self.wire.context.surface_for(id, &client) else {
                return;
            };
            let tracker = server.serial_tracker();
            let serial = tracker.next_serial(EventType::TouchDown);
            tracker.record_activation_serial(serial, &resource);
            tracker.record_interaction(serial, &resource, &surface, Some(touch_id));
            self.wire.selection_serial(&server, &client, serial);
            let local = logical_to_client(location, server.client_scale(&client.id()));
            resource.down(
                serial,
                timestamp_ms(time),
                &surface,
                touch_id,
                local.x,
                local.y,
            );
        }
    }
    fn on_touch_up(&self, time: Timestamp, id: i32) {
        if let Some((resource, server, client)) = self.wire.live() {
            let tracker = server.serial_tracker();
            tracker.end_touch_interaction(&resource, id);
            let serial = tracker.next_serial(EventType::TouchUp);
            self.wire.selection_serial(&server, &client, serial);
            resource.up(serial, timestamp_ms(time), id);
        }
    }
    fn on_touch_motion(&self, time: Timestamp, id: i32, location: PointF) {
        if let Some((resource, server, client)) = self.wire.live() {
            let local = logical_to_client(location, server.client_scale(&client.id()));
            resource.motion(timestamp_ms(time), id, local.x, local.y);
        }
    }
    fn on_touch_frame(&self) {
        if let Some((resource, server, client)) = self.wire.live() {
            resource.frame();
            Wire::<wl_touch::WlTouch>::flush(&server, &client);
        }
    }
    fn on_touch_cancel(&self) {
        if let Some((resource, server, client)) = self.wire.live() {
            server.serial_tracker().clear_interactions(&resource);
            resource.cancel();
            Wire::<wl_touch::WlTouch>::flush(&server, &client);
        }
    }
}
