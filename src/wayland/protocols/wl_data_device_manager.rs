// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/wl_data_device_manager.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
//! Wire adapter; the existing selection and drag controller remain the
//! only owners of selection authorization, drag grabs and negotiation.
use super::{
    ProtocolState,
    wayland_keyboard_delegate::timestamp_ms,
    wl_compositor::SurfaceResources,
    wl_seat::{SeatData, SeatId},
};
use crate::{
    clipboard::selection::{DataOffer, DataSource, DataSourceDelegate, SelectionController},
    compositor::sub_surface::{AuxiliaryRoleKind, SurfaceId},
    input::{
        drag::{DragOffer, DragOfferState},
        seat::Seat,
    },
    wayland::{resource_reference::ResourceReference, serial_tracker::EventType, server::Server},
};
use lawn_toolkit::base::{geometry::PointF, signal::Subscription};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io,
    os::fd::{AsFd, OwnedFd},
    rc::{Rc, Weak},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId, ObjectId},
    protocol::{
        wl_data_device as device, wl_data_device_manager as manager, wl_data_offer as offer,
        wl_data_source as source,
    },
};

const VERSION: u32 = 3;
const ACTION_MASK: u32 = 7;
fn action(value: u32) -> manager::DndAction {
    manager::DndAction::from_bits_truncate(value)
}
struct SourceDelegate {
    server: Weak<Server<ProtocolState>>,
    resource: WlWeak<source::WlDataSource>,
    data: RefCell<Weak<DataSource>>,
    last_action: Cell<u32>,
}
impl SourceDelegate {
    fn native(&self) -> Option<(source::WlDataSource, Rc<Server<ProtocolState>>, Client)> {
        let server = self.server.upgrade()?;
        let resource = self.resource.upgrade().ok()?;
        let client = resource.client()?;
        (!server.is_client_destroyed(&client.id())).then_some((resource, server, client))
    }
    fn live(&self) -> Option<(source::WlDataSource, Rc<Server<ProtocolState>>, Client)> {
        self.data.borrow().upgrade().filter(|s| s.alive())?;
        self.native()
    }
}
impl DataSourceDelegate for SourceDelegate {
    fn target(&self, mime: Option<&[u8]>) {
        if let Some((r, s, c)) = self.live() {
            r.target(
                mime.and_then(|m| std::str::from_utf8(m).ok())
                    .map(str::to_owned),
            );
            let _ = s.flush_client(&c.id());
        }
    }
    fn action(&self, value: u32) {
        if let Some((r, s, c)) = self.live() {
            if r.version() >= 3 && self.last_action.replace(value) != value {
                r.action(action(value));
                let _ = s.flush_client(&c.id());
            }
        }
    }
    fn drop_performed(&self) {
        if let Some((r, s, c)) = self.live() {
            if r.version() >= 3 {
                r.dnd_drop_performed();
                let _ = s.flush_client(&c.id());
            }
        }
    }
    fn finished(&self) {
        if let Some((r, s, c)) = self.live() {
            if r.version() >= 3 {
                r.dnd_finished();
                let _ = s.flush_client(&c.id());
            }
        }
    }
    fn send(&self, mime: &[u8], fd: OwnedFd) {
        if !self
            .data
            .borrow()
            .upgrade()
            .is_some_and(|d| d.alive() && d.supports(mime))
        {
            return;
        }
        if let (Some((r, s, c)), Ok(mime)) = (self.live(), std::str::from_utf8(mime)) {
            r.send(mime.to_owned(), fd.as_fd());
            let _ = s.flush_client(&c.id());
        }
    }
    fn cancelled(&self) {
        if let Some((r, s, c)) = self.native() {
            r.cancelled();
            let _ = s.flush_client(&c.id());
        }
    }
}
pub(super) struct SourceBinding {
    reference: ResourceReference,
    data: Rc<DataSource>,
    actions_set: Cell<bool>,
    drag_only: Cell<bool>,
    actions: Cell<u32>,
}
impl SourceBinding {
    fn new(resource: &source::WlDataSource, server: Weak<Server<ProtocolState>>) -> Rc<Self> {
        let delegate = Rc::new(SourceDelegate {
            server,
            resource: resource.downgrade(),
            data: RefCell::default(),
            last_action: Cell::new(0),
        });
        let data = DataSource::new(delegate.clone());
        *delegate.data.borrow_mut() = Rc::downgrade(&data);
        Rc::new(Self {
            reference: ResourceReference::new(resource),
            data,
            actions_set: Cell::new(false),
            drag_only: Cell::new(false),
            actions: Cell::new(1),
        })
    }
}
impl Drop for SourceBinding {
    fn drop(&mut self) {
        self.data.invalidate();
    }
}
enum OfferData {
    Selection(Rc<DataOffer>),
    Drag(Rc<DragOffer>),
}
pub(super) struct OfferBinding {
    reference: ResourceReference,
    data: OfferData,
    device: Weak<()>,
    action_connection: Subscription,
}
impl OfferBinding {
    fn drag(&self) -> Option<&Rc<DragOffer>> {
        if let OfferData::Drag(d) = &self.data {
            Some(d)
        } else {
            None
        }
    }
    fn device_live(&self) -> bool {
        self.device.strong_count() != 0
    }
    fn invalidate(&self) {
        match &self.data {
            OfferData::Selection(o) => o.invalidate(),
            OfferData::Drag(o) => o.invalidate(),
        }
    }
}
impl Drop for OfferBinding {
    fn drop(&mut self) {
        self.action_connection.reset();
        if let Some(drag) = self.drag() {
            if drag.legacy() && drag.state() == DragOfferState::Dropped {
                drag.finish();
            }
            drag.invalidate();
        }
    }
}
pub(super) type Offers = Rc<RefCell<HashMap<ObjectId, Rc<OfferBinding>>>>;
pub(super) struct DeviceBinding {
    resource: WlWeak<device::WlDataDevice>,
    server: Weak<Server<ProtocolState>>,
    seat: Weak<Seat>,
    controller: Weak<SelectionController>,
    surfaces: SurfaceResources,
    offers: Offers,
    issued: RefCell<Vec<Weak<OfferBinding>>>,
    drag_offer: RefCell<Option<Rc<DragOffer>>>,
    owns_drag: Cell<bool>,
    lifetime: RefCell<Option<Rc<()>>>,
    connections: RefCell<Vec<Subscription>>,
}
impl DeviceBinding {
    fn new(
        resource: &device::WlDataDevice,
        server: Weak<Server<ProtocolState>>,
        seat: Option<Rc<Seat>>,
        surfaces: SurfaceResources,
        offers: Offers,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            resource: resource.downgrade(),
            server,
            seat: seat.as_ref().map(Rc::downgrade).unwrap_or_default(),
            controller: seat
                .as_ref()
                .map(|s| Rc::downgrade(s.selection()))
                .unwrap_or_default(),
            surfaces,
            offers,
            issued: RefCell::default(),
            drag_offer: RefCell::default(),
            owns_drag: Cell::new(false),
            lifetime: RefCell::new(Some(Rc::new(()))),
            connections: RefCell::default(),
        });
        if let Some(seat) = seat {
            let mut c = this.connections.borrow_mut();
            macro_rules! connect {
                ($signal:expr,$body:expr) => {{
                    let weak = Rc::downgrade(&this);
                    c.push($signal.connect(move |v| {
                        if let Some(d) = weak.upgrade() {
                            ($body)(&d, &v);
                        }
                    }));
                }};
            }
            connect!(seat.drag().ended, |d: &Self, _: &()| d.owns_drag.set(false));
            connect!(seat.drag().entered, |d: &Self, v: &(SurfaceId, PointF)| d
                .enter(v.0, v.1));
            connect!(seat.drag().moved, |d: &Self, v: &(_, PointF)| d
                .motion(v.0, v.1));
            connect!(seat.drag().left, |d: &Self, _: &()| d.leave());
            connect!(seat.drag().dropped, |d: &Self, v: &Rc<DragOffer>| d
                .drop_event(v));
            connect!(seat.selection().selection_changed, |d: &Self, _: &()| d
                .deliver());
            connect!(seat.selection().recipient_changed, |d: &Self, _: &()| d
                .deliver());
        }
        this
    }
    fn live(&self) -> Option<(device::WlDataDevice, Rc<Server<ProtocolState>>, Client)> {
        self.lifetime.borrow().as_ref()?;
        let server = self.server.upgrade()?;
        let r = self.resource.upgrade().ok()?;
        let c = r.client()?;
        (!server.is_client_destroyed(&c.id())).then_some((r, server, c))
    }
    fn selection(&self, client: &Client, source: Option<Rc<DataSource>>, serial: u32) {
        let authorized = self
            .server
            .upgrade()
            .and_then(|s| s.recipient(&client.id()))
            .zip(self.controller.upgrade())
            .filter(|(r, c)| c.authorize(*r, serial));
        if let Some((_, controller)) = authorized {
            controller.set_source(source);
        } else if let Some(source) = source {
            source.cancel();
        }
    }
    fn emit_offer(
        &self,
        r: &device::WlDataDevice,
        s: &Rc<Server<ProtocolState>>,
        c: &Client,
        data: OfferData,
    ) -> Option<offer::WlDataOffer> {
        let lifetime = self.lifetime.borrow().as_ref().map(Rc::downgrade)?;
        let native = c
            .create_resource::<offer::WlDataOffer, _, ProtocolState>(&s.handle(), r.version(), ())
            .ok()?;
        r.data_offer(&native);
        let formats = match &data {
            OfferData::Selection(o) => o.formats(),
            OfferData::Drag(o) => o.formats(),
        };
        for mime in formats {
            if let Ok(mime) = std::str::from_utf8(mime) {
                native.offer(mime.to_owned());
            }
        }
        let mut connection = Subscription::default();
        if let OfferData::Drag(drag) = &data {
            if native.version() >= 3 {
                native.source_actions(action(drag.source_actions()));
                native.action(action(drag.action()));
                let weak = native.downgrade();
                let server = Rc::downgrade(s);
                connection = drag.action_changed.connect(move |v| {
                    if let (Some(s), Ok(r)) = (server.upgrade(), weak.upgrade()) {
                        if let Some(c) = r.client().filter(|c| !s.is_client_destroyed(&c.id())) {
                            r.action(action(v));
                            let _ = s.flush_client(&c.id());
                        }
                    }
                });
            }
        }
        let binding = Rc::new(OfferBinding {
            reference: ResourceReference::new(&native),
            data,
            device: lifetime,
            action_connection: connection,
        });
        self.offers
            .borrow_mut()
            .insert(native.id(), binding.clone());
        let mut issued = self.issued.borrow_mut();
        issued.retain(|w| w.strong_count() != 0);
        issued.push(Rc::downgrade(&binding));
        Some(native)
    }
    fn deliver(&self) {
        let Some((r, s, c)) = self.live() else {
            return;
        };
        let Some(controller) = self
            .controller
            .upgrade()
            .filter(|d| d.recipient().is_some() && d.recipient() == s.recipient(&c.id()))
        else {
            return;
        };
        let native = if controller.source().is_some() {
            let Some(o) = self.emit_offer(
                &r,
                &s,
                &c,
                OfferData::Selection(DataOffer::new(&controller)),
            ) else {
                return;
            };
            Some(o)
        } else {
            None
        };
        r.selection(native.as_ref());
        let _ = s.flush_client(&c.id());
    }
    fn enter(&self, id: SurfaceId, location: PointF) {
        let Some((r, s, c)) = self.live() else {
            return;
        };
        let Some(surface) = self
            .surfaces
            .resource_for_surface(id)
            .filter(|r| r.client().is_some_and(|owner| owner.id() == c.id()))
        else {
            return;
        };
        let Some(seat) = self.seat.upgrade() else {
            return;
        };
        let drag = seat.drag();
        if !drag.has_source()
            && !drag
                .origin()
                .and_then(|id| self.surfaces.resource_for_surface(id))
                .is_some_and(|r| r.client().is_some_and(|owner| owner.id() == c.id()))
        {
            return;
        }
        let Some(d) = drag.create_offer(r.version() < 3) else {
            return;
        };
        *self.drag_offer.borrow_mut() = Some(d.clone());
        let native = if drag.has_source() {
            let Some(o) = self.emit_offer(&r, &s, &c, OfferData::Drag(d)) else {
                self.drag_offer.borrow_mut().take();
                return;
            };
            Some(o)
        } else {
            None
        };
        let serial = s.serial_tracker().next_serial(EventType::OtherEvent);
        r.enter(serial, &surface, location.x, location.y, native.as_ref());
        let _ = s.flush_client(&c.id());
    }
    fn motion(&self, time: crate::input::types::Timestamp, location: PointF) {
        if self.drag_offer.borrow().is_some() {
            if let Some((r, s, c)) = self.live() {
                r.motion(timestamp_ms(time), location.x, location.y);
                let _ = s.flush_client(&c.id());
            }
        }
    }
    fn leave(&self) {
        let had = self.drag_offer.borrow_mut().take().is_some();
        if had {
            if let Some((r, s, c)) = self.live() {
                r.leave();
                let _ = s.flush_client(&c.id());
            }
        }
    }
    fn drop_event(&self, drag: &Rc<DragOffer>) {
        if self
            .drag_offer
            .borrow()
            .as_ref()
            .is_some_and(|o| Rc::ptr_eq(o, drag))
        {
            if let Some((r, s, c)) = self.live() {
                r.drop();
                let _ = s.flush_client(&c.id());
            }
        }
    }
    fn shutdown(&self) -> Option<Rc<Seat>> {
        if self.lifetime.borrow_mut().take().is_none() {
            return None;
        }
        self.connections.borrow_mut().clear();
        let issued = std::mem::take(&mut *self.issued.borrow_mut());
        for offer in issued.into_iter().filter_map(|w| w.upgrade()) {
            offer.invalidate();
        }
        if let Some(drag) = self.drag_offer.borrow_mut().take() {
            drag.invalidate();
        }
        let seat = self
            .seat
            .upgrade()
            .filter(|s| self.owns_drag.replace(false) && s.drag().active());
        if let Some(seat) = &seat {
            seat.drag().request_cancel();
        }
        seat
    }
}
impl Drop for DeviceBinding {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub fn create_data_device_manager_global(
    server: &Rc<Server<ProtocolState>>,
    seat: &Rc<Seat>,
) -> io::Result<GlobalId> {
    let id = server
        .with_state(|state| {
            state
                .seats
                .iter()
                .find_map(|(id, b)| Rc::ptr_eq(b.seat(), seat).then_some(*id))
        })?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "seat global not registered"))?;
    Ok(server
        .handle()
        .create_global::<ProtocolState, manager::WlDataDeviceManager, _>(VERSION, id))
}
fn source_for(
    state: &ProtocolState,
    client: &Client,
    resource: &source::WlDataSource,
) -> Option<Rc<SourceBinding>> {
    state
        .data_sources
        .get(&resource.id())
        .filter(|b| {
            b.reference.identifies(resource)
                && resource.client().is_some_and(|c| c.id() == client.id())
        })
        .cloned()
}
/// Original xdg-toplevel-drag integration can claim only an unused source.
pub fn claim_drag_source(
    state: &ProtocolState,
    client: &Client,
    resource: &source::WlDataSource,
) -> Option<Rc<DataSource>> {
    let source = source_for(state, client, resource)?;
    if !source.data.alive() || source.data.used() || source.drag_only.replace(true) {
        return None;
    }
    Some(source.data.clone())
}
impl GlobalDispatch<manager::WlDataDeviceManager, SeatId> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::WlDataDeviceManager>,
        data: &SeatId,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, *data);
    }
}
impl Dispatch<manager::WlDataDeviceManager, SeatId> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &manager::WlDataDeviceManager,
        request: manager::Request,
        data: &SeatId,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::CreateDataSource { id } => {
                let r = init.init(id, ());
                state
                    .data_sources
                    .insert(r.id(), SourceBinding::new(&r, state.server.clone()));
            }
            manager::Request::GetDataDevice { id, seat } => {
                let r = init.init(id, ());
                let seat = state.seat_from_resource(&seat).filter(|_| {
                    seat.client().is_some_and(|c| c.id() == client.id())
                        && seat.data::<SeatData>().is_some_and(|id| id.0 == *data)
                });
                let d = DeviceBinding::new(
                    &r,
                    state.server.clone(),
                    seat,
                    state.surface_resources.clone(),
                    state.data_offers.clone(),
                );
                state.data_devices.insert(r.id(), d.clone());
                d.deliver();
            }
            _ => {}
        }
    }
}
impl Dispatch<source::WlDataSource, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &source::WlDataSource,
        request: source::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(b) = state.data_sources.get(&r.id()) else {
            return;
        };
        match request {
            source::Request::Offer { mime_type } => {
                b.data.offer(mime_type.as_bytes());
            }
            source::Request::SetActions { dnd_actions } => {
                let actions: u32 = dnd_actions.into();
                if actions & !ACTION_MASK != 0 {
                    r.post_error(source::Error::InvalidActionMask, "invalid action mask");
                } else if b.actions_set.get() || b.data.used() {
                    r.post_error(
                        source::Error::InvalidSource,
                        "source already configured or used",
                    );
                } else {
                    b.actions_set.set(true);
                    b.actions.set(actions);
                }
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &source::WlDataSource, _: &()) {
        if let Some(b) = state.data_sources.remove(&r.id()) {
            b.data.invalidate();
            // Invalidation revokes the active drag immediately; finish the
            // existing controller's pending hierarchy teardown before dispatch returns.
            let seats: Vec<_> = state.seats.values().map(|s| s.seat().clone()).collect();
            state.surfaces.mutate_when_idle(move |tree| {
                for seat in seats {
                    seat.drag().flush_pending(tree);
                }
            });
        }
    }
}
impl Dispatch<device::WlDataDevice, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &device::WlDataDevice,
        request: device::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(d) = state.data_devices.get(&r.id()).cloned() else {
            return;
        };
        match request {
            device::Request::SetSelection { source, serial } => {
                let b = match source.as_ref() {
                    Some(r) => {
                        let Some(b) = source_for(state, client, r) else {
                            return;
                        };
                        Some(b)
                    }
                    None => None,
                };
                if let Some(b) = &b {
                    if b.data.used() || !b.data.alive() {
                        return;
                    }
                    if b.actions_set.get() || b.drag_only.get() {
                        source.unwrap().post_error(
                            source::Error::InvalidSource,
                            "drag source cannot be a selection",
                        );
                        return;
                    }
                }
                d.selection(client, b.map(|b| b.data.clone()), serial);
            }
            device::Request::StartDrag {
                source,
                origin,
                icon,
                serial,
            } => {
                let b = match source.as_ref() {
                    Some(r) => {
                        let Some(b) = source_for(state, client, r) else {
                            return;
                        };
                        Some(b)
                    }
                    None => None,
                };
                if b.as_ref().is_some_and(|s| s.data.used() || !s.data.alive()) {
                    r.post_error(device::Error::UsedSource, "source has already been used");
                    return;
                }
                let origin_id = state
                    .surface_resources
                    .surface_from_resource(&origin)
                    .filter(|_| origin.client().is_some_and(|c| c.id() == client.id()));
                let icon_id = icon
                    .as_ref()
                    .and_then(|r| state.surface_resources.surface_from_resource(r));
                let server = state.server();
                state.mutate_surfaces(|tree| {
                    if icon_id.is_some_and(|id| {
                        !tree.can_assign_auxiliary_role(id, AuxiliaryRoleKind::DragIcon)
                    }) {
                        r.post_error(device::Error::Role, "icon already has a role");
                        return;
                    }
                    let seat = d.seat.upgrade();
                    let button = seat
                        .as_ref()
                        .map_or(0, |s| s.drag_serial(origin_id, serial));
                    let touch = seat
                        .as_ref()
                        .filter(|_| {
                            button == 0
                                && server.as_ref().is_some_and(|t| {
                                    t.serial_tracker().event_type(serial)
                                        == Some(EventType::TouchDown)
                                })
                        })
                        .and_then(|s| s.touch_point_on(tree, origin_id, None));
                    let valid = seat.as_ref().is_some_and(|s| {
                        d.controller.upgrade().is_some()
                            && (button != 0 || touch.is_some())
                            && origin_id.is_some_and(|id| tree.is_mapped(id))
                            && !s.drag().busy()
                            && s.cursor_override().is_none()
                            && icon_id != origin_id
                    });
                    if !valid {
                        if let Some(b) = b {
                            b.data.mark_used();
                            b.data.cancel();
                        }
                        return;
                    }
                    let seat = seat.unwrap();
                    let origin = origin_id.unwrap();
                    let actions = b.as_ref().map_or(0, |s| s.actions.get());
                    let source = b.map(|b| b.data.clone());
                    d.owns_drag.set(true);
                    let started = if let Some(touch) = touch {
                        seat.drag().start_touch(
                            tree,
                            origin,
                            icon_id,
                            source,
                            actions,
                            touch.id,
                            touch.location,
                        )
                    } else {
                        seat.drag()
                            .start(tree, origin, icon_id, source, actions, button)
                    };
                    if !started {
                        d.owns_drag.set(false);
                    }
                });
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &device::WlDataDevice, _: &()) {
        if let Some(d) = state.data_devices.remove(&r.id()) {
            if let Some(seat) = d.shutdown() {
                state
                    .surfaces
                    .mutate_when_idle(move |tree| seat.drag().flush_pending(tree));
            }
        }
    }
}
impl Dispatch<offer::WlDataOffer, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &offer::WlDataOffer,
        request: offer::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let binding = state
            .data_offers
            .borrow()
            .get(&r.id())
            .filter(|b| b.reference.identifies(r))
            .cloned();
        let Some(b) = binding else {
            return;
        };
        match request {
            offer::Request::Accept { mime_type, .. } => {
                if let Some(d) = b.drag().filter(|_| b.device_live()) {
                    if d.state() == DragOfferState::Finished {
                        r.post_error(offer::Error::InvalidOffer, "offer already finished");
                        return;
                    }
                    d.accept(mime_type.as_deref().map(str::as_bytes));
                }
            }
            offer::Request::Receive { mime_type, fd } => {
                if !b.device_live() {
                    return;
                }
                if let Some(d) = b.drag() {
                    if d.state() == DragOfferState::Finished {
                        r.post_error(offer::Error::InvalidOffer, "offer already finished");
                        return;
                    }
                    d.receive(mime_type.as_bytes(), fd);
                } else if let OfferData::Selection(o) = &b.data {
                    o.receive(mime_type.as_bytes(), fd);
                }
            }
            offer::Request::Finish => {
                if !b.device_live() || !b.drag().is_some_and(|d| d.finish()) {
                    r.post_error(
                        offer::Error::InvalidFinish,
                        "offer has no accepted, completed drop",
                    );
                }
            }
            offer::Request::SetActions {
                dnd_actions,
                preferred_action,
            } => {
                let actions: u32 = dnd_actions.into();
                let preferred: u32 = preferred_action.into();
                let invalid_preferred = preferred & !actions != 0 || preferred.count_ones() > 1;
                if actions & !ACTION_MASK == 0 && !invalid_preferred {
                    if let Some(d) = b.drag() {
                        if d.state() == DragOfferState::Finished {
                            r.post_error(offer::Error::InvalidOffer, "offer already finished");
                            return;
                        }
                        if d.state() == DragOfferState::Dropped
                            && d.action() == 4
                            && preferred != 0
                            && preferred & d.source_actions() == 0
                        {
                            r.post_error(
                                offer::Error::InvalidAction,
                                "action is not offered by source",
                            );
                            return;
                        }
                        if b.device_live() {
                            d.set_actions(actions, preferred);
                        }
                        return;
                    }
                }
                let error = if actions & !ACTION_MASK != 0 {
                    offer::Error::InvalidActionMask
                } else if invalid_preferred {
                    offer::Error::InvalidAction
                } else {
                    offer::Error::InvalidOffer
                };
                r.post_error(error, "selection does not accept drag actions");
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &offer::WlDataOffer, _: &()) {
        let b = state.data_offers.borrow_mut().remove(&r.id());
        drop(b);
    }
}
