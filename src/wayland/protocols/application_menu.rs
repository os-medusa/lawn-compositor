// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    ProtocolState,
    dbus_address::{valid_bus_name, valid_object_path},
};
use crate::compositor::{sub_surface::SurfaceId, surface::MenuAddress};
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
        wayland_scanner::generate_interfaces!("protocols/appmenu.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/appmenu.xml");
}
use protocol::{org_kde_kwin_appmenu as menu, org_kde_kwin_appmenu_manager as manager};
pub const APP_MENU_VERSION: u32 = 2;
pub(super) struct MenuSurface {
    surface: Weak<wl_surface::WlSurface>,
    id: SurfaceId,
    source: u64,
}
impl MenuSurface {
    fn live_id(&self, state: &ProtocolState) -> Option<SurfaceId> {
        let native = self.surface.upgrade().ok()?;
        state
            .surface_resources
            .surface_from_resource(&native)
            .filter(|id| *id == self.id)
    }
}
pub fn create_application_menu_global(display: &DisplayHandle) -> GlobalId {
    display
        .create_global::<ProtocolState, manager::OrgKdeKwinAppmenuManager, _>(APP_MENU_VERSION, ())
}
impl GlobalDispatch<manager::OrgKdeKwinAppmenuManager, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::OrgKdeKwinAppmenuManager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, ());
    }
}
impl Dispatch<manager::OrgKdeKwinAppmenuManager, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &manager::OrgKdeKwinAppmenuManager,
        request: manager::Request,
        _: &(),
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::Create { id, surface } = request {
            let native = init.init(id, ());
            let Some(root) = state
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
                        message: "menu requires a live wl_surface".into(),
                    },
                );
                return;
            };
            if let Some(Some(source)) =
                state.mutate_surfaces(|t| t.surface_mut(root).map(|s| s.add_menu_source()))
            {
                state.application_menu_surfaces.insert(
                    native.id(),
                    MenuSurface {
                        surface: surface.downgrade(),
                        id: root,
                        source,
                    },
                );
            }
        }
    }
    fn destroyed(_: &mut Self, _: ClientId, _: &manager::OrgKdeKwinAppmenuManager, _: &()) {}
}
impl Dispatch<menu::OrgKdeKwinAppmenu, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &menu::OrgKdeKwinAppmenu,
        request: menu::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let menu::Request::SetAddress {
            service_name,
            object_path,
        } = request
        {
            let Some(binding) = state.application_menu_surfaces.get(&r.id()) else {
                return;
            };
            let Some(id) = binding.live_id(state) else {
                return;
            };
            let source = binding.source;
            let address = if valid_bus_name(&service_name) && valid_object_path(&object_path) {
                MenuAddress {
                    service: service_name,
                    path: object_path,
                }
            } else {
                MenuAddress::default()
            };
            state.mutate_surfaces(|t| t.set_menu_address(id, source, address));
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &menu::OrgKdeKwinAppmenu, _: &()) {
        if let Some(binding) = state.application_menu_surfaces.remove(&r.id()) {
            if let Some(id) = binding.live_id(state) {
                state
                    .surfaces
                    .mutate_when_idle(move |t| t.remove_menu_source(id, binding.source));
            }
        }
    }
}
