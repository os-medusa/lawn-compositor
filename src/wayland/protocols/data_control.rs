// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    ProtocolState,
    wl_seat::{SeatData, SeatId},
};
use crate::{
    clipboard::selection::{DataSource, DataSourceDelegate, SelectionController},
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
    sync::Arc,
};
use wayland_protocols::ext::data_control::v1::server::{
    ext_data_control_device_v1 as ed, ext_data_control_manager_v1 as em,
    ext_data_control_offer_v1 as eo, ext_data_control_source_v1 as es,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId, ObjectId},
};

/// Source protocol interfaces are identical in opcode order but not native
/// resource identity. Share the selection machinery, not the wire objects.
pub mod wlr_protocol {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/wlr-data-control-unstable-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/wlr-data-control-unstable-v1.xml");
}
use wlr_protocol::{
    zwlr_data_control_device_v1 as wd, zwlr_data_control_manager_v1 as wm,
    zwlr_data_control_offer_v1 as wo, zwlr_data_control_source_v1 as ws,
};

pub type Authorize = Arc<dyn Fn(&Client) -> bool + Send + Sync>;
#[derive(Clone)]
pub struct GlobalData {
    seat: SeatId,
    authorize: Authorize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeviceId(u64);
pub(super) struct SourceBinding {
    reference: ResourceReference,
    data: Rc<DataSource>,
    authorize: Authorize,
}
enum SourceWire {
    Ext(WlWeak<es::ExtDataControlSourceV1>),
    Wlr(WlWeak<ws::ZwlrDataControlSourceV1>),
}
struct SourceDelegate {
    resource: SourceWire,
    server: Weak<Server<ProtocolState>>,
    authorize: Authorize,
    seat: Weak<Seat>,
    data: RefCell<Weak<DataSource>>,
}
impl DataSourceDelegate for SourceDelegate {
    fn send(&self, mime: &[u8], fd: OwnedFd) {
        if !seat_clear(&self.seat) {
            return;
        }
        if !self
            .data
            .borrow()
            .upgrade()
            .is_some_and(|s| s.alive() && s.supports(mime))
        {
            return;
        }
        let (Some(server), Ok(mime)) = (self.server.upgrade(), std::str::from_utf8(mime)) else {
            return;
        };
        macro_rules! send {
            ($r:expr) => {
                if let Ok(r) = $r.upgrade() {
                    if let Some(c) = r
                        .client()
                        .filter(|c| !server.is_client_destroyed(&c.id()) && (self.authorize)(c))
                    {
                        r.send(mime.to_owned(), fd.as_fd());
                        let _ = server.flush_client(&c.id());
                    }
                }
            };
        }
        match &self.resource {
            SourceWire::Ext(r) => send!(r),
            SourceWire::Wlr(r) => send!(r),
        }
        // Owned descriptor closes on every path, including unavailable wire.
    }
    fn cancelled(&self) {
        let Some(server) = self.server.upgrade() else {
            return;
        };
        macro_rules! cancel {
            ($r:expr) => {
                if let Ok(r) = $r.upgrade() {
                    if let Some(c) = r.client().filter(|c| !server.is_client_destroyed(&c.id())) {
                        r.cancelled();
                        let _ = server.flush_client(&c.id());
                    }
                }
            };
        }
        match &self.resource {
            SourceWire::Ext(r) => cancel!(r),
            SourceWire::Wlr(r) => cancel!(r),
        }
    }
}
struct Offer {
    reference: ResourceReference,
    controller: Weak<SelectionController>,
    source: Weak<DataSource>,
    lifetime: Weak<()>,
    formats: Vec<Vec<u8>>,
    generation: u64,
}
impl Offer {
    fn new<R: Resource>(
        native: &R,
        selection: &Rc<SelectionController>,
        source: &Rc<DataSource>,
        lifetime: &Rc<()>,
    ) -> Self {
        Self {
            reference: ResourceReference::new(native),
            controller: Rc::downgrade(selection),
            source: Rc::downgrade(source),
            lifetime: Rc::downgrade(lifetime),
            formats: source.formats(),
            generation: selection.generation(),
        }
    }
    fn receive(&self, mime: &[u8], fd: OwnedFd) {
        if self.lifetime.upgrade().is_none()
            || !self
                .controller
                .upgrade()
                .is_some_and(|c| !c.is_isolated() && c.generation() == self.generation)
            || !self.formats.iter().any(|f| f == mime)
        {
            return;
        }
        if let Some(source) = self.source.upgrade().filter(|s| s.alive()) {
            source.send(mime, fd);
        }
    }
}
fn seat_clear(seat: &Weak<Seat>) -> bool {
    seat.upgrade()
        .is_some_and(|s| s.session_gate().is_none_or(|g| !g.restricts_input()))
}
enum DeviceWire {
    Ext(WlWeak<ed::ExtDataControlDeviceV1>),
    Wlr(WlWeak<wd::ZwlrDataControlDeviceV1>),
}
pub(super) struct Device {
    id: DeviceId,
    resource: DeviceWire,
    server: Weak<Server<ProtocolState>>,
    authorize: Authorize,
    seat: Weak<Seat>,
    finished: Cell<bool>,
    controller: Weak<SelectionController>,
    primary: Weak<SelectionController>,
    lifetime: RefCell<Option<Rc<()>>>,
    offers: RefCell<HashMap<ObjectId, Rc<Offer>>>,
    _selection_changed: Subscription,
    _primary_changed: Subscription,
    _controller_destroyed: Subscription,
}
impl Device {
    fn new(
        id: DeviceId,
        resource: DeviceWire,
        server: Weak<Server<ProtocolState>>,
        seat: Option<Rc<Seat>>,
        authorize: Authorize,
        primary: bool,
    ) -> Rc<Self> {
        let controller = seat.as_ref().map(|s| s.selection().clone());
        let primary = seat
            .as_ref()
            .filter(|_| primary)
            .map(|s| s.primary_selection().clone());
        Rc::new_cyclic(|weak: &Weak<Self>| {
            let connect = |c: &Rc<SelectionController>, primary: bool| {
                let weak = weak.clone();
                c.selection_changed.connect(move |_| {
                    if let Some(d) = weak.upgrade() {
                        d.deliver(primary);
                    }
                })
            };
            let destruction = controller
                .as_ref()
                .map(|c| {
                    let weak = weak.clone();
                    c.destroyed.connect(move |_| {
                        if let Some(d) = weak.upgrade() {
                            d.finish();
                        }
                    })
                })
                .unwrap_or_default();
            Self {
                id,
                resource,
                server,
                authorize,
                seat: seat.as_ref().map(Rc::downgrade).unwrap_or_default(),
                finished: Cell::new(false),
                controller: controller.as_ref().map(Rc::downgrade).unwrap_or_default(),
                primary: primary.as_ref().map(Rc::downgrade).unwrap_or_default(),
                lifetime: RefCell::new(controller.as_ref().map(|_| Rc::new(()))),
                offers: RefCell::default(),
                _selection_changed: controller
                    .as_ref()
                    .map(|c| connect(c, false))
                    .unwrap_or_default(),
                _primary_changed: primary
                    .as_ref()
                    .map(|c| connect(c, true))
                    .unwrap_or_default(),
                _controller_destroyed: destruction,
            }
        })
    }
    fn finish(&self) {
        if self.finished.replace(true) {
            return;
        }
        self.lifetime.borrow_mut().take();
        self.offers.borrow_mut().clear();
        let Some(server) = self.server.upgrade() else {
            return;
        };
        macro_rules! done {
            ($r:expr) => {
                if let Ok(r) = $r.upgrade() {
                    if let Some(c) = r.client().filter(|c| !server.is_client_destroyed(&c.id())) {
                        r.finished();
                        let _ = server.flush_client(&c.id());
                    }
                }
            };
        }
        match &self.resource {
            DeviceWire::Ext(r) => done!(r),
            DeviceWire::Wlr(r) => done!(r),
        }
    }
    fn access_allowed(&self, client: &Client) -> bool {
        if !(self.authorize)(client) {
            self.finish();
            return false;
        }
        !self.finished.get() && seat_clear(&self.seat)
    }
    fn selection(&self, primary: bool) -> Option<Rc<SelectionController>> {
        if self.lifetime.borrow().is_none() || !seat_clear(&self.seat) {
            return None;
        }
        let controller = if primary {
            self.primary.upgrade()
        } else {
            self.controller.upgrade()
        };
        controller.filter(|c| !c.is_isolated())
    }
    fn deliver_all(&self) {
        if self.controller.upgrade().is_none() {
            self.finish();
            return;
        }
        self.deliver(false);
        if self.primary.upgrade().is_some() {
            self.deliver(true);
        }
    }
    fn deliver(&self, primary: bool) {
        let Some(server) = self.server.upgrade() else {
            return;
        };
        macro_rules! deliver {
            ($weak:expr,$offer:path) => {{
                let Ok(r) = $weak.upgrade() else {
                    return;
                };
                let Some(c) = r.client().filter(|c| !server.is_client_destroyed(&c.id())) else {
                    return;
                };
                if !(self.authorize)(&c) {
                    self.finish();
                    return;
                }
                if self.finished.get() {
                    return;
                }
                let mut native = None;
                // Null is safe to disclose while blocked, and clears a client's
                // stale selection view. Never create an offer until authorized.
                if let (Some(selection), Some(lifetime)) =
                    (self.selection(primary), self.lifetime.borrow().clone())
                    && let Some(source) = selection.source()
                {
                    let Ok(o) = c.create_resource::<$offer, DeviceId, ProtocolState>(
                        &server.handle(),
                        1,
                        self.id,
                    ) else {
                        return;
                    };
                    let data = Rc::new(Offer::new(&o, &selection, &source, &lifetime));
                    self.offers.borrow_mut().insert(o.id(), data.clone());
                    r.data_offer(&o);
                    for mime in &data.formats {
                        if let Ok(mime) = std::str::from_utf8(mime) {
                            o.offer(mime.to_owned());
                        }
                    }
                    native = Some(o);
                }
                if primary {
                    r.primary_selection(native.as_ref());
                } else {
                    r.selection(native.as_ref());
                }
                let _ = server.flush_client(&c.id());
            }};
        }
        match &self.resource {
            DeviceWire::Ext(r) => deliver!(r, eo::ExtDataControlOfferV1),
            DeviceWire::Wlr(r) => deliver!(r, wo::ZwlrDataControlOfferV1),
        }
    }
}
pub fn create_data_control_globals(
    server: &Rc<Server<ProtocolState>>,
    seat: &Rc<Seat>,
    authorize: Authorize,
) -> io::Result<(GlobalId, GlobalId)> {
    let seat = server
        .with_state(|s| {
            s.seats
                .iter()
                .find_map(|(id, b)| Rc::ptr_eq(b.seat(), seat).then_some(*id))
        })?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "seat global not registered"))?;
    let data = GlobalData { seat, authorize };
    Ok((
        server
            .handle()
            .create_global::<ProtocolState, em::ExtDataControlManagerV1, _>(1, data.clone()),
        server
            .handle()
            .create_global::<ProtocolState, wm::ZwlrDataControlManagerV1, _>(2, data),
    ))
}
macro_rules! wire {
    ($mgr:ident,$mt:ident,$dev:ident,$dt:ident,$src:ident,$st:ident,$off:ident,$ot:ident,$variant:ident,$primary:expr) => {
        impl GlobalDispatch<$mgr::$mt, GlobalData> for ProtocolState {
            fn can_view(client: Client, data: &GlobalData) -> bool {
                (data.authorize)(&client)
            }
            fn bind(
                _: &mut Self,
                display: &DisplayHandle,
                client: &Client,
                r: New<$mgr::$mt>,
                data: &GlobalData,
                init: &mut DataInit<'_, Self>,
            ) {
                init.init(r, data.clone());
                if !(data.authorize)(client) {
                    client.kill(
                        display,
                        wayland_backend::protocol::ProtocolError {
                            code: 3,
                            object_id: 1,
                            object_interface: "wl_display".into(),
                            message: "data control requires a trusted clipboard client".into(),
                        },
                    );
                }
            }
        }
        impl Dispatch<$mgr::$mt, GlobalData> for ProtocolState {
            fn request(
                state: &mut Self,
                client: &Client,
                _: &$mgr::$mt,
                request: $mgr::Request,
                data: &GlobalData,
                _: &DisplayHandle,
                init: &mut DataInit<'_, Self>,
            ) {
                match request {
                    $mgr::Request::CreateDataSource { id } => {
                        let r = init.init(id, ());
                        if !(data.authorize)(client) {
                            return;
                        }
                        let Some(seat) = state.seats.get(&data.seat).map(|s| s.seat().clone())
                        else {
                            return;
                        };
                        let delegate = Rc::new(SourceDelegate {
                            resource: SourceWire::$variant(r.downgrade()),
                            server: state.server.clone(),
                            authorize: data.authorize.clone(),
                            seat: Rc::downgrade(&seat),
                            data: RefCell::default(),
                        });
                        let source = DataSource::new(delegate.clone());
                        *delegate.data.borrow_mut() = Rc::downgrade(&source);
                        state.control_sources.insert(
                            r.id(),
                            SourceBinding {
                                reference: ResourceReference::new(&r),
                                data: source,
                                authorize: data.authorize.clone(),
                            },
                        );
                    }
                    $mgr::Request::GetDataDevice { id, seat } => {
                        state.next_control_device = state
                            .next_control_device
                            .checked_add(1)
                            .expect("data control device identity");
                        let device_id = DeviceId(state.next_control_device);
                        let r = init.init(id, device_id);
                        let model = state.seat_from_resource(&seat).filter(|_| {
                            (data.authorize)(client)
                                && seat.client().is_some_and(|c| c.id() == client.id())
                                && seat.data::<SeatData>().is_some_and(|id| id.0 == data.seat)
                        });
                        let primary = ($primary)(r.version());
                        let d = Device::new(
                            device_id,
                            DeviceWire::$variant(r.downgrade()),
                            state.server.clone(),
                            model,
                            data.authorize.clone(),
                            primary,
                        );
                        state.control_devices.insert(device_id, d.clone());
                        d.deliver_all();
                    }
                    _ => {}
                }
            }
        }
        impl Dispatch<$src::$st, ()> for ProtocolState {
            fn request(
                state: &mut Self,
                client: &Client,
                r: &$src::$st,
                request: $src::Request,
                _: &(),
                _: &DisplayHandle,
                _: &mut DataInit<'_, Self>,
            ) {
                if let $src::Request::Offer { mime_type } = request {
                    if let Some(binding) = state
                        .control_sources
                        .get(&r.id())
                        .filter(|b| b.reference.identifies(r) && (b.authorize)(client))
                    {
                        if binding.data.used() {
                            r.post_error(
                                $src::Error::InvalidOffer,
                                "cannot add MIME types to a used source",
                            );
                            return;
                        }
                        binding.data.offer(mime_type.as_bytes());
                    }
                }
            }
            fn destroyed(state: &mut Self, _: ClientId, r: &$src::$st, _: &()) {
                if let Some(b) = state.control_sources.remove(&r.id()) {
                    b.data.invalidate();
                }
            }
        }
        impl Dispatch<$dev::$dt, DeviceId> for ProtocolState {
            fn request(
                state: &mut Self,
                client: &Client,
                r: &$dev::$dt,
                request: $dev::Request,
                id: &DeviceId,
                _: &DisplayHandle,
                _: &mut DataInit<'_, Self>,
            ) {
                let (source, primary) = match request {
                    $dev::Request::SetSelection { source } => (source, false),
                    $dev::Request::SetPrimarySelection { source } => (source, true),
                    _ => return,
                };
                let Some(selection) = state.control_devices.get(id).and_then(|d| {
                    d.access_allowed(client)
                        .then(|| d.selection(primary))
                        .flatten()
                }) else {
                    return;
                };
                let source = match source {
                    Some(native) => {
                        let Some(b) = state.control_sources.get(&native.id()).filter(|b| {
                            b.reference.identifies(&native)
                                && (b.authorize)(client)
                                && native.client().is_some_and(|c| c.id() == client.id())
                        }) else {
                            return;
                        };
                        if b.data.used() {
                            r.post_error($dev::Error::UsedSource, "source was already used");
                            return;
                        }
                        Some(b.data.clone())
                    }
                    None => None,
                };
                selection.set_source(source);
            }
            fn destroyed(state: &mut Self, _: ClientId, _: &$dev::$dt, id: &DeviceId) {
                state.control_devices.remove(id);
            }
        }
        impl Dispatch<$off::$ot, DeviceId> for ProtocolState {
            fn request(
                state: &mut Self,
                client: &Client,
                r: &$off::$ot,
                request: $off::Request,
                id: &DeviceId,
                _: &DisplayHandle,
                _: &mut DataInit<'_, Self>,
            ) {
                if let $off::Request::Receive { mime_type, fd } = request {
                    let offer = state
                        .control_devices
                        .get(id)
                        .filter(|d| d.access_allowed(client))
                        .and_then(|d| {
                            d.offers
                                .borrow()
                                .get(&r.id())
                                .filter(|o| o.reference.identifies(r))
                                .cloned()
                        });
                    if let Some(o) = offer {
                        o.receive(mime_type.as_bytes(), fd);
                    }
                }
            }
            fn destroyed(state: &mut Self, _: ClientId, r: &$off::$ot, id: &DeviceId) {
                if let Some(d) = state.control_devices.get(id) {
                    d.offers.borrow_mut().remove(&r.id());
                }
            }
        }
    };
}
wire!(
    em,
    ExtDataControlManagerV1,
    ed,
    ExtDataControlDeviceV1,
    es,
    ExtDataControlSourceV1,
    eo,
    ExtDataControlOfferV1,
    Ext,
    |_: u32| true
);
wire!(
    wm,
    ZwlrDataControlManagerV1,
    wd,
    ZwlrDataControlDeviceV1,
    ws,
    ZwlrDataControlSourceV1,
    wo,
    ZwlrDataControlOfferV1,
    Wlr,
    |version: u32| version >= 2
);
