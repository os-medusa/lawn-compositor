// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::ProtocolState;
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    wayland::{
        privileged_client::{PrivilegeGate, PrivilegedClients},
        server::Server,
    },
    wm::{
        types::{FocusPolicy, WindowRole},
        window_manager::{ManagerObserverId, ShellWindowMetadata, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::base::geometry::Rect;
use std::{
    cell::{Cell, RefCell},
    io,
    rc::{Rc, Weak},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
    Weak as WlWeak,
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
        wayland_scanner::generate_interfaces!("protocols/cutefish-shell-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/cutefish-shell-v1.xml");
}
use protocol::{cutefish_shell_surface_v1 as surface, cutefish_shell_v1 as shell};
#[derive(Clone)]
pub struct ShellGlobalData {
    id: u64,
    gate: PrivilegeGate,
}
pub(super) struct ShellGlobal {
    manager: Weak<WindowManager>,
}
pub(super) struct ShellSurface {
    surface: Cell<Option<SurfaceId>>,
    surface_observer: Cell<Option<ObserverId>>,
    manager_observer: Cell<Option<ManagerObserverId>>,
    manager: Weak<WindowManager>,
    resource: WlWeak<surface::CutefishShellSurfaceV1>,
    metadata: RefCell<ShellWindowMetadata>,
    sent_work_area: Cell<Option<Rect>>,
    dispatcher: SurfaceDispatcher,
}
impl ShellSurface {
    fn new(
        dispatcher: SurfaceDispatcher,
        manager: &Rc<WindowManager>,
        id: SurfaceId,
        resource: &surface::CutefishShellSurfaceV1,
    ) -> Rc<Self> {
        Rc::new(Self {
            surface: Cell::new(Some(id)),
            surface_observer: Cell::new(None),
            manager_observer: Cell::new(None),
            manager: Rc::downgrade(manager),
            resource: resource.downgrade(),
            metadata: RefCell::default(),
            sent_work_area: Cell::new(None),
            dispatcher,
        })
    }
    fn attach(self: &Rc<Self>, t: &mut SurfaceHierarchy) -> bool {
        let Some(id) = self.surface.get() else {
            return false;
        };
        let Some(manager) = self.manager.upgrade() else {
            return false;
        };
        let observer: Rc<dyn SurfaceObserver> = self.clone();
        let Some(observer) = t.add_surface_observer(id, &observer) else {
            return false;
        };
        self.surface_observer.set(Some(observer));
        let observer: Rc<dyn WindowManagerObserver> = self.clone();
        self.manager_observer
            .set(Some(manager.add_observer(&observer)));
        // Unconfigured shell surface is already claimed.
        manager.set_shell_metadata(t, id, ShellWindowMetadata::default());
        true
    }
    fn apply(&self, t: &mut SurfaceHierarchy) {
        if let Some((id, manager)) = self.surface.get().zip(self.manager.upgrade()) {
            let metadata = self.metadata.borrow().clone();
            manager.set_shell_metadata(t, id, metadata);
        }
    }
    fn output_bounds(&self) -> Rect {
        let Some(manager) = self.manager.upgrade() else {
            return Rect::default();
        };
        let name = self.metadata.borrow().output_name.clone();
        let outputs = manager.output_areas();
        select_output(&outputs, &name).unwrap_or_default()
    }
    fn place_on_output(&self, t: &mut SurfaceHierarchy) {
        if self.metadata.borrow().role != WindowRole::Desktop {
            return;
        }
        let output = self.output_bounds();
        let mut metadata = self.metadata.borrow_mut();
        if output.is_empty() {
            // Preserve the requested name on hot unplug, but invalidate the
            // last notification so reconnection sends a fresh work area.
            self.sent_work_area.set(None);
            return;
        }
        if metadata.has_position && metadata.position == output.top_left() {
            return;
        }
        metadata.position = output.top_left();
        metadata.has_position = true;
        drop(metadata);
        self.sent_work_area.set(None);
        self.apply(t);
    }
    fn set_output(&self, t: &mut SurfaceHierarchy, name: String) -> bool {
        let Some(manager) = self.manager.upgrade() else {
            return false;
        };
        // An actual named output must be supplied by DisplayManager, not
        // the synthetic single-output fallback in the headless owner.
        if manager.display_manager().is_none()
            || !manager.output_areas().iter().any(|a| a.name == name)
        {
            return false;
        }
        self.metadata.borrow_mut().output_name = name;
        self.sent_work_area.set(None);
        self.place_on_output(t);
        self.apply(t);
        self.send_work_area();
        true
    }
    fn send_work_area(&self) {
        let Ok(resource) = self.resource.upgrade() else {
            return;
        };
        if self.metadata.borrow().role != WindowRole::Desktop {
            return;
        }
        let output = self.output_bounds();
        if output.is_empty() {
            return;
        }
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let area = manager.resting_work_area_for_output(output);
        if area.is_empty() {
            return;
        }
        let area = area.translated(-output.x(), -output.y());
        if self.sent_work_area.replace(Some(area)) == Some(area) {
            return;
        }
        resource.work_area(area.x(), area.y(), area.width(), area.height());
    }
    fn set_role(&self, t: &mut SurfaceHierarchy, role: WindowRole) {
        self.metadata.borrow_mut().role = role;
        self.place_on_output(t);
        self.apply(t);
        self.send_work_area();
    }
    fn set_focus_policy(&self, t: &mut SurfaceHierarchy, policy: FocusPolicy) {
        self.metadata.borrow_mut().focus_policy = policy;
        self.apply(t);
    }
    fn activate(&self, t: &mut SurfaceHierarchy) {
        if let Some((id, manager)) = self.surface.get().zip(self.manager.upgrade()) {
            if let Some(w) = manager
                .window_for_surface(t, id)
                .filter(|w| w.root_surface() == Some(id))
            {
                manager.activation().activate(t, Some(&w));
            }
        }
    }
    fn detach(&self, t: &mut SurfaceHierarchy) {
        let manager = self.manager.upgrade();
        if let Some(id) = self.manager_observer.take() {
            if let Some(manager) = &manager {
                manager.remove_observer(id);
            }
        }
        if let Some(surface) = self.surface.take() {
            if let Some(observer) = self.surface_observer.take() {
                t.remove_surface_observer(surface, observer);
            }
            if let Some(manager) = manager {
                manager.release_desktop_metadata(t, surface);
            }
        }
    }
}
impl SurfaceObserver for ShellSurface {
    fn on_surface_destroying(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
        if self.surface.get() != Some(id) {
            return;
        }
        if let Some(manager) = self.manager.upgrade() {
            manager.clear_shell_metadata(t, id);
        }
        if let Some(observer) = self.surface_observer.take() {
            t.remove_surface_observer(id, observer);
        }
        self.surface.set(None);
    }
}
impl WindowManagerObserver for ShellSurface {
    fn on_outputs_changed(&self, t: &mut SurfaceHierarchy) {
        self.place_on_output(t);
        self.send_work_area();
    }
    fn on_exclusive_zones_changed(&self, _: &mut SurfaceHierarchy) {
        self.send_work_area();
    }
}
impl Drop for ShellSurface {
    fn drop(&mut self) {
        let manager = self.manager.clone();
        if let Some(observer) = self.manager_observer.take() {
            if let Some(manager) = manager.upgrade() {
                manager.remove_observer(observer);
            }
        }
        if let Some(surface) = self.surface.take() {
            let observer = self.surface_observer.take();
            self.dispatcher.mutate_when_idle(move |t| {
                if let Some(observer) = observer {
                    t.remove_surface_observer(surface, observer);
                }
                if let Some(manager) = manager.upgrade() {
                    manager.release_desktop_metadata(t, surface);
                }
            });
        }
    }
}
pub fn create_cutefish_shell_global(
    server: &Rc<Server<ProtocolState>>,
    manager: &Rc<WindowManager>,
    privileged: &PrivilegedClients<ProtocolState>,
) -> io::Result<GlobalId> {
    let id = server.with_state_mut(|state| {
        state.next_shell_global = state
            .next_shell_global
            .checked_add(1)
            .expect("private shell global identity exhausted");
        let id = state.next_shell_global;
        state.shell_globals.insert(
            id,
            ShellGlobal {
                manager: Rc::downgrade(manager),
            },
        );
        id
    })?;
    Ok(server
        .handle()
        .create_global::<ProtocolState, shell::CutefishShellV1, _>(
            1,
            ShellGlobalData {
                id,
                gate: privileged.gate(),
            },
        ))
}
impl GlobalDispatch<shell::CutefishShellV1, ShellGlobalData> for ProtocolState {
    fn can_view(client: Client, data: &ShellGlobalData) -> bool {
        data.gate.is_trusted(&client)
    }
    fn bind(
        _: &mut Self,
        display: &DisplayHandle,
        client: &Client,
        r: New<shell::CutefishShellV1>,
        data: &ShellGlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, data.clone());
        if !data.gate.is_trusted(client) {
            client.kill(
                display,
                wayland_backend::protocol::ProtocolError {
                    code: 3,
                    object_id: 1,
                    object_interface: "wl_display".into(),
                    message: "cutefish_shell_v1 is not available".into(),
                },
            );
        }
    }
}
impl Dispatch<shell::CutefishShellV1, ShellGlobalData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &shell::CutefishShellV1,
        request: shell::Request,
        data: &ShellGlobalData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let shell::Request::GetShellSurface { id, surface } = request {
            let native = init.init(id, data.clone());
            if !data.gate.is_trusted(client) {
                r.post_error(shell::Error::Role, "the client is not the trusted shell");
                return;
            }
            let Some(id) = state
                .surface_resources
                .surface_from_resource(&surface)
                .filter(|_| surface.client().is_some_and(|c| c.id() == client.id()))
            else {
                r.post_error(shell::Error::Role, "the surface is already gone");
                return;
            };
            let Some(manager) = state
                .shell_globals
                .get(&data.id)
                .and_then(|g| g.manager.upgrade())
            else {
                r.post_error(shell::Error::Role, "the window manager is already gone");
                return;
            };
            if manager.shell_metadata(id).is_some() {
                r.post_error(
                    shell::Error::Role,
                    "the surface already has a cutefish_shell_surface_v1",
                );
                return;
            }
            let binding = ShellSurface::new(state.surfaces.clone(), &manager, id, &native);
            if state.mutate_surfaces(|t| binding.attach(t)) == Some(true) {
                state.shell_surfaces.insert(native.id(), binding);
            }
        }
    }
}
impl Dispatch<surface::CutefishShellSurfaceV1, ShellGlobalData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &surface::CutefishShellSurfaceV1,
        request: surface::Request,
        data: &ShellGlobalData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if !data.gate.is_trusted(client) {
            return;
        }
        let Some(binding) = state.shell_surfaces.get(&r.id()).cloned() else {
            return;
        };
        match request {
            surface::Request::Destroy => {}
            surface::Request::SetRole { role } => {
                if let WEnum::Value(surface::Role::Desktop) = role {
                    state.mutate_surfaces(|t| binding.set_role(t, WindowRole::Desktop));
                } else {
                    r.post_error(surface::Error::InvalidRole, "unknown role");
                }
            }
            surface::Request::SetFocusPolicy { policy } => {
                let policy = match policy {
                    WEnum::Value(surface::FocusPolicy::Normal) => FocusPolicy::Normal,
                    WEnum::Value(surface::FocusPolicy::NoFocus) => FocusPolicy::NoFocus,
                    _ => {
                        r.post_error(surface::Error::InvalidFocusPolicy, "unknown focus policy");
                        return;
                    }
                };
                state.mutate_surfaces(|t| binding.set_focus_policy(t, policy));
            }
            surface::Request::Activate => {
                state.mutate_surfaces(|t| binding.activate(t));
            }
            surface::Request::SetOutput { name } => {
                if state.mutate_surfaces(|t| binding.set_output(t, name.clone())) != Some(true) {
                    r.post_error(
                        surface::Error::InvalidOutput,
                        format!("unknown logical output {name}"),
                    );
                }
            }
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &surface::CutefishShellSurfaceV1,
        _: &ShellGlobalData,
    ) {
        if let Some(binding) = state.shell_surfaces.remove(&r.id()) {
            state.surfaces.mutate_when_idle(move |t| binding.detach(t));
        }
    }
}

fn select_output(outputs: &[crate::wm::window_manager::OutputArea], name: &str) -> Option<Rect> {
    if !name.is_empty() {
        return outputs
            .iter()
            .find(|output| output.name == name)
            .map(|o| o.bounds);
    }
    outputs
        .iter()
        .find(|output| output.primary)
        .or_else(|| outputs.first())
        .map(|o| o.bounds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wm::window_manager::OutputArea;

    #[test]
    fn selects_primary_and_retains_explicit_output_identity() {
        let left = OutputArea {
            name: "DP-1".into(),
            bounds: Rect::new(-1920, 0, 1920, 1080),
            work_area: Rect::new(-1920, 32, 1920, 1048),
            scale: 1.0,
            primary: false,
        };
        let right = OutputArea {
            name: "eDP-1".into(),
            bounds: Rect::new(0, 0, 1280, 800),
            work_area: Rect::new(0, 32, 1280, 768),
            scale: 1.0,
            primary: true,
        };
        let outputs = [left.clone(), right.clone()];
        assert_eq!(select_output(&outputs, ""), Some(right.bounds));
        assert_eq!(select_output(&outputs, "DP-1"), Some(left.bounds));
        assert_eq!(select_output(&[right.clone()], "DP-1"), None);
        assert_eq!(select_output(&[], ""), None);
        assert_eq!(
            select_output(&[left.clone(), right], "DP-1"),
            Some(left.bounds)
        );
    }
}
