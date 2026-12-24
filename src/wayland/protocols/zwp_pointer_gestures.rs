// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/zwp_pointer_gestures.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    ProtocolState, wayland_keyboard_delegate::timestamp_ms, wl_compositor::SurfaceResources,
};
use crate::{
    compositor::sub_surface::SurfaceId,
    input::{
        pointer::Pointer,
        pointer_gesture_delegate::{GestureType, GestureUpdate, PointerGestureDelegate},
        types::Timestamp,
    },
    wayland::{serial_tracker::EventType, server::Server, server_util::logical_to_client},
};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};
use wayland_protocols::wp::pointer_gestures::zv1::server::{
    zwp_pointer_gesture_hold_v1 as hold, zwp_pointer_gesture_pinch_v1 as pinch,
    zwp_pointer_gesture_swipe_v1 as swipe, zwp_pointer_gestures_v1 as manager,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId},
};

enum WireGesture {
    Swipe(WlWeak<swipe::ZwpPointerGestureSwipeV1>),
    Pinch(WlWeak<pinch::ZwpPointerGesturePinchV1>),
    Hold(WlWeak<hold::ZwpPointerGestureHoldV1>),
}
enum LiveGesture {
    Swipe(swipe::ZwpPointerGestureSwipeV1),
    Pinch(pinch::ZwpPointerGesturePinchV1),
    Hold(hold::ZwpPointerGestureHoldV1),
}
impl WireGesture {
    fn live(&self) -> Option<LiveGesture> {
        match self {
            Self::Swipe(r) => Some(LiveGesture::Swipe(r.upgrade().ok()?)),
            Self::Pinch(r) => Some(LiveGesture::Pinch(r.upgrade().ok()?)),
            Self::Hold(r) => Some(LiveGesture::Hold(r.upgrade().ok()?)),
        }
    }
    fn kind(&self) -> GestureType {
        match self {
            Self::Swipe(_) => GestureType::Swipe,
            Self::Pinch(_) => GestureType::Pinch,
            Self::Hold(_) => GestureType::Hold,
        }
    }
}
impl LiveGesture {
    fn client(&self) -> Option<Client> {
        match self {
            Self::Swipe(r) => r.client(),
            Self::Pinch(r) => r.client(),
            Self::Hold(r) => r.client(),
        }
    }
}
pub(super) struct GestureWire {
    native: WireGesture,
    server: Weak<Server<ProtocolState>>,
    surfaces: SurfaceResources,
    pointer: RefCell<Weak<Pointer>>,
}
impl GestureWire {
    fn new(native: WireGesture, state: &ProtocolState, pointer: Option<Rc<Pointer>>) -> Rc<Self> {
        let this = Rc::new(Self {
            native,
            server: state.server.clone(),
            surfaces: state.surface_resources.clone(),
            pointer: RefCell::new(pointer.as_ref().map(Rc::downgrade).unwrap_or_default()),
        });
        if let Some(pointer) = pointer {
            let delegate: Rc<dyn PointerGestureDelegate> = this.clone();
            pointer.add_gesture_delegate(&delegate);
        }
        this
    }
    fn detach(self: &Rc<Self>) {
        let pointer = std::mem::take(&mut *self.pointer.borrow_mut()).upgrade();
        if let Some(pointer) = pointer {
            let delegate: Rc<dyn PointerGestureDelegate> = self.clone();
            pointer.remove_gesture_delegate(&delegate);
        }
    }
    fn live(&self) -> Option<(LiveGesture, Rc<Server<ProtocolState>>, Client)> {
        if self.pointer.borrow().strong_count() == 0 {
            return None;
        }
        let native = self.native.live()?;
        let server = self.server.upgrade()?;
        let client = native.client()?;
        (!server.is_client_destroyed(&client.id())).then_some((native, server, client))
    }
}
impl PointerGestureDelegate for GestureWire {
    fn on_pointer_destroying(&self, _: &Pointer) {
        self.pointer.replace(Weak::new());
    }
    fn gesture_type(&self) -> GestureType {
        self.native.kind()
    }
    fn on_pointer_gesture_begin(&self, time: Timestamp, id: SurfaceId, fingers: u32) {
        let Some((native, server, client)) = self.live() else {
            return;
        };
        let Some(surface) = self
            .surfaces
            .resource_for_surface(id)
            .filter(|r| r.client().is_some_and(|c| c.id() == client.id()))
        else {
            return;
        };
        let serial = server.serial_tracker().next_serial(EventType::OtherEvent);
        let time = timestamp_ms(time);
        match native {
            LiveGesture::Swipe(r) => r.begin(serial, time, &surface, fingers),
            LiveGesture::Pinch(r) => r.begin(serial, time, &surface, fingers),
            LiveGesture::Hold(r) => r.begin(serial, time, &surface, fingers),
        }
    }
    fn on_pointer_gesture_update(&self, time: Timestamp, update: &GestureUpdate) {
        let Some((native, server, client)) = self.live() else {
            return;
        };
        let delta = logical_to_client(update.delta, server.client_scale(&client.id()));
        let time = timestamp_ms(time);
        match native {
            LiveGesture::Swipe(r) => r.update(time, delta.x, delta.y),
            LiveGesture::Pinch(r) => {
                r.update(time, delta.x, delta.y, update.scale, update.rotation)
            }
            LiveGesture::Hold(_) => {}
        }
    }
    fn on_pointer_gesture_end(&self, time: Timestamp, cancelled: bool) {
        let Some((native, server, _)) = self.live() else {
            return;
        };
        let serial = server.serial_tracker().next_serial(EventType::OtherEvent);
        let time = timestamp_ms(time);
        let cancelled = i32::from(cancelled);
        match native {
            LiveGesture::Swipe(r) => r.end(serial, time, cancelled),
            LiveGesture::Pinch(r) => r.end(serial, time, cancelled),
            LiveGesture::Hold(r) => r.end(serial, time, cancelled),
        }
    }
}
pub fn create_pointer_gestures_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, manager::ZwpPointerGesturesV1, _>(3, ())
}
impl GlobalDispatch<manager::ZwpPointerGesturesV1, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::ZwpPointerGesturesV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, ());
    }
}
impl Dispatch<manager::ZwpPointerGesturesV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &manager::ZwpPointerGesturesV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        macro_rules! create {
            ($id:expr,$pointer:expr,$kind:ident) => {{
                let r = init.init($id, ());
                let pointer = state
                    .pointer_from_resource(&$pointer)
                    .filter(|_| $pointer.client().is_some_and(|c| c.id() == client.id()));
                let delegate = GestureWire::new(WireGesture::$kind(r.downgrade()), state, pointer);
                state.pointer_gestures.insert(r.id(), delegate);
            }};
        }
        match request {
            manager::Request::GetSwipeGesture { id, pointer } => create!(id, pointer, Swipe),
            manager::Request::GetPinchGesture { id, pointer } => create!(id, pointer, Pinch),
            manager::Request::GetHoldGesture { id, pointer } => create!(id, pointer, Hold),
            _ => {}
        }
    }
}
macro_rules! gesture_dispatch {
    ($mod:ident,$ty:ident) => {
        impl Dispatch<$mod::$ty, ()> for ProtocolState {
            fn request(
                _: &mut Self,
                _: &Client,
                _: &$mod::$ty,
                _: $mod::Request,
                _: &(),
                _: &DisplayHandle,
                _: &mut DataInit<'_, Self>,
            ) {
            }
            fn destroyed(state: &mut Self, _: ClientId, r: &$mod::$ty, _: &()) {
                if let Some(delegate) = state.pointer_gestures.remove(&r.id()) {
                    delegate.detach();
                }
            }
        }
    };
}
gesture_dispatch!(swipe, ZwpPointerGestureSwipeV1);
gesture_dispatch!(pinch, ZwpPointerGesturePinchV1);
gesture_dispatch!(hold, ZwpPointerGestureHoldV1);
