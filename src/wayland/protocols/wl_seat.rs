// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/wl_seat.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! One native resource binding to the actual existing Seat. The source
//! Keyboard/Pointer/Touch objects remain the owners of input policy.
use super::{
    ProtocolState, wayland_keyboard_delegate::WaylandKeyboardDelegate,
    wayland_pointer_delegate::WaylandPointerDelegate, wayland_touch_delegate::WaylandTouchDelegate,
    wl_compositor::SurfaceResources,
};
use crate::{
    compositor::sub_surface::{AuxiliaryRoleKind, SurfaceHierarchy, SurfaceId},
    input::{
        keyboard::Keyboard,
        pointer::Pointer,
        seat::Seat,
        seat_observer::{SeatObserver, SeatObserverId},
        touch::Touch,
    },
    wayland::{
        resource_reference::ResourceReference, server::Server, server_util::client_point_to_logical,
    },
};
use lawn_toolkit::base::geometry::Point;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io,
    rc::{Rc, Weak},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId, ObjectId},
    protocol::{wl_keyboard, wl_pointer, wl_seat, wl_surface, wl_touch},
};
pub const WL_SEAT_VERSION: u32 = 8;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SeatId(u64);
#[derive(Clone, Copy)]
pub struct SeatData(pub(super) SeatId);

#[derive(Clone)]
pub(super) struct SeatContext {
    pub(super) server: Weak<Server<ProtocolState>>,
    pub(super) seat: Weak<Seat>,
    surfaces: SurfaceResources,
}
impl SeatContext {
    pub(super) fn surface_for(
        &self,
        id: SurfaceId,
        client: &Client,
    ) -> Option<wl_surface::WlSurface> {
        self.surfaces
            .resource_for_surface(id)
            .filter(|r| r.client().is_some_and(|c| c.id() == client.id()))
    }
}
pub(super) struct Wire<R: Resource> {
    pub(super) context: SeatContext,
    resource: WlWeak<R>,
}
impl<R: Resource> Wire<R> {
    pub(super) fn new(context: SeatContext, resource: &R) -> Self {
        Self {
            context,
            resource: resource.downgrade(),
        }
    }
    pub(super) fn live(&self) -> Option<(R, Rc<Server<ProtocolState>>, Client)> {
        let server = self.context.server.upgrade()?;
        let resource = self.resource.upgrade().ok()?;
        let client = resource.client()?;
        // The ordinary pointer/keyboard/touch wire is not a scoped-role
        // input route. A restricted native owner cannot enter its ordinary
        // delivery or evidence side effects.
        server
            .ordinary_input_evidence(&client)
            .then_some((resource, server, client))
    }
    pub(super) fn accepts(&self, id: SurfaceId) -> bool {
        self.live()
            .is_some_and(|(_, _, client)| self.context.surface_for(id, &client).is_some())
    }
    pub(super) fn selection_serial(
        &self,
        server: &Server<ProtocolState>,
        client: &Client,
        serial: u32,
    ) {
        if let (Some(seat), Some(recipient)) = (
            self.context.seat.upgrade(),
            server.ordinary_input_recipient(client),
        ) {
            seat.selection().record_serial(recipient, serial);
        }
    }
    pub(super) fn flush(server: &Server<ProtocolState>, client: &Client) {
        let _ = server.flush_client(&client.id());
    }
}
struct PointerBinding {
    reference: ResourceReference,
    pointer: Rc<Pointer>,
    delegate: Rc<WaylandPointerDelegate>,
}
pub struct WaylandSeat {
    seat: Rc<Seat>,
    context: SeatContext,
    observer: Cell<Option<SeatObserverId>>,
    resources: RefCell<Vec<WlWeak<wl_seat::WlSeat>>>,
    pointers: RefCell<HashMap<ObjectId, PointerBinding>>,
    keyboards: RefCell<HashMap<ObjectId, Rc<Keyboard>>>,
    touches: RefCell<HashMap<ObjectId, Rc<Touch>>>,
}
impl WaylandSeat {
    fn new(
        seat: Rc<Seat>,
        server: &Rc<Server<ProtocolState>>,
        surfaces: SurfaceResources,
    ) -> Rc<Self> {
        let context = SeatContext {
            server: Rc::downgrade(server),
            seat: Rc::downgrade(&seat),
            surfaces,
        };
        let this = Rc::new(Self {
            seat: seat.clone(),
            context,
            observer: Cell::new(None),
            resources: RefCell::default(),
            pointers: RefCell::default(),
            keyboards: RefCell::default(),
            touches: RefCell::default(),
        });
        let observer: Rc<dyn SeatObserver> = this.clone();
        this.observer.set(Some(seat.add_observer(&observer)));
        this.update_recipient(seat.focused_surface());
        this
    }
    pub fn seat(&self) -> &Rc<Seat> {
        &self.seat
    }
    fn update_recipient(&self, gained: Option<SurfaceId>) {
        let recipient = gained
            .and_then(|id| self.context.surfaces.resource_for_surface(id))
            .and_then(|r| r.client())
            .and_then(|client| self.context.server.upgrade()?.recipient(&client.id()));
        self.seat.primary_selection().set_recipient(recipient);
        self.seat.selection().set_recipient(recipient);
    }
    fn capabilities(&self) -> wl_seat::Capability {
        let mut caps = wl_seat::Capability::Pointer | wl_seat::Capability::Keyboard;
        if self.seat.has_touch() {
            caps |= wl_seat::Capability::Touch;
        }
        caps
    }
}
impl SeatObserver for WaylandSeat {
    fn on_surface_focused(
        &self,
        _: &Seat,
        _: &mut SurfaceHierarchy,
        gained: Option<SurfaceId>,
        _: Option<SurfaceId>,
    ) {
        self.update_recipient(gained);
    }
    fn on_capabilities_changed(&self, _: &Seat) {
        let caps = self.capabilities();
        let Some(server) = self.context.server.upgrade() else {
            return;
        };
        for weak in self.resources.borrow().clone() {
            if let Ok(resource) = weak.upgrade() {
                if let Some(client) = resource.client() {
                    if !server.is_client_destroyed(&client.id()) {
                        resource.capabilities(caps);
                        let _ = server.flush_client(&client.id());
                    }
                }
            }
        }
    }
}
impl Drop for WaylandSeat {
    fn drop(&mut self) {
        if let Some(observer) = self.observer.take() {
            self.seat.remove_observer(observer);
        }
    }
}
pub fn create_seat_global(
    server: &Rc<Server<ProtocolState>>,
    seat: Rc<Seat>,
) -> io::Result<GlobalId> {
    let id = server.with_state_mut(|state| {
        state.next_seat = state
            .next_seat
            .checked_add(1)
            .expect("seat identity exhaustion");
        let id = SeatId(state.next_seat);
        state.seats.insert(
            id,
            WaylandSeat::new(seat, server, state.surface_resources.clone()),
        );
        id
    })?;
    Ok(server
        .handle()
        .create_global::<ProtocolState, wl_seat::WlSeat, _>(WL_SEAT_VERSION, SeatData(id)))
}
impl ProtocolState {
    pub fn seat_from_resource(&self, resource: &wl_seat::WlSeat) -> Option<Rc<Seat>> {
        let adapter = self.seats.get(&resource.data::<SeatData>()?.0)?;
        adapter
            .resources
            .borrow()
            .iter()
            .any(|weak| weak.upgrade().is_ok_and(|r| r.id() == resource.id()))
            .then(|| adapter.seat.clone())
    }
    pub fn pointer_from_resource(&self, resource: &wl_pointer::WlPointer) -> Option<Rc<Pointer>> {
        let adapter = self.seats.get(&resource.data::<SeatData>()?.0)?;
        let pointers = adapter.pointers.borrow();
        let binding = pointers.get(&resource.id())?;
        binding
            .reference
            .identifies(resource)
            .then(|| binding.pointer.clone())
    }
    pub(super) fn pointer_for_cursor_serial(
        &self,
        resource: &wl_pointer::WlPointer,
        serial: u32,
    ) -> Option<Rc<Pointer>> {
        let adapter = self.seats.get(&resource.data::<SeatData>()?.0)?;
        let pointers = adapter.pointers.borrow();
        let binding = pointers.get(&resource.id())?;
        (binding.reference.identifies(resource) && binding.delegate.accepts_cursor_serial(serial))
            .then(|| binding.pointer.clone())
    }
}
impl GlobalDispatch<wl_seat::WlSeat, SeatData> for ProtocolState {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_seat::WlSeat>,
        data: &SeatData,
        init: &mut DataInit<'_, Self>,
    ) {
        let resource = init.init(resource, *data);
        let Some(adapter) = state.seats.get(&data.0) else {
            return;
        };
        adapter.resources.borrow_mut().push(resource.downgrade());
        if resource.version() >= 2 {
            resource.name("default".into());
        }
        resource.capabilities(adapter.capabilities());
    }
}
impl Dispatch<wl_seat::WlSeat, SeatData> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &wl_seat::WlSeat,
        request: wl_seat::Request,
        data: &SeatData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let adapter = state.seats.get(&data.0).cloned();
        match request {
            wl_seat::Request::GetPointer { id } => {
                let resource = init.init(id, *data);
                if let Some(adapter) = adapter {
                    let delegate = Rc::new(WaylandPointerDelegate::new(
                        adapter.context.clone(),
                        &resource,
                    ));
                    let pointer = Pointer::new(&adapter.seat, delegate.clone());
                    adapter.pointers.borrow_mut().insert(
                        resource.id(),
                        PointerBinding {
                            reference: ResourceReference::new(&resource),
                            pointer,
                            delegate,
                        },
                    );
                }
            }
            wl_seat::Request::GetKeyboard { id } => {
                let resource = init.init(id, *data);
                if let Some(adapter) = adapter {
                    let delegate = Rc::new(WaylandKeyboardDelegate::new(
                        adapter.context.clone(),
                        &resource,
                    ));
                    if let Some(keyboard) =
                        state.mutate_surfaces(|tree| Keyboard::new(tree, &adapter.seat, delegate))
                    {
                        adapter
                            .keyboards
                            .borrow_mut()
                            .insert(resource.id(), keyboard);
                    }
                }
            }
            wl_seat::Request::GetTouch { id } => {
                let resource = init.init(id, *data);
                if let Some(adapter) = adapter {
                    let delegate = Rc::new(WaylandTouchDelegate::new(
                        adapter.context.clone(),
                        &resource,
                    ));
                    adapter
                        .touches
                        .borrow_mut()
                        .insert(resource.id(), Touch::new_for_seat(&adapter.seat, delegate));
                }
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &wl_seat::WlSeat, data: &SeatData) {
        if let Some(adapter) = state.seats.get(&data.0) {
            adapter
                .resources
                .borrow_mut()
                .retain(|weak| weak.upgrade().is_ok_and(|r| r.id() != resource.id()));
        }
    }
}
impl Dispatch<wl_pointer::WlPointer, SeatData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wl_pointer::WlPointer,
        request: wl_pointer::Request,
        data: &SeatData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let wl_pointer::Request::SetCursor {
            serial,
            surface,
            hotspot_x,
            hotspot_y,
        } = request
        {
            let Some(adapter) = state.seats.get(&data.0) else {
                return;
            };
            let pointer = {
                let pointers = adapter.pointers.borrow();
                let Some(binding) = pointers.get(&resource.id()) else {
                    return;
                };
                if !binding.delegate.accepts_cursor_serial(serial) {
                    return;
                }
                binding.pointer.clone()
            };
            let surface = surface
                .as_ref()
                .and_then(|r| state.surface_resources.surface_from_resource(r));
            let scale = state
                .server()
                .map(|s| s.cursor_scale(&client.id()))
                .unwrap_or(1.);
            state.mutate_surfaces(|tree| {
                if let Some(id) = surface {
                    if !tree.can_assign_auxiliary_role(id, AuxiliaryRoleKind::Cursor) {
                        resource.post_error(
                            wl_pointer::Error::Role,
                            "surface already has another role",
                        );
                        return;
                    }
                    if let Some(surface) = tree.surface_mut(id) {
                        surface.set_client_scale(scale);
                    }
                }
                pointer.set_cursor(
                    tree,
                    surface,
                    client_point_to_logical(Point::new(hotspot_x, hotspot_y), scale),
                );
            });
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &wl_pointer::WlPointer, data: &SeatData) {
        if let Some(adapter) = state.seats.get(&data.0) {
            let removed = adapter.pointers.borrow_mut().remove(&resource.id());
            if let Some(binding) = removed {
                binding.pointer.request_destroy();
                state
                    .surfaces
                    .mutate_when_idle(move |tree| binding.pointer.shutdown(tree));
            }
        }
    }
}
impl Dispatch<wl_keyboard::WlKeyboard, SeatData> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_keyboard::WlKeyboard,
        _: wl_keyboard::Request,
        _: &SeatData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        resource: &wl_keyboard::WlKeyboard,
        data: &SeatData,
    ) {
        if let Some(adapter) = state.seats.get(&data.0) {
            let removed = adapter.keyboards.borrow_mut().remove(&resource.id());
            if let Some(keyboard) = removed {
                state
                    .surfaces
                    .mutate_when_idle(move |tree| keyboard.shutdown(tree));
            }
        }
    }
}
impl Dispatch<wl_touch::WlTouch, SeatData> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_touch::WlTouch,
        _: wl_touch::Request,
        _: &SeatData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &wl_touch::WlTouch, data: &SeatData) {
        if let Some(adapter) = state.seats.get(&data.0) {
            let removed = adapter.touches.borrow_mut().remove(&resource.id());
            if let Some(touch) = removed {
                state
                    .surfaces
                    .mutate_when_idle(move |tree| touch.shutdown(tree));
            }
        }
    }
}
