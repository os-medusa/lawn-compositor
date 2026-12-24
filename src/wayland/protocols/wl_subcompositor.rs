// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/wl_subcompositor.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Native wl_subcompositor v1 and wl_subsurface role requests. The role
//! identity is the original SurfaceHierarchy's role, not a parallel tree.
use super::ProtocolState;
use crate::compositor::sub_surface::SubSurfaceId;
use lawn_toolkit::base::geometry::Point;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, GlobalId},
    protocol::{wl_subcompositor, wl_subsurface},
};
pub const WL_SUBCOMPOSITOR_VERSION: u32 = 1;
#[derive(Clone, Copy)]
pub struct SubsurfaceData(Option<SubSurfaceId>);
pub fn create_subcompositor_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, wl_subcompositor::WlSubcompositor, _>(
        WL_SUBCOMPOSITOR_VERSION,
        (),
    )
}
impl GlobalDispatch<wl_subcompositor::WlSubcompositor, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_subcompositor::WlSubcompositor>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}
impl Dispatch<wl_subcompositor::WlSubcompositor, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &wl_subcompositor::WlSubcompositor,
        request: wl_subcompositor::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wl_subcompositor::Request::GetSubsurface {
            id,
            surface,
            parent,
        } = request
        {
            let child = state.surface_resources.surface_from_resource(&surface);
            let parent = state.surface_resources.surface_from_resource(&parent);
            let role = match (child, parent) {
                (Some(child), Some(parent)) => state
                    .mutate_surfaces(|tree| tree.create_subsurface(child, parent))
                    .flatten(),
                _ => None,
            };
            init.init(id, SubsurfaceData(role));
            if role.is_none() {
                resource.post_error(
                    wl_subcompositor::Error::BadSurface as u32,
                    "invalid surface",
                );
            }
        }
    }
}
impl Dispatch<wl_subsurface::WlSubsurface, SubsurfaceData> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &wl_subsurface::WlSubsurface,
        request: wl_subsurface::Request,
        data: &SubsurfaceData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(role) = data.0 else {
            return;
        };
        match request {
            wl_subsurface::Request::Destroy => {}
            wl_subsurface::Request::SetPosition { x, y } => {
                state.mutate_surfaces(|tree| tree.set_position(role, Point::new(x, y)));
            }
            wl_subsurface::Request::PlaceAbove { sibling } => {
                let reference = state.surface_resources.surface_from_resource(&sibling);
                if let Some(reference) = reference {
                    if state.mutate_surfaces(|tree| tree.place_above(role, reference))
                        == Some(false)
                    {
                        resource.post_error(
                            wl_subsurface::Error::BadSurface as u32,
                            "reference must be a parent or sibling surface",
                        );
                    }
                } else {
                    resource.post_error(
                        wl_subsurface::Error::BadSurface as u32,
                        "reference must be a parent or sibling surface",
                    );
                }
            }
            wl_subsurface::Request::PlaceBelow { sibling } => {
                let reference = state.surface_resources.surface_from_resource(&sibling);
                if let Some(reference) = reference {
                    if state.mutate_surfaces(|tree| tree.place_below(role, reference))
                        == Some(false)
                    {
                        resource.post_error(
                            wl_subsurface::Error::BadSurface as u32,
                            "reference must be a parent or sibling surface",
                        );
                    }
                } else {
                    resource.post_error(
                        wl_subsurface::Error::BadSurface as u32,
                        "reference must be a parent or sibling surface",
                    );
                }
            }
            wl_subsurface::Request::SetSync => {
                state.mutate_surfaces(|tree| tree.set_commit_behavior(role, true));
            }
            wl_subsurface::Request::SetDesync => {
                state.mutate_surfaces(|tree| tree.set_commit_behavior(role, false));
            }
            _ => {}
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        _: &wl_subsurface::WlSubsurface,
        data: &SubsurfaceData,
    ) {
        if let Some(role) = data.0 {
            state
                .surfaces
                .mutate_when_idle(move |tree| tree.destroy_subsurface(role));
        }
    }
}
