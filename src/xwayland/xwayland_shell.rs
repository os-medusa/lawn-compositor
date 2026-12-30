// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Port of src/xwayland/xwayland_shell.{h,cpp}, restricted to the server's
// adopted Xwayland connection. Surface role state follows actual commit fences.
use super::surface_association::{LIMIT, SurfaceAssociation};
use crate::{
    compositor::{
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{InstallRoleState, ObserverId, ReceivedCommit, SurfaceObserver},
    },
    wayland::{protocols::ProtocolState, server::Server},
};
use std::{
    cell::{Cell, RefCell},
    io,
    rc::{Rc, Weak},
    sync::{Arc, Mutex},
};
use wayland_protocols::xwayland::shell::v1::server::{
    xwayland_shell_v1 as shell, xwayland_surface_v1 as surface,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, GlobalId, ObjectId},
};

#[derive(Clone)]
pub struct Gate(Arc<Mutex<Option<ClientId>>>);
impl Gate {
    fn allows(&self, client: &Client) -> bool {
        self.0.lock().unwrap().as_ref() == Some(&client.id())
    }
    fn owner(&self, state: &ProtocolState) -> Option<Rc<XwaylandShell>> {
        state
            .xwayland_shells
            .iter()
            .filter_map(Weak::upgrade)
            .find(|s| Arc::ptr_eq(&s.gate.0, &self.0))
    }
}

struct Role {
    surface: Cell<Option<SurfaceId>>,
    resource: RefCell<Option<wayland_server::Weak<surface::XwaylandSurfaceV1>>>,
    observer: Cell<Option<ObserverId>>,
    association: Rc<RefCell<SurfaceAssociation>>,
    pending: Cell<u64>,
    committed: Cell<bool>,
}

impl Role {
    fn native(&self) -> Option<surface::XwaylandSurfaceV1> {
        self.resource.borrow().as_ref()?.upgrade().ok()
    }
}
impl SurfaceObserver for Role {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, s: SurfaceId) {
        self.association.borrow_mut().remove_surface(s);
        if let Some(id) = self.observer.take() {
            tree.remove_surface_observer(s, id);
        }
        self.surface.set(None);
    }
    fn capture_role_state(&self, _: ReceivedCommit) -> Option<InstallRoleState> {
        let serial = self.pending.replace(0);
        if serial == 0 {
            return None;
        }
        if self.committed.replace(true) {
            if let Some(resource) = self.native() {
                resource.post_error(
                    surface::Error::AlreadyAssociated,
                    "surface association already committed",
                );
            }
            return None;
        }
        let association = self.association.clone();
        // Association can invoke external WM callbacks. Run it only after
        // the CU graph is published and while the registration still lives.
        Some(InstallRoleState::AfterPublish(Box::new(move |tree, s| {
            association
                .borrow_mut()
                .add_surface_in_tree(tree, serial, s);
        })))
    }
}
pub struct XwaylandShell {
    server: Weak<Server<ProtocolState>>,
    gate: Gate,
    global: GlobalId,
    association: Rc<RefCell<SurfaceAssociation>>,
    roles: RefCell<Vec<Rc<Role>>>,
    is_bound: Cell<bool>,
    pub bound: RefCell<Option<Box<dyn FnMut()>>>,
}
impl XwaylandShell {
    pub fn new(
        server: &Rc<Server<ProtocolState>>,
        client: &Client,
        association: Rc<RefCell<SurfaceAssociation>>,
    ) -> io::Result<Rc<Self>> {
        let gate = Gate(Arc::new(Mutex::new(Some(client.id()))));
        server.set_client_surfaces_initially_hidden(&client.id(), true);
        let global = server
            .handle()
            .create_global::<ProtocolState, shell::XwaylandShellV1, _>(1, gate.clone());
        let owner = Rc::new(Self {
            server: Rc::downgrade(server),
            gate,
            global,
            association,
            roles: Default::default(),
            is_bound: Cell::new(false),
            bound: Default::default(),
        });
        server.with_state_mut(|state| {
            state.xwayland_shells.retain(|s| s.strong_count() != 0);
            state.xwayland_shells.push(Rc::downgrade(&owner));
        })?;
        Ok(owner)
    }
    pub fn is_bound(&self) -> bool {
        self.is_bound.get()
    }
    pub fn revoke_client(&self) {
        let old = self.gate.0.lock().unwrap().take();
        if let (Some(server), Some(client)) = (self.server.upgrade(), old) {
            server.set_client_surfaces_initially_hidden(&client, false);
        }
    }
    fn role(&self, id: &ObjectId) -> Option<Rc<Role>> {
        self.roles
            .borrow()
            .iter()
            .find(|r| r.resource.borrow().as_ref().is_some_and(|w| w.id() == *id))
            .cloned()
    }
}
impl Drop for XwaylandShell {
    fn drop(&mut self) {
        self.revoke_client();
        let Some(server) = self.server.upgrade() else {
            return;
        };
        let display = server.handle();
        display.remove_global::<ProtocolState>(self.global.clone());
        for role in self.roles.get_mut().drain(..) {
            if let Some(native) = role.native() {
                let _ = display
                    .backend_handle()
                    .destroy_object::<ProtocolState>(&native.id());
            }
            if let Some(s) = role.surface.take() {
                self.association.borrow_mut().remove_surface(s);
                // SurfaceHierarchy registrations and pending commits are weakly
                // keyed to this role; dropping it retires both.
            }
        }
    }
}
impl GlobalDispatch<shell::XwaylandShellV1, Gate> for ProtocolState {
    fn can_view(client: Client, gate: &Gate) -> bool {
        gate.allows(&client)
    }
    fn bind(
        state: &mut Self,
        display: &DisplayHandle,
        client: &Client,
        new: New<shell::XwaylandShellV1>,
        gate: &Gate,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(new, gate.clone());
        if !gate.allows(client) {
            client.kill(
                display,
                wayland_backend::protocol::ProtocolError {
                    code: 3,
                    object_id: 1,
                    object_interface: "wl_display".into(),
                    message: "unauthorized Xwayland shell bind".into(),
                },
            );
            return;
        }
        if let Some(owner) = gate.owner(state) {
            owner.is_bound.set(true);
            if let Some(cb) = owner.bound.borrow_mut().as_mut() {
                cb();
            }
        }
    }
}
impl Dispatch<shell::XwaylandShellV1, Gate> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &shell::XwaylandShellV1,
        req: shell::Request,
        gate: &Gate,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let shell::Request::GetXwaylandSurface {
            id,
            surface: wl_surface,
        } = req
        else {
            return;
        };
        let native = init.init(id, gate.clone());
        let Some(owner) = gate.owner(state) else {
            return;
        };
        let surface = state.surface_resources.surface_from_resource(&wl_surface);
        let surface = surface.filter(|&s| state.surfaces.read(|h| !h.has_role(s)));
        let Some(s) = surface else {
            r.post_error(shell::Error::Role, "surface has a role");
            return;
        };
        let mut roles = owner.roles.borrow_mut();
        roles.retain(|role| role.surface.get().is_some() || role.resource.borrow().is_some());
        if roles.len() >= LIMIT {
            client.kill(
                display,
                wayland_backend::protocol::ProtocolError {
                    code: 2,
                    object_id: 1,
                    object_interface: "wl_display".into(),
                    message: "out of memory".into(),
                },
            );
            return;
        }
        let role = Rc::new(Role {
            surface: Cell::new(Some(s)),
            resource: RefCell::new(Some(native.downgrade())),
            observer: Cell::new(None),
            association: owner.association.clone(),
            pending: Cell::new(0),
            committed: Cell::new(false),
        });
        state.mutate_surfaces(|h| {
            h.set_has_other_role(s, true);
            h.set_hidden(s, true);
            let observer: Rc<dyn SurfaceObserver> = role.clone();
            role.observer.set(h.add_surface_observer(s, &observer));
        });
        roles.push(role);
    }
}
impl Dispatch<surface::XwaylandSurfaceV1, Gate> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &surface::XwaylandSurfaceV1,
        req: surface::Request,
        gate: &Gate,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let surface::Request::SetSerial {
            serial_lo,
            serial_hi,
        } = req
        else {
            return;
        };
        let Some(role) = gate.owner(state).and_then(|s| s.role(&r.id())) else {
            return;
        };
        let serial = SurfaceAssociation::serial(serial_lo, serial_hi);
        if role.surface.get().is_none()
            || !role.association.borrow_mut().claim_surface_serial(serial)
        {
            r.post_error(
                surface::Error::InvalidSerial,
                "serial not above the last one, or destroyed surface",
            );
            return;
        }
        role.pending.set(serial);
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &surface::XwaylandSurfaceV1, gate: &Gate) {
        if let Some(role) = gate.owner(state).and_then(|s| s.role(&r.id())) {
            role.resource.borrow_mut().take();
            role.pending.set(0);
        }
    }
}
