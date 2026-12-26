// SPDX-License-Identifier: BSD-3-Clause
//! Optional, client-owned layer presentation declaration.
use super::ProtocolState;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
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
        wayland_scanner::generate_interfaces!("protocols/lawn-layer-overview-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/lawn-layer-overview-v1.xml");
}
use protocol::lawn_layer_overview_manager_v1 as overview;
pub fn create_layer_overview_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, overview::LawnLayerOverviewManagerV1, _>(1, ())
}
impl GlobalDispatch<overview::LawnLayerOverviewManagerV1, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<overview::LawnLayerOverviewManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}
impl Dispatch<overview::LawnLayerOverviewManagerV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &overview::LawnLayerOverviewManagerV1,
        request: overview::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let overview::Request::SetBehavior { surface, behavior } = request {
            let WEnum::Value(behavior) = behavior else {
                return;
            };
            if !surface.client().is_some_and(|c| c.id() == client.id()) {
                return;
            }
            let Some(root) = state.surface_resources.surface_from_resource(&surface) else {
                return;
            };
            let Some(layer) = state
                .layer_surfaces
                .values()
                .find(|l| l.is_root(root))
                .cloned()
            else {
                return;
            };
            state.mutate_surfaces(|t| {
                layer.set_overview_behavior(t, resource.id(), behavior == overview::Behavior::Hide)
            });
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        resource: &overview::LawnLayerOverviewManagerV1,
        _: &(),
    ) {
        for layer in state.layer_surfaces.values().cloned().collect::<Vec<_>>() {
            layer.withdraw_overview_behavior(&resource.id());
        }
    }
}
