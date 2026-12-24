// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/zwp_relative_pointer_manager.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::ProtocolState;
use crate::{
    input::{
        pointer::Pointer,
        relative_pointer_delegate::{RelativeMotion, RelativePointerDelegate},
        types::Timestamp,
    },
    wayland::{server::Server, server_util::logical_to_client},
};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};
use wayland_protocols::wp::relative_pointer::zv1::server::{
    zwp_relative_pointer_manager_v1 as manager, zwp_relative_pointer_v1 as relative,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId},
};

pub(super) struct RelativeWire {
    resource: WlWeak<relative::ZwpRelativePointerV1>,
    server: Weak<Server<ProtocolState>>,
    pointer: RefCell<Weak<Pointer>>,
}
impl RelativeWire {
    fn new(
        resource: &relative::ZwpRelativePointerV1,
        server: Weak<Server<ProtocolState>>,
        pointer: Option<Rc<Pointer>>,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            resource: resource.downgrade(),
            server,
            pointer: RefCell::new(pointer.as_ref().map(Rc::downgrade).unwrap_or_default()),
        });
        if let Some(pointer) = pointer {
            let delegate: Rc<dyn RelativePointerDelegate> = this.clone();
            pointer.add_relative_pointer_delegate(&delegate);
        }
        this
    }
    fn detach(self: &Rc<Self>) {
        let pointer = std::mem::take(&mut *self.pointer.borrow_mut()).upgrade();
        if let Some(pointer) = pointer {
            let delegate: Rc<dyn RelativePointerDelegate> = self.clone();
            pointer.remove_relative_pointer_delegate(&delegate);
        }
    }
}
impl RelativePointerDelegate for RelativeWire {
    fn on_pointer_destroying(&self, _: &Pointer) {
        self.pointer.replace(Weak::new());
    }
    fn on_pointer_relative_motion(&self, time: Timestamp, motion: &RelativeMotion) {
        if self.pointer.borrow().strong_count() == 0 {
            return;
        }
        let (Some(server), Ok(resource)) = (self.server.upgrade(), self.resource.upgrade()) else {
            return;
        };
        let Some(client) = resource
            .client()
            .filter(|c| !server.is_client_destroyed(&c.id()))
        else {
            return;
        };
        let usec = (time / 1000) as u64;
        let delta = logical_to_client(motion.delta, server.client_scale(&client.id()));
        // Unaccelerated values are device units, not logical coordinates.
        resource.relative_motion(
            (usec >> 32) as u32,
            usec as u32,
            delta.x,
            delta.y,
            motion.unaccelerated.x,
            motion.unaccelerated.y,
        );
    }
}
pub fn create_relative_pointer_manager_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, manager::ZwpRelativePointerManagerV1, _>(1, ())
}
impl GlobalDispatch<manager::ZwpRelativePointerManagerV1, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::ZwpRelativePointerManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, ());
    }
}
impl Dispatch<manager::ZwpRelativePointerManagerV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &manager::ZwpRelativePointerManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetRelativePointer { id, pointer } = request {
            let resource = init.init(id, ());
            let pointer = state
                .pointer_from_resource(&pointer)
                .filter(|_| pointer.client().is_some_and(|c| c.id() == client.id()));
            state.relative_pointers.insert(
                resource.id(),
                RelativeWire::new(&resource, state.server.clone(), pointer),
            );
        }
    }
}
impl Dispatch<relative::ZwpRelativePointerV1, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &relative::ZwpRelativePointerV1,
        _: relative::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &relative::ZwpRelativePointerV1, _: &()) {
        if let Some(delegate) = state.relative_pointers.remove(&r.id()) {
            delegate.detach();
        }
    }
}
