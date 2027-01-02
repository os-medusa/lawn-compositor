// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/wl_compositor.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use super::ProtocolState;
use crate::{
    compositor::{sub_surface::SurfaceId, surface_mapping::Transform},
    wayland::{
        resource_reference::ResourceReference,
        server_util::{client_point_to_logical, client_rect, client_rect_to_logical},
    },
};
use lawn_toolkit::base::{
    geometry::{Point, Rect},
    region::Region,
};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc, sync::Mutex};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
    Weak as WlWeak,
    backend::{ClientId, GlobalId},
    protocol::{wl_callback, wl_compositor, wl_output, wl_region, wl_surface},
};
pub const WL_COMPOSITOR_VERSION: u32 = 4;

#[derive(Clone)]
struct SurfaceBinding {
    reference: ResourceReference,
    resource: WlWeak<wl_surface::WlSurface>,
}
/// Address association only, no extra compositor or Surface. Available to
/// native scene/input observers even while protocol State is being dispatched.
#[derive(Clone, Default)]
pub struct SurfaceResources(Rc<RefCell<BTreeMap<SurfaceId, SurfaceBinding>>>);
impl SurfaceResources {
    fn insert(&self, id: SurfaceId, resource: &wl_surface::WlSurface) {
        self.0.borrow_mut().insert(
            id,
            SurfaceBinding {
                reference: ResourceReference::new(resource),
                resource: resource.downgrade(),
            },
        );
    }
    fn remove(&self, id: SurfaceId) {
        self.0.borrow_mut().remove(&id);
    }
    /// Terminal preparation retirement removes only its exact native
    /// address. The wl_surface's own destructor remains the resource owner.
    pub(super) fn retire_prepared_root(&self, id: SurfaceId, resource: &wl_surface::WlSurface) {
        if self.surface_from_resource(resource) == Some(id) {
            self.remove(id);
        }
    }
    pub fn surface_from_resource(&self, resource: &wl_surface::WlSurface) -> Option<SurfaceId> {
        let id = resource.data::<SurfaceData>()?.0?;
        self.0
            .borrow()
            .get(&id)
            .filter(|binding| binding.reference.identifies(resource))
            .map(|_| id)
    }
    pub fn resource_for_surface(&self, id: SurfaceId) -> Option<wl_surface::WlSurface> {
        self.0.borrow().get(&id)?.resource.upgrade().ok()
    }
    pub fn surfaces(&self) -> Vec<SurfaceId> {
        self.0.borrow().keys().copied().collect()
    }
}
#[derive(Clone, Copy)]
pub struct SurfaceData(Option<SurfaceId>);
type RegionData = Mutex<Region>;
pub fn create_compositor_global(display: &DisplayHandle) -> GlobalId {
    display
        .create_global::<ProtocolState, wl_compositor::WlCompositor, _>(WL_COMPOSITOR_VERSION, ())
}
impl GlobalDispatch<wl_compositor::WlCompositor, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_compositor::WlCompositor>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}
impl Dispatch<wl_compositor::WlCompositor, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wl_compositor::WlCompositor,
        request: wl_compositor::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_compositor::Request::CreateSurface { id } => {
                let server = state.server();
                let client_id = client.id();
                let hidden = server
                    .as_ref()
                    .is_some_and(|s| s.client_surfaces_initially_hidden(&client_id));
                let scale = server
                    .as_ref()
                    .map(|s| s.client_scale(&client_id))
                    .unwrap_or(1.);
                let surface = state.mutate_surfaces(|tree| {
                    let surface = tree.create_surface();
                    tree.reparent_surface_node(surface, None);
                    tree.set_hidden(surface, hidden);
                    if let Some(actual) = tree.surface_mut(surface) {
                        actual.set_client_scale(scale);
                    }
                    surface
                });
                let native = init.init(id, SurfaceData(surface));
                if let Some(id) = surface {
                    state.surface_resources.insert(id, &native);
                } else {
                    resource.post_error(0u32, "failed to create surface");
                }
            }
            wl_compositor::Request::CreateRegion { id } => {
                init.init(id, RegionData::default());
            }
            _ => {}
        }
    }
}
impl Dispatch<wl_region::WlRegion, RegionData> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_region::WlRegion,
        request: wl_region::Request,
        data: &RegionData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_region::Request::Add {
                x,
                y,
                width,
                height,
            } => {
                let mut data = data.lock().unwrap();
                *data = data.united(&Region::from(client_rect(x, y, width, height)));
            }
            wl_region::Request::Subtract {
                x,
                y,
                width,
                height,
            } => {
                let mut data = data.lock().unwrap();
                *data = data.subtracted(&Region::from(client_rect(x, y, width, height)));
            }
            _ => {}
        }
    }
}
pub(super) fn snapshot_region(
    resource: Option<&wl_region::WlRegion>,
    scale: f64,
) -> Option<Region> {
    resource
        .and_then(|r| r.data::<RegionData>().map(|d| d.lock().unwrap().clone()))
        .map(|region| region_to_logical(region, scale, false))
}
fn region_to_logical(region: Region, scale: f64, opaque: bool) -> Region {
    if scale == 1.0 {
        return region;
    }
    let rects: Vec<_> = region
        .rects()
        .iter()
        .filter_map(|r| {
            if !opaque {
                return Some(client_rect_to_logical(*r, scale));
            }
            let left = (f64::from(r.x()) / scale).ceil() as i32;
            let top = (f64::from(r.y()) / scale).ceil() as i32;
            let right = (f64::from(r.right()) / scale).floor() as i32;
            let bottom = (f64::from(r.bottom()) / scale).floor() as i32;
            (right > left && bottom > top).then(|| Rect::from_edges(left, top, right, bottom))
        })
        .collect();
    Region::from_rects(&rects)
}
fn convert_transform(transform: WEnum<wl_output::Transform>) -> Option<Transform> {
    let WEnum::Value(transform) = transform else {
        return None;
    };
    Some(match transform {
        wl_output::Transform::Normal => Transform::Normal,
        wl_output::Transform::_90 => Transform::Rotate90,
        wl_output::Transform::_180 => Transform::Rotate180,
        wl_output::Transform::_270 => Transform::Rotate270,
        wl_output::Transform::Flipped => Transform::Flipped,
        wl_output::Transform::Flipped90 => Transform::FlippedRotate90,
        wl_output::Transform::Flipped180 => Transform::FlippedRotate180,
        wl_output::Transform::Flipped270 => Transform::FlippedRotate270,
        _ => return None,
    })
}
impl Dispatch<wl_surface::WlSurface, SurfaceData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wl_surface::WlSurface,
        request: wl_surface::Request,
        data: &SurfaceData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let Some(id) = data.0 else {
            return;
        };
        let scale = state
            .server()
            .map(|s| s.client_scale(&client.id()))
            .unwrap_or(1.);
        match request {
            wl_surface::Request::Destroy => state.check_xdg_surface_destroy(id),
            wl_surface::Request::Attach { buffer, x, y } => {
                if !state.validate_layer_attach(id, buffer.is_some()) {
                    return;
                }
                let buffer = buffer.as_ref().and_then(|b| state.buffer_from_resource(b));
                let offset = client_point_to_logical(Point::new(x, y), scale);
                let _ = state.mutate_surfaces(|tree| {
                    if let Some(s) = tree.surface_mut(id) {
                        s.attach(buffer.as_ref(), offset);
                    }
                });
            }
            wl_surface::Request::Damage {
                x,
                y,
                width,
                height,
            } => {
                let rect = client_rect_to_logical(client_rect(x, y, width, height), scale);
                let _ = state.mutate_surfaces(|tree| {
                    if let Some(s) = tree.surface_mut(id) {
                        s.damage(rect);
                    }
                });
            }
            wl_surface::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                let rect = client_rect(x, y, width, height);
                let _ = state.mutate_surfaces(|tree| {
                    if let Some(s) = tree.surface_mut(id) {
                        s.damage_buffer(rect);
                    }
                });
            }
            wl_surface::Request::Frame { callback } => {
                let callback = init.init(callback, ());
                let weak = callback.downgrade();
                let server = state.server.clone();
                let registered = state
                    .mutate_surfaces(|tree| {
                        if let Some(surface) = tree.surface_mut(id) {
                            surface.request_frame_callback(move |time| {
                                let Ok(callback) = weak.upgrade() else {
                                    return;
                                };
                                if let Some(time) = time {
                                    if let (Some(server), Some(client)) =
                                        (server.upgrade(), callback.client())
                                    {
                                        if !server.is_client_destroyed(&client.id()) {
                                            callback.done(time); // destructor event
                                            let _ = server.flush_client(&client.id());
                                            return;
                                        }
                                    }
                                }
                                if let Some(handle) = callback.handle().upgrade() {
                                    let _ = handle.destroy_object::<ProtocolState>(&callback.id());
                                }
                            });
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !registered {
                    if let Some(handle) = callback.handle().upgrade() {
                        let _ = handle.destroy_object::<ProtocolState>(&callback.id());
                    }
                }
            }
            wl_surface::Request::SetOpaqueRegion { region } => {
                let region = region
                    .and_then(|r| r.data::<RegionData>().map(|d| d.lock().unwrap().clone()))
                    .unwrap_or_default();
                let region = region_to_logical(region, scale, true);
                let _ = state.mutate_surfaces(|tree| {
                    if let Some(s) = tree.surface_mut(id) {
                        s.set_opaque_region(&region);
                    }
                });
            }
            wl_surface::Request::SetInputRegion { region } => {
                let region = region
                    .and_then(|r| r.data::<RegionData>().map(|d| d.lock().unwrap().clone()))
                    .map(|r| region_to_logical(r, scale, false));
                let _ = state.mutate_surfaces(|tree| {
                    if let Some(s) = tree.surface_mut(id) {
                        if let Some(region) = region {
                            s.set_input_region(&region);
                        } else {
                            s.reset_input_region();
                        }
                    }
                });
            }
            wl_surface::Request::Commit => {
                if state.surfaces.read(|tree| {
                    tree.surface(id)
                        .is_some_and(|s| !s.pending_buffer_size_valid())
                }) {
                    resource.post_error(
                        wl_surface::Error::InvalidSize,
                        "buffer dimensions must be integer multiples of buffer scale",
                    );
                    return;
                }
                let server = state.server().expect("dispatch owns server");
                let Some(slot) = server.reserve_commit_slot(&client.id(), state.client_cu_limit)
                else {
                    const WL_DISPLAY_ERROR_NO_MEMORY: u32 = 2;
                    server.reject_client(
                        client.id(),
                        WL_DISPLAY_ERROR_NO_MEMORY,
                        c"client live commit queue is full",
                    );
                    return;
                };
                if state.validate_xdg_commit(id) && state.validate_layer_commit(id) {
                    state.commit_native_surface(id, slot);
                }
            }
            wl_surface::Request::SetBufferTransform { transform } => {
                if let Some(transform) = convert_transform(transform) {
                    let _ = state.mutate_surfaces(|tree| {
                        if let Some(s) = tree.surface_mut(id) {
                            s.set_buffer_transform(transform);
                        }
                    });
                } else {
                    resource.post_error(
                        wl_surface::Error::InvalidTransform as u32,
                        "buffer transform must be one of the wl_output.transform values",
                    );
                }
            }
            wl_surface::Request::SetBufferScale { scale } => {
                if scale < 1 {
                    resource.post_error(
                        wl_surface::Error::InvalidScale as u32,
                        "buffer scale must be at least one",
                    );
                } else {
                    let _ = state.mutate_surfaces(|tree| {
                        if let Some(s) = tree.surface_mut(id) {
                            s.set_buffer_scale(scale);
                        }
                    });
                }
            }
            _ => {}
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        resource: &wl_surface::WlSurface,
        data: &SurfaceData,
    ) {
        state.foreign_surface_destroying(resource);
        if let Some(id) = data.0 {
            state.syncobj_surfaces.remove(&id);
            let resources = state.surface_resources.clone();
            state.surfaces.mutate_when_idle(move |tree| {
                tree.destroy_surface(id);
                resources.remove(id);
            });
        }
    }
}
impl Dispatch<wl_callback::WlCallback, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_callback::WlCallback,
        _: wl_callback::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}
