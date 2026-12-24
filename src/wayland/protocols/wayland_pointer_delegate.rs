// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/wayland_pointer_delegate.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    wayland_keyboard_delegate::timestamp_ms,
    wl_seat::{SeatContext, Wire},
};
use crate::{
    compositor::sub_surface::SurfaceId,
    input::{
        evdev_codes as ev,
        pointer::Pointer,
        pointer_delegate::PointerDelegate,
        types::{AXIS_UNITS_PER_CLICK, ButtonFlag, ButtonFlags, Timestamp},
    },
    wayland::{serial_tracker::EventType, server_util::logical_to_client},
};
use lawn_toolkit::base::geometry::PointF;
use std::cell::{Cell, RefCell};
use wayland_server::{
    Resource, Weak as WlWeak,
    protocol::{wl_pointer, wl_surface},
};

pub(super) struct WaylandPointerDelegate {
    wire: Wire<wl_pointer::WlPointer>,
    enter_serial: Cell<Option<u32>>,
    delivered_presses: Cell<ButtonFlags>,
    focus: RefCell<Option<WlWeak<wl_surface::WlSurface>>>,
    pending_value120: Cell<[i32; 2]>,
}
impl WaylandPointerDelegate {
    pub(super) fn new(context: SeatContext, resource: &wl_pointer::WlPointer) -> Self {
        Self {
            wire: Wire::new(context, resource),
            enter_serial: Cell::new(None),
            delivered_presses: Cell::new(0),
            focus: RefCell::default(),
            pending_value120: Cell::new([0; 2]),
        }
    }
    pub(super) fn accepts_cursor_serial(&self, serial: u32) -> bool {
        self.enter_serial.get() == Some(serial)
    }
    fn wheel_steps(&self, resource: &wl_pointer::WlPointer, axis: wl_pointer::Axis, value: f64) {
        let value120 = (value / AXIS_UNITS_PER_CLICK * 120.).round() as i32;
        if value120 == 0 {
            return;
        }
        if resource.version() >= 8 {
            resource.axis_value120(axis, value120);
            return;
        }
        if resource.version() < 5 {
            return;
        }
        let mut pending = self.pending_value120.get();
        let index = axis as usize;
        if (pending[index] > 0 && value120 < 0) || (pending[index] < 0 && value120 > 0) {
            pending[index] = 0;
        }
        pending[index] = pending[index].saturating_add(value120);
        let clicks = pending[index] / 120;
        pending[index] -= clicks * 120;
        self.pending_value120.set(pending);
        if clicks != 0 {
            resource.axis_discrete(axis, clicks);
        }
    }
}
impl PointerDelegate for WaylandPointerDelegate {
    fn on_pointer_destroying(&self, _: &Pointer) {}
    fn can_accept_pointer_events_for_surface(&self, surface: SurfaceId) -> bool {
        self.wire.accepts(surface)
    }
    fn on_pointer_enter(&self, id: SurfaceId, location: PointF, _: ButtonFlags) {
        if let Some((resource, server, client)) = self.wire.live() {
            let Some(surface) = self.wire.context.surface_for(id, &client) else {
                return;
            };
            self.pending_value120.set([0; 2]);
            *self.focus.borrow_mut() = Some(surface.downgrade());
            let tracker = server.serial_tracker();
            let serial = tracker.next_serial(EventType::PointerEnter);
            self.enter_serial.set(Some(serial));
            self.wire.selection_serial(&server, &client, serial);
            tracker.record_activation_serial(serial, &resource);
            let local = logical_to_client(location, server.client_scale(&client.id()));
            resource.enter(serial, &surface, local.x, local.y);
        }
    }
    fn on_pointer_leave(&self, id: SurfaceId) {
        self.enter_serial.set(None);
        self.delivered_presses.set(0);
        self.focus.borrow_mut().take();
        if let Some((resource, server, client)) = self.wire.live() {
            let tracker = server.serial_tracker();
            tracker.clear_interactions(&resource);
            let Some(surface) = self.wire.context.surface_for(id, &client) else {
                return;
            };
            let serial = tracker.next_serial(EventType::PointerLeave);
            self.wire.selection_serial(&server, &client, serial);
            resource.leave(serial, &surface);
        }
    }
    fn on_pointer_motion(&self, time: Timestamp, location: PointF) {
        if let Some((resource, server, client)) = self.wire.live() {
            let local = logical_to_client(location, server.client_scale(&client.id()));
            resource.motion(timestamp_ms(time), local.x, local.y);
        }
    }
    fn on_pointer_button(&self, time: Timestamp, changed: ButtonFlags, pressed: bool) {
        let Some((resource, server, client)) = self.wire.live() else {
            return;
        };
        let tracker = server.serial_tracker();
        let buttons = [
            (
                ButtonFlag::LeftButton,
                ev::BTN_LEFT,
                EventType::PointerLeftButtonDown,
                EventType::PointerLeftButtonUp,
            ),
            (
                ButtonFlag::RightButton,
                ev::BTN_RIGHT,
                EventType::PointerRightButtonDown,
                EventType::PointerRightButtonUp,
            ),
            (
                ButtonFlag::MiddleButton,
                ev::BTN_MIDDLE,
                EventType::PointerMiddleButtonDown,
                EventType::PointerMiddleButtonUp,
            ),
            (
                ButtonFlag::ForwardButton,
                ev::BTN_EXTRA,
                EventType::PointerForwardButtonDown,
                EventType::PointerForwardButtonUp,
            ),
            (
                ButtonFlag::BackButton,
                ev::BTN_SIDE,
                EventType::PointerBackButtonDown,
                EventType::PointerBackButtonUp,
            ),
        ];
        for (flag, code, down, up) in buttons {
            let flag = flag as u32;
            if changed & flag == 0 {
                continue;
            }
            let serial = tracker.next_serial(if pressed { down } else { up });
            self.wire.selection_serial(&server, &client, serial);
            if pressed {
                tracker.record_activation_serial(serial, &resource);
                self.delivered_presses
                    .set(self.delivered_presses.get() | flag);
                if let Some(seat) = self.wire.context.seat.upgrade() {
                    seat.record_drag_serial(serial, flag);
                }
            }
            if self.delivered_presses.get() & flag != 0 {
                if let Some(surface) = self.focus.borrow().as_ref().and_then(|r| r.upgrade().ok()) {
                    tracker.record_interaction(serial, &resource, &surface, None);
                }
            }
            if !pressed {
                self.delivered_presses
                    .set(self.delivered_presses.get() & !flag);
            }
            resource.button(
                serial,
                timestamp_ms(time),
                code,
                if pressed {
                    wl_pointer::ButtonState::Pressed
                } else {
                    wl_pointer::ButtonState::Released
                },
            );
        }
    }
    fn on_pointer_scroll(&self, time: Timestamp, offset: PointF, discrete: bool) {
        let Some((resource, _, _)) = self.wire.live() else {
            return;
        };
        if resource.version() >= 5 {
            resource.axis_source(if discrete {
                wl_pointer::AxisSource::Wheel
            } else {
                wl_pointer::AxisSource::Finger
            });
        }
        if discrete {
            self.wheel_steps(&resource, wl_pointer::Axis::HorizontalScroll, offset.x);
            self.wheel_steps(&resource, wl_pointer::Axis::VerticalScroll, offset.y);
        }
        resource.axis(
            timestamp_ms(time),
            wl_pointer::Axis::HorizontalScroll,
            offset.x,
        );
        resource.axis(
            timestamp_ms(time),
            wl_pointer::Axis::VerticalScroll,
            offset.y,
        );
    }
    fn on_finger_scroll_stop(&self, time: Timestamp) {
        if let Some((resource, _, _)) = self.wire.live() {
            if resource.version() >= 5 {
                resource.axis_source(wl_pointer::AxisSource::Finger);
                resource.axis_stop(timestamp_ms(time), wl_pointer::Axis::HorizontalScroll);
                resource.axis_stop(timestamp_ms(time), wl_pointer::Axis::VerticalScroll);
            }
        }
    }
    fn on_pointer_frame(&self) {
        if let Some((resource, server, client)) = self.wire.live() {
            if resource.version() >= 5 {
                resource.frame();
            }
            Wire::<wl_pointer::WlPointer>::flush(&server, &client);
        }
    }
}
