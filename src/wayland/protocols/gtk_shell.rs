// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    ProtocolState,
    dbus_address::{valid_bus_name, valid_object_path},
};
use crate::compositor::{menu_model::GtkMenuAddress, sub_surface::SurfaceId};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
    backend::{ClientId, GlobalId},
    protocol::wl_surface,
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
        wayland_scanner::generate_interfaces!("protocols/gtk-shell-wire.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/gtk-shell-wire.xml");
}
use protocol::{gtk_shell1 as shell, gtk_surface1 as surface};
pub const GTK_SHELL_VERSION: u32 = 1;
pub const GTK_CAPABILITIES: u32 = (1 << (shell::Capability::GlobalAppMenu as u32 - 1))
    | (1 << (shell::Capability::GlobalMenuBar as u32 - 1));
pub(super) struct GtkSurface {
    surface: Weak<wl_surface::WlSurface>,
    id: SurfaceId,
}
impl GtkSurface {
    fn live_id(&self, state: &ProtocolState) -> Option<SurfaceId> {
        let native = self.surface.upgrade().ok()?;
        state
            .surface_resources
            .surface_from_resource(&native)
            .filter(|id| *id == self.id)
    }
}
pub fn create_gtk_shell_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, shell::GtkShell1, _>(GTK_SHELL_VERSION, ())
}
impl GlobalDispatch<shell::GtkShell1, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<shell::GtkShell1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let native = init.init(r, ());
        native.capabilities(GTK_CAPABILITIES);
    }
}
impl Dispatch<shell::GtkShell1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &shell::GtkShell1,
        request: shell::Request,
        _: &(),
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let shell::Request::GetGtkSurface {
            gtk_surface,
            surface,
        } = request
        {
            let native = init.init(gtk_surface, ());
            let Some(id) = state
                .surface_resources
                .surface_from_resource(&surface)
                .filter(|_| surface.client().is_some_and(|c| c.id() == client.id()))
            else {
                client.kill(
                    display,
                    wayland_backend::protocol::ProtocolError {
                        code: 3,
                        object_id: 1,
                        object_interface: "wl_display".into(),
                        message: "gtk_surface1 requires a live wl_surface".into(),
                    },
                );
                return;
            };
            state.gtk_menu_surfaces.insert(
                native.id(),
                GtkSurface {
                    surface: surface.downgrade(),
                    id,
                },
            );
        }
        // Source intentionally no-ops startup ID and system bell.
    }
    fn destroyed(_: &mut Self, _: ClientId, _: &shell::GtkShell1, _: &()) {}
}
impl Dispatch<surface::GtkSurface1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &surface::GtkSurface1,
        request: surface::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let surface::Request::SetDbusProperties {
            app_menu_path,
            menubar_path,
            window_object_path,
            application_object_path,
            unique_bus_name,
            ..
        } = request
        {
            let Some(id) = state
                .gtk_menu_surfaces
                .get(&r.id())
                .and_then(|s| s.live_id(state))
            else {
                return;
            };
            let path = |value: Option<String>| {
                value
                    .filter(|text| valid_object_path(text))
                    .unwrap_or_default()
            };
            let address = GtkMenuAddress {
                bus_name: unique_bus_name
                    .filter(|name| name.starts_with(':') && valid_bus_name(name))
                    .unwrap_or_default(),
                menubar_path: path(menubar_path),
                app_menu_path: path(app_menu_path),
                window_path: path(window_object_path),
                application_path: path(application_object_path),
            };
            state.mutate_surfaces(|t| t.set_gtk_menu_address(id, address));
        }
        // Source version 1 does not implement modal or present.
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &surface::GtkSurface1, _: &()) {
        if let Some(id) = state
            .gtk_menu_surfaces
            .remove(&r.id())
            .and_then(|s| s.live_id(state))
        {
            state
                .surfaces
                .mutate_when_idle(move |t| t.set_gtk_menu_address(id, GtkMenuAddress::default()));
        }
    }
}
