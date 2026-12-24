// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    ProtocolState,
    wl_seat::{SeatData, SeatId},
};
use crate::{
    clipboard::selection::{DataOffer, DataSource, DataSourceDelegate, SelectionController},
    input::seat::Seat,
    wayland::{resource_reference::ResourceReference, server::Server},
};
use lawn_toolkit::base::signal::Subscription;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io,
    os::fd::{AsFd, OwnedFd},
    rc::{Rc, Weak},
};
use wayland_protocols::wp::primary_selection::zv1::server::{
    zwp_primary_selection_device_manager_v1 as manager, zwp_primary_selection_device_v1 as device,
    zwp_primary_selection_offer_v1 as offer, zwp_primary_selection_source_v1 as source,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId, ObjectId},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeviceId(u64);
pub(super) struct PrimarySource {
    reference: ResourceReference,
    data: Rc<DataSource>,
}
struct SourceDelegate {
    server: Weak<Server<ProtocolState>>,
    resource: WlWeak<source::ZwpPrimarySelectionSourceV1>,
    data: RefCell<Weak<DataSource>>,
}
impl SourceDelegate {
    fn live(
        &self,
    ) -> Option<(
        source::ZwpPrimarySelectionSourceV1,
        Rc<Server<ProtocolState>>,
        Client,
    )> {
        let server = self.server.upgrade()?;
        let resource = self.resource.upgrade().ok()?;
        let client = resource.client()?;
        (!server.is_client_destroyed(&client.id())).then_some((resource, server, client))
    }
}
impl DataSourceDelegate for SourceDelegate {
    fn send(&self, mime: &[u8], fd: OwnedFd) {
        if !self
            .data
            .borrow()
            .upgrade()
            .is_some_and(|d| d.alive() && d.supports(mime))
        {
            return;
        }
        if let (Some((resource, server, client)), Ok(mime)) =
            (self.live(), std::str::from_utf8(mime))
        {
            resource.send(mime.to_owned(), fd.as_fd());
            let _ = server.flush_client(&client.id());
        }
    }
    fn cancelled(&self) {
        if let Some((resource, _, _)) = self.live() {
            resource.cancelled();
        }
    }
}
pub(super) struct PrimaryDevice {
    id: DeviceId,
    resource: WlWeak<device::ZwpPrimarySelectionDeviceV1>,
    server: Weak<Server<ProtocolState>>,
    controller: Weak<SelectionController>,
    authorization: Weak<SelectionController>,
    focused: Cell<bool>,
    offers: RefCell<HashMap<ObjectId, (ResourceReference, Rc<DataOffer>)>>,
    _selection_changed: Subscription,
    _recipient_changed: Subscription,
}
impl PrimaryDevice {
    fn new(
        id: DeviceId,
        resource: &device::ZwpPrimarySelectionDeviceV1,
        server: Weak<Server<ProtocolState>>,
        seat: Option<Rc<Seat>>,
    ) -> Rc<Self> {
        let controller = seat.as_ref().map(|s| s.primary_selection().clone());
        Rc::new_cyclic(|weak: &Weak<Self>| {
            let connect = |signal: &lawn_toolkit::base::signal::Signal<()>| {
                let weak = weak.clone();
                signal.connect(move |_| {
                    if let Some(device) = weak.upgrade() {
                        device.deliver();
                    }
                })
            };
            Self {
                id,
                resource: resource.downgrade(),
                server,
                controller: controller.as_ref().map(Rc::downgrade).unwrap_or_default(),
                authorization: seat
                    .as_ref()
                    .map(|s| Rc::downgrade(s.selection()))
                    .unwrap_or_default(),
                focused: Cell::new(false),
                offers: RefCell::default(),
                _selection_changed: controller
                    .as_ref()
                    .map(|c| connect(&c.selection_changed))
                    .unwrap_or_default(),
                _recipient_changed: controller
                    .as_ref()
                    .map(|c| connect(&c.recipient_changed))
                    .unwrap_or_default(),
            }
        })
    }
    fn live(
        &self,
    ) -> Option<(
        device::ZwpPrimarySelectionDeviceV1,
        Rc<Server<ProtocolState>>,
        Client,
    )> {
        let server = self.server.upgrade()?;
        let resource = self.resource.upgrade().ok()?;
        let client = resource.client()?;
        (!server.is_client_destroyed(&client.id())).then_some((resource, server, client))
    }
    fn deliver(&self) {
        let Some((resource, server, client)) = self.live() else {
            return;
        };
        let controller = self.controller.upgrade();
        let eligible = controller.as_ref().is_some_and(|c| {
            c.recipient().is_some() && c.recipient() == server.recipient(&client.id())
        });
        let was_focused = self.focused.replace(eligible);
        if !eligible && !was_focused {
            return;
        }
        let mut native_offer = None;
        if let Some(controller) = controller.filter(|c| eligible && c.source().is_some()) {
            let Ok(native) = client
                .create_resource::<offer::ZwpPrimarySelectionOfferV1, _, ProtocolState>(
                    &server.handle(),
                    1,
                    self.id,
                )
            else {
                return;
            };
            let data = DataOffer::new(&controller);
            self.offers
                .borrow_mut()
                .insert(native.id(), (ResourceReference::new(&native), data.clone()));
            resource.data_offer(&native);
            for mime in data.formats() {
                if let Ok(mime) = std::str::from_utf8(mime) {
                    native.offer(mime.to_owned());
                }
            }
            native_offer = Some(native);
        }
        resource.selection(native_offer.as_ref());
        let _ = server.flush_client(&client.id());
    }
    fn select(&self, client: &Client, source: Option<Rc<DataSource>>, serial: u32) {
        let authorized = self
            .server
            .upgrade()
            .and_then(|server| server.recipient(&client.id()))
            .zip(self.authorization.upgrade())
            .zip(self.controller.upgrade())
            .filter(|((recipient, auth), controller)| {
                auth.authorize_for(*recipient, serial, controller)
            });
        if let Some((_, controller)) = authorized {
            controller.set_source(source);
        } else if let Some(source) = source {
            source.cancel();
        }
    }
}

pub fn create_primary_selection_global(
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
        .create_global::<ProtocolState, manager::ZwpPrimarySelectionDeviceManagerV1, _>(1, id))
}
impl GlobalDispatch<manager::ZwpPrimarySelectionDeviceManagerV1, SeatId> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<manager::ZwpPrimarySelectionDeviceManagerV1>,
        data: &SeatId,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, *data);
    }
}
impl Dispatch<manager::ZwpPrimarySelectionDeviceManagerV1, SeatId> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &manager::ZwpPrimarySelectionDeviceManagerV1,
        request: manager::Request,
        data: &SeatId,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::CreateSource { id } => {
                let resource = init.init(id, ());
                let delegate = Rc::new(SourceDelegate {
                    server: state.server.clone(),
                    resource: resource.downgrade(),
                    data: RefCell::default(),
                });
                let data = DataSource::new(delegate.clone());
                *delegate.data.borrow_mut() = Rc::downgrade(&data);
                state.primary_sources.insert(
                    resource.id(),
                    PrimarySource {
                        reference: ResourceReference::new(&resource),
                        data,
                    },
                );
            }
            manager::Request::GetDevice { id, seat } => {
                state.next_primary_device = state
                    .next_primary_device
                    .checked_add(1)
                    .expect("primary device identity exhaustion");
                let id_data = DeviceId(state.next_primary_device);
                let resource = init.init(id, id_data);
                let seat = state.seat_from_resource(&seat).filter(|_| {
                    seat.client().is_some_and(|c| c.id() == client.id())
                        && seat.data::<SeatData>().is_some_and(|id| id.0 == *data)
                });
                let binding = PrimaryDevice::new(id_data, &resource, state.server.clone(), seat);
                state.primary_devices.insert(id_data, binding.clone());
                binding.deliver();
            }
            _ => {}
        }
    }
}
impl Dispatch<source::ZwpPrimarySelectionSourceV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &source::ZwpPrimarySelectionSourceV1,
        request: source::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let source::Request::Offer { mime_type } = request {
            if let Some(source) = state.primary_sources.get(&resource.id()) {
                source.data.offer(mime_type.as_bytes());
            }
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        resource: &source::ZwpPrimarySelectionSourceV1,
        _: &(),
    ) {
        if let Some(binding) = state.primary_sources.remove(&resource.id()) {
            binding.data.invalidate();
        }
    }
}
impl Dispatch<device::ZwpPrimarySelectionDeviceV1, DeviceId> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &device::ZwpPrimarySelectionDeviceV1,
        request: device::Request,
        data: &DeviceId,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let device::Request::SetSelection { source, serial } = request {
            let source = match source {
                Some(native) => {
                    let Some(binding) = state.primary_sources.get(&native.id()).filter(|b| {
                        b.reference.identifies(&native)
                            && native.client().is_some_and(|c| c.id() == client.id())
                    }) else {
                        return;
                    };
                    if !binding.data.alive() || binding.data.used() {
                        return;
                    }
                    Some(binding.data.clone())
                }
                None => None,
            };
            if let Some(device) = state.primary_devices.get(data).cloned() {
                device.select(client, source, serial);
            }
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        _: &device::ZwpPrimarySelectionDeviceV1,
        data: &DeviceId,
    ) {
        state.primary_devices.remove(data);
    }
}
impl Dispatch<offer::ZwpPrimarySelectionOfferV1, DeviceId> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &offer::ZwpPrimarySelectionOfferV1,
        request: offer::Request,
        data: &DeviceId,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let offer::Request::Receive { mime_type, fd } = request {
            let offer = state.primary_devices.get(data).and_then(|d| {
                d.offers
                    .borrow()
                    .get(&resource.id())
                    .filter(|(r, _)| r.identifies(resource))
                    .map(|(_, o)| o.clone())
            });
            if let Some(offer) = offer {
                offer.receive(mime_type.as_bytes(), fd);
            }
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        resource: &offer::ZwpPrimarySelectionOfferV1,
        data: &DeviceId,
    ) {
        if let Some(device) = state.primary_devices.get(data) {
            device.offers.borrow_mut().remove(&resource.id());
        }
    }
}
