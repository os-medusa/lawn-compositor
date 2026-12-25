// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Port of src/xwayland/xwayland_keyboard_grab.{h,cpp}. This is shortcut
// inhibition for the focused X surface, not unconditional keyboard routing.
use crate::{
    compositor::{
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    input::{seat::Seat, shortcuts_inhibition::ShortcutsInhibitorDelegate},
    wayland::{protocols::ProtocolState, server::Server},
};
use std::{
    cell::Cell,
    collections::HashMap,
    io,
    rc::{Rc, Weak},
    sync::{Arc, Weak as SyncWeak},
};
use wayland_protocols::xwayland::keyboard_grab::zv1::server::{
    zwp_xwayland_keyboard_grab_manager_v1 as manager, zwp_xwayland_keyboard_grab_v1 as grab,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, GlobalId, ObjectId},
};
#[derive(Clone)]
pub struct Gate(Arc<ClientId>);
#[derive(Default)]
pub(crate) struct Registry {
    seats: Vec<(SyncWeak<ClientId>, Weak<Seat>)>,
    bindings: HashMap<ObjectId, Rc<Grab>>,
}
pub struct XwaylandKeyboardGrab {
    server: Weak<Server<ProtocolState>>,
    global: GlobalId,
}
impl XwaylandKeyboardGrab {
    pub fn new(
        server: &Rc<Server<ProtocolState>>,
        client: &Client,
        seat: &Rc<Seat>,
    ) -> io::Result<Self> {
        Self::for_seat(server, client, Some(seat))
    }
    pub(super) fn for_seat(
        server: &Rc<Server<ProtocolState>>,
        client: &Client,
        seat: Option<&Rc<Seat>>,
    ) -> io::Result<Self> {
        let gate = Gate(Arc::new(client.id()));
        server.with_state_mut(|s| {
            s.xwayland_grabs
                .seats
                .retain(|(id, seat)| id.strong_count() > 0 && seat.strong_count() > 0);
            if let Some(seat) = seat {
                s.xwayland_grabs
                    .seats
                    .push((Arc::downgrade(&gate.0), Rc::downgrade(seat)));
            }
        })?;
        let global = server
            .handle()
            .create_global::<ProtocolState, manager::ZwpXwaylandKeyboardGrabManagerV1, _>(1, gate);
        Ok(Self {
            server: Rc::downgrade(server),
            global,
        })
    }
}
impl Drop for XwaylandKeyboardGrab {
    fn drop(&mut self) {
        if let Some(server) = self.server.upgrade() {
            server
                .handle()
                .remove_global::<ProtocolState>(self.global.clone());
        }
    }
}
struct Grab {
    surface: Cell<Option<SurfaceId>>,
    observer: Cell<Option<ObserverId>>,
    seat: Weak<Seat>,
}
impl ShortcutsInhibitorDelegate for Grab {
    fn inhibited_surface(&self) -> Option<SurfaceId> {
        self.surface.get()
    }
    fn on_inhibitor_activated(&self) {}
    fn on_inhibitor_deactivated(&self) {}
}
impl SurfaceObserver for Grab {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, s: SurfaceId) {
        if let Some(id) = self.observer.take() {
            tree.remove_surface_observer(s, id);
        }
        self.surface.set(None);
    }
}
impl Grab {
    fn new(tree: &mut SurfaceHierarchy, s: SurfaceId, seat: &Rc<Seat>) -> Rc<Self> {
        let grab = Rc::new(Self {
            surface: Cell::new(Some(s)),
            observer: Cell::new(None),
            seat: Rc::downgrade(seat),
        });
        let observer: Rc<dyn SurfaceObserver> = grab.clone();
        grab.observer.set(tree.add_surface_observer(s, &observer));
        let delegate: Rc<dyn ShortcutsInhibitorDelegate> = grab.clone();
        // In contrast to zwp_keyboard_shortcuts_inhibit, duplicate registration
        // has no wire error: the new grab stays inert.
        seat.shortcuts_inhibition()
            .add(tree, seat.as_ref(), &delegate);
        grab
    }
    fn shutdown(self: &Rc<Self>, tree: &mut SurfaceHierarchy) {
        if let Some(seat) = self.seat.upgrade() {
            let delegate: Rc<dyn ShortcutsInhibitorDelegate> = self.clone();
            seat.shortcuts_inhibition().remove(tree, &delegate);
        }
        if let (Some(s), Some(o)) = (self.surface.take(), self.observer.take()) {
            tree.remove_surface_observer(s, o);
        }
    }
}
impl GlobalDispatch<manager::ZwpXwaylandKeyboardGrabManagerV1, Gate> for ProtocolState {
    fn can_view(c: Client, g: &Gate) -> bool {
        *g.0 == c.id()
    }
    fn bind(
        _: &mut Self,
        display: &DisplayHandle,
        c: &Client,
        new: New<manager::ZwpXwaylandKeyboardGrabManagerV1>,
        g: &Gate,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(new, g.clone());
        if c.id() != *g.0 {
            c.kill(
                display,
                wayland_backend::protocol::ProtocolError {
                    code: 3,
                    object_id: 1,
                    object_interface: "wl_display".into(),
                    message: "unauthorized Xwayland keyboard grab bind".into(),
                },
            );
        }
    }
}
impl Dispatch<manager::ZwpXwaylandKeyboardGrabManagerV1, Gate> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &manager::ZwpXwaylandKeyboardGrabManagerV1,
        request: manager::Request,
        g: &Gate,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let manager::Request::GrabKeyboard { id, surface, .. } = request else {
            return;
        };
        let r = init.init(id, ());
        let Some(s) = state.surface_resources.surface_from_resource(&surface) else {
            return;
        };
        // C++ deliberately uses its supplied Seat, not the wl_seat argument.
        let key = Arc::downgrade(&g.0);
        let seat = state
            .xwayland_grabs
            .seats
            .iter()
            .find(|(id, _)| id.ptr_eq(&key))
            .and_then(|(_, seat)| seat.upgrade());
        if let Some(seat) = seat
            && let Some(grab) = state.mutate_surfaces(|h| Grab::new(h, s, &seat))
        {
            state.xwayland_grabs.bindings.insert(r.id(), grab);
        }
    }
}
impl Dispatch<grab::ZwpXwaylandKeyboardGrabV1, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &grab::ZwpXwaylandKeyboardGrabV1,
        _: grab::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(s: &mut Self, _: ClientId, r: &grab::ZwpXwaylandKeyboardGrabV1, _: &()) {
        if let Some(grab) = s.xwayland_grabs.bindings.remove(&r.id()) {
            s.surfaces.mutate_when_idle(move |h| grab.shutdown(h));
        }
    }
}
