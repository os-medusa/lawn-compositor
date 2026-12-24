// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{ProtocolState, wl_compositor::SurfaceResources};
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    wayland::{
        privileged_client::{PrivilegeGate, PrivilegedClients},
        server::Server,
    },
    wm::{
        window::Window,
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::base::geometry::Point;
use std::{
    cell::{Cell, RefCell},
    io,
    rc::{Rc, Weak},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId},
};
pub mod protocol {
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
        wayland_scanner::generate_interfaces!("protocols/cutefish-window-placement-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/cutefish-window-placement-v1.xml");
}
use protocol::cutefish_window_placement_v1 as placement;
#[derive(Clone)]
pub struct GlobalData {
    id: u64,
    gate: PrivilegeGate,
}
pub(super) struct Placement {
    manager: Weak<WindowManager>,
    observer: Cell<Option<ManagerObserverId>>,
    resources: SurfaceResources,
    bindings: RefCell<Vec<WlWeak<placement::CutefishWindowPlacementV1>>>,
    gate: PrivilegeGate,
}
impl Placement {
    fn send_position(&self, window: &Window) {
        if window.is_popup() {
            return;
        }
        let Some(surface) = window
            .root_surface()
            .and_then(|id| self.resources.resource_for_surface(id))
        else {
            return;
        };
        let Some(owner) = surface.client() else {
            return;
        };
        let position = window.content_bounds().top_left();
        let bindings: Vec<_> = self
            .bindings
            .borrow()
            .iter()
            .filter_map(|weak| weak.upgrade().ok())
            .collect();
        for r in bindings {
            if r.client()
                .is_some_and(|c| c.id() == owner.id() && self.gate.is_trusted(&c))
            {
                r.position(&surface, position.x, position.y);
            }
        }
    }
}
impl WindowManagerObserver for Placement {
    fn on_window_added(&self, _: &mut SurfaceHierarchy, w: &Window) {
        self.send_position(w);
    }
    fn on_window_moved(&self, _: &mut SurfaceHierarchy, w: &Window) {
        self.send_position(w);
    }
}
impl Drop for Placement {
    fn drop(&mut self) {
        if let Some((manager, id)) = self.manager.upgrade().zip(self.observer.take()) {
            manager.remove_observer(id);
        }
    }
}
pub fn create_window_placement_global(
    server: &Rc<Server<ProtocolState>>,
    manager: &Rc<WindowManager>,
    privileged: &PrivilegedClients<ProtocolState>,
) -> io::Result<GlobalId> {
    let gate = privileged.gate();
    let data = server.with_state_mut(|state| {
        state.next_placement_global = state
            .next_placement_global
            .checked_add(1)
            .expect("placement global identity exhausted");
        let id = state.next_placement_global;
        let binding = Rc::new(Placement {
            manager: Rc::downgrade(manager),
            observer: Cell::new(None),
            resources: state.surface_resources.clone(),
            bindings: RefCell::default(),
            gate: gate.clone(),
        });
        let observer: Rc<dyn WindowManagerObserver> = binding.clone();
        binding.observer.set(Some(manager.add_observer(&observer)));
        state.placement_globals.insert(id, binding);
        GlobalData { id, gate }
    })?;
    Ok(server
        .handle()
        .create_global::<ProtocolState, placement::CutefishWindowPlacementV1, _>(1, data))
}
impl GlobalDispatch<placement::CutefishWindowPlacementV1, GlobalData> for ProtocolState {
    fn can_view(client: Client, data: &GlobalData) -> bool {
        data.gate.is_trusted(&client)
    }
    fn bind(
        state: &mut Self,
        display: &DisplayHandle,
        client: &Client,
        r: New<placement::CutefishWindowPlacementV1>,
        data: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        let native = init.init(r, data.clone());
        if !data.gate.is_trusted(client) {
            client.kill(
                display,
                wayland_backend::protocol::ProtocolError {
                    code: 3,
                    object_id: 1,
                    object_interface: "wl_display".into(),
                    message: "Window placement not authorized".into(),
                },
            );
            return;
        }
        if let Some(p) = state.placement_globals.get(&data.id) {
            p.bindings.borrow_mut().push(native.downgrade());
        }
    }
}
impl Dispatch<placement::CutefishWindowPlacementV1, GlobalData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &placement::CutefishWindowPlacementV1,
        request: placement::Request,
        data: &GlobalData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if !data.gate.is_trusted(client) {
            return;
        }
        if let placement::Request::SetPosition { surface, x, y } = request {
            let Some(manager) = state
                .placement_globals
                .get(&data.id)
                .and_then(|p| p.manager.upgrade())
            else {
                return;
            };
            let Some(id) = state
                .surface_resources
                .surface_from_resource(&surface)
                .filter(|_| surface.client().is_some_and(|c| c.id() == client.id()))
            else {
                return;
            };
            state.mutate_surfaces(|t| {
                if let Some(w) = manager.window_for_surface(t, id).filter(|w| !w.is_popup()) {
                    manager.move_window_to(t, &w, Point::new(x, y));
                } else if let Some(s) = t.surface_mut(id) {
                    s.set_requested_position(Some(Point::new(x, y)));
                }
            });
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &placement::CutefishWindowPlacementV1,
        data: &GlobalData,
    ) {
        if let Some(p) = state.placement_globals.get(&data.id) {
            p.bindings.borrow_mut().retain(|w| w.id() != r.id());
        }
    }
}
