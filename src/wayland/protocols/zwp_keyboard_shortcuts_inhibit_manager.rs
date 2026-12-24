// Copyright 2022 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/zwp_keyboard_shortcuts_inhibit_manager.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{ProtocolState, wl_seat::SeatId};
use crate::{
    compositor::{
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    input::{seat::Seat, shortcuts_inhibition::ShortcutsInhibitorDelegate},
    wayland::server::Server,
};
use std::{
    cell::Cell,
    io,
    rc::{Rc, Weak},
};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::server::{
    zwp_keyboard_shortcuts_inhibit_manager_v1 as manager,
    zwp_keyboard_shortcuts_inhibitor_v1 as inhibitor,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId},
};
pub(super) struct InhibitorWire {
    resource: WlWeak<inhibitor::ZwpKeyboardShortcutsInhibitorV1>,
    seat: Weak<Seat>,
    surface: Cell<Option<SurfaceId>>,
    observer: Cell<Option<ObserverId>>,
}
impl InhibitorWire {
    fn register(self: &Rc<Self>, tree: &mut SurfaceHierarchy, seat: &Rc<Seat>) -> bool {
        let Some(surface) = self.surface.get() else {
            return false;
        };
        let observer: Rc<dyn SurfaceObserver> = self.clone();
        let Some(observer) = tree.add_surface_observer(surface, &observer) else {
            return false;
        };
        self.observer.set(Some(observer));
        let delegate: Rc<dyn ShortcutsInhibitorDelegate> = self.clone();
        seat.shortcuts_inhibition()
            .add(tree, seat.as_ref(), &delegate)
    }
    fn detach(&self, tree: &mut SurfaceHierarchy) {
        if let (Some(surface), Some(observer)) = (self.surface.take(), self.observer.take()) {
            tree.remove_surface_observer(surface, observer);
        }
    }
    fn shutdown(self: &Rc<Self>, tree: &mut SurfaceHierarchy) {
        if let Some(seat) = self.seat.upgrade() {
            let delegate: Rc<dyn ShortcutsInhibitorDelegate> = self.clone();
            seat.shortcuts_inhibition().remove(tree, &delegate);
        }
        self.detach(tree);
    }
}
impl ShortcutsInhibitorDelegate for InhibitorWire {
    fn inhibited_surface(&self) -> Option<SurfaceId> {
        self.surface.get()
    }
    fn on_inhibitor_activated(&self) {
        if let Ok(r) = self.resource.upgrade() {
            r.active();
        }
    }
    fn on_inhibitor_deactivated(&self) {
        if let Ok(r) = self.resource.upgrade() {
            r.inactive();
        }
    }
}
impl SurfaceObserver for InhibitorWire {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, _: SurfaceId) {
        self.detach(tree);
    }
}
pub fn create_keyboard_shortcuts_inhibit_manager_global(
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
        .create_global::<ProtocolState, manager::ZwpKeyboardShortcutsInhibitManagerV1, _>(1, id))
}
impl GlobalDispatch<manager::ZwpKeyboardShortcutsInhibitManagerV1, SeatId> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::ZwpKeyboardShortcutsInhibitManagerV1>,
        data: &SeatId,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, *data);
    }
}
impl Dispatch<manager::ZwpKeyboardShortcutsInhibitManagerV1, SeatId> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &manager::ZwpKeyboardShortcutsInhibitManagerV1,
        request: manager::Request,
        data: &SeatId,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::InhibitShortcuts { id, surface, .. } = request {
            let native = init.init(id, ());
            let surface_id = state
                .surface_resources
                .surface_from_resource(&surface)
                .filter(|_| surface.client().is_some_and(|c| c.id() == client.id()));
            if let (Some(surface), Some(seat)) =
                (surface_id, state.seats.get(data).map(|b| b.seat().clone()))
            {
                let wire = Rc::new(InhibitorWire {
                    resource: native.downgrade(),
                    seat: Rc::downgrade(&seat),
                    surface: Cell::new(Some(surface)),
                    observer: Cell::new(None),
                });
                state.shortcuts_inhibitors.insert(native.id(), wire.clone());
                if !state
                    .mutate_surfaces(|tree| wire.register(tree, &seat))
                    .unwrap_or(false)
                {
                    r.post_error(
                        manager::Error::AlreadyInhibited,
                        "the associated surface has already been set to inhibit keyboard shortcuts",
                    );
                }
            }
        }
    }
}
impl Dispatch<inhibitor::ZwpKeyboardShortcutsInhibitorV1, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &inhibitor::ZwpKeyboardShortcutsInhibitorV1,
        _: inhibitor::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &inhibitor::ZwpKeyboardShortcutsInhibitorV1,
        _: &(),
    ) {
        if let Some(wire) = state.shortcuts_inhibitors.remove(&r.id()) {
            state
                .surfaces
                .mutate_when_idle(move |tree| wire.shutdown(tree));
        }
    }
}
