// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/zwp_pointer_constraints.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{ProtocolState, wl_compositor::snapshot_region, wl_seat::SeatId};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{InstallRoleState, ObserverId, SurfaceObserver},
    },
    input::{
        pointer_constraint_delegate::{ConstraintKind, PointerConstraintDelegate},
        seat::Seat,
    },
    wayland::server::Server,
};
use lawn_toolkit::base::{geometry::PointF, region::Region};
use std::{
    cell::{Cell, RefCell},
    io,
    rc::{Rc, Weak},
};
use wayland_protocols::wp::pointer_constraints::zv1::server::{
    zwp_confined_pointer_v1 as confined, zwp_locked_pointer_v1 as locked,
    zwp_pointer_constraints_v1 as manager,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId},
    protocol::wl_region,
};
enum Native {
    Lock(WlWeak<locked::ZwpLockedPointerV1>),
    Confine(WlWeak<confined::ZwpConfinedPointerV1>),
}
pub(super) struct ConstraintWire {
    this: Weak<Self>,
    native: Native,
    seat: Weak<Seat>,
    dispatcher: SurfaceDispatcher,
    surface: Cell<Option<SurfaceId>>,
    observer: Cell<Option<ObserverId>>,
    persistent: bool,
    region: RefCell<Option<Region>>,
    hint: Cell<Option<PointF>>,
    pending_region: RefCell<Option<Option<Region>>>,
    pending_hint: Cell<Option<PointF>>,
}
impl ConstraintWire {
    fn new(
        native: Native,
        seat: &Rc<Seat>,
        dispatcher: SurfaceDispatcher,
        surface: SurfaceId,
        region: Option<Region>,
        persistent: bool,
    ) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            native,
            seat: Rc::downgrade(seat),
            dispatcher,
            surface: Cell::new(Some(surface)),
            observer: Cell::new(None),
            persistent,
            region: RefCell::new(region),
            hint: Cell::new(None),
            pending_region: RefCell::default(),
            pending_hint: Cell::new(None),
        })
    }
    fn register(self: &Rc<Self>, tree: &mut SurfaceHierarchy, seat: &Rc<Seat>) -> bool {
        let Some(id) = self.surface.get() else {
            return false;
        };
        let observer: Rc<dyn SurfaceObserver> = self.clone();
        let Some(registration) = tree.add_surface_observer(id, &observer) else {
            return false;
        };
        self.observer.set(Some(registration));
        let delegate: Rc<dyn PointerConstraintDelegate> = self.clone();
        seat.pointer_constraints()
            .add(tree, seat.as_ref(), &delegate)
    }
    fn detach_observer(&self, tree: &mut SurfaceHierarchy) {
        if let (Some(id), Some(observer)) = (self.surface.take(), self.observer.take()) {
            tree.remove_surface_observer(id, observer);
        }
    }
    fn shutdown(self: &Rc<Self>, tree: &mut SurfaceHierarchy) {
        if let Some(seat) = self.seat.upgrade() {
            let delegate: Rc<dyn PointerConstraintDelegate> = self.clone();
            seat.pointer_constraints()
                .remove(tree, seat.as_ref(), &delegate);
        }
        self.detach_observer(tree);
    }
}
impl PointerConstraintDelegate for ConstraintWire {
    fn kind(&self) -> ConstraintKind {
        match self.native {
            Native::Lock(_) => ConstraintKind::Lock,
            Native::Confine(_) => ConstraintKind::Confine,
        }
    }
    fn on_constraint_activated(&self) {
        match &self.native {
            Native::Lock(r) => {
                if let Ok(r) = r.upgrade() {
                    r.locked();
                }
            }
            Native::Confine(r) => {
                if let Ok(r) = r.upgrade() {
                    r.confined();
                }
            }
        }
    }
    fn on_already_constrained(&self) {}
    fn on_constraint_broken(&self) {
        match &self.native {
            Native::Lock(r) => {
                if let Ok(r) = r.upgrade() {
                    r.unlocked();
                }
            }
            Native::Confine(r) => {
                if let Ok(r) = r.upgrade() {
                    r.unconfined();
                }
            }
        }
    }
    fn on_defunct(&self) {
        if let (Some(id), Some(observer)) = (self.surface.take(), self.observer.take()) {
            self.dispatcher.mutate_when_idle(move |tree| {
                tree.remove_surface_observer(id, observer);
            });
        }
    }
    fn is_persistent(&self) -> bool {
        self.persistent
    }
    fn constrained_surface(&self) -> Option<SurfaceId> {
        self.surface.get()
    }
    fn region(&self) -> Option<Region> {
        self.region.borrow().clone()
    }
    fn cursor_position_hint(&self) -> Option<PointF> {
        self.hint.get()
    }
}
impl SurfaceObserver for ConstraintWire {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, _: SurfaceId) {
        self.detach_observer(tree);
    }
    fn on_surface_commit_requested(
        &self,
        _: &mut SurfaceHierarchy,
        _: SurfaceId,
    ) -> Option<InstallRoleState> {
        let region = self.pending_region.borrow_mut().take();
        let hint = self.pending_hint.take();
        if region.is_none() && hint.is_none() {
            return None;
        }
        let weak = self.this.clone();
        Some(Box::new(move |_, id| {
            if let Some(this) = weak.upgrade().filter(|d| d.surface.get() == Some(id)) {
                if let Some(region) = region {
                    *this.region.borrow_mut() = region;
                }
                if let Some(hint) = hint {
                    this.hint.set(Some(hint));
                }
            }
        }))
    }
    fn on_surface_commit(&self, tree: &mut SurfaceHierarchy, _: SurfaceId) {
        if let Some(seat) = self.seat.upgrade() {
            seat.pointer_constraints().update(tree, seat.as_ref());
        }
    }
}
pub fn create_pointer_constraints_global(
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
        .create_global::<ProtocolState, manager::ZwpPointerConstraintsV1, _>(1, id))
}
impl GlobalDispatch<manager::ZwpPointerConstraintsV1, SeatId> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::ZwpPointerConstraintsV1>,
        data: &SeatId,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, *data);
    }
}
impl Dispatch<manager::ZwpPointerConstraintsV1, SeatId> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &manager::ZwpPointerConstraintsV1,
        request: manager::Request,
        data: &SeatId,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        macro_rules! create {
            ($id:expr,$surface:expr,$region:expr,$lifetime:expr,$kind:ident) => {{
                let lifetime: u32 = $lifetime.into();
                // The native backend has allocated the request's new ID.
                // Initialize it inert even on fatal lifetime error.
                let native = init.init($id, ());
                if lifetime != 1 && lifetime != 2 {
                    r.post_error(1u32, format!("invalid lifetime {lifetime}"));
                    return;
                }
                let surface = state
                    .surface_resources
                    .surface_from_resource(&$surface)
                    .filter(|_| $surface.client().is_some_and(|c| c.id() == client.id()));
                let seat = state.seats.get(data).map(|b| b.seat().clone());
                if let (Some(surface), Some(seat)) = (surface, seat) {
                    let region = region(state, client, $region.as_ref());
                    let wire = ConstraintWire::new(
                        Native::$kind(native.downgrade()),
                        &seat,
                        state.surfaces.clone(),
                        surface,
                        region,
                        lifetime == 2,
                    );
                    state.pointer_constraints.insert(native.id(), wire.clone());
                    if !state
                        .mutate_surfaces(|tree| wire.register(tree, &seat))
                        .unwrap_or(false)
                    {
                        r.post_error(
                            manager::Error::AlreadyConstrained,
                            "the surface already has a pointer constraint",
                        );
                    }
                }
            }};
        }
        match request {
            manager::Request::LockPointer {
                id,
                surface,
                region,
                lifetime,
                ..
            } => create!(id, surface, region, lifetime, Lock),
            manager::Request::ConfinePointer {
                id,
                surface,
                region,
                lifetime,
                ..
            } => create!(id, surface, region, lifetime, Confine),
            _ => {}
        }
    }
}
fn scale(state: &ProtocolState, client: &Client) -> f64 {
    state
        .server()
        .map(|s| s.client_scale(&client.id()))
        .unwrap_or(1.)
}
fn region(
    state: &ProtocolState,
    client: &Client,
    r: Option<&wl_region::WlRegion>,
) -> Option<Region> {
    snapshot_region(r, scale(state, client))
}
fn destroy(state: &mut ProtocolState, id: wayland_server::backend::ObjectId) {
    if let Some(wire) = state.pointer_constraints.remove(&id) {
        state
            .surfaces
            .mutate_when_idle(move |tree| wire.shutdown(tree));
    }
}
impl Dispatch<locked::ZwpLockedPointerV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &locked::ZwpLockedPointerV1,
        request: locked::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(wire) = state.pointer_constraints.get(&r.id()) else {
            return;
        };
        match request {
            locked::Request::SetCursorPositionHint {
                surface_x,
                surface_y,
            } => wire.pending_hint.set(Some(
                PointF::new(surface_x, surface_y) / scale(state, client),
            )),
            locked::Request::SetRegion { region: requested } => {
                *wire.pending_region.borrow_mut() = Some(region(state, client, requested.as_ref()))
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &locked::ZwpLockedPointerV1, _: &()) {
        destroy(state, r.id());
    }
}
impl Dispatch<confined::ZwpConfinedPointerV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &confined::ZwpConfinedPointerV1,
        request: confined::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let confined::Request::SetRegion { region: requested } = request {
            if let Some(wire) = state.pointer_constraints.get(&r.id()) {
                *wire.pending_region.borrow_mut() = Some(region(state, client, requested.as_ref()));
            }
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &confined::ZwpConfinedPointerV1, _: &()) {
        destroy(state, r.id());
    }
}
