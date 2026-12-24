// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/wp_viewporter.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use super::ProtocolState;
use crate::compositor::{
    sub_surface::{SurfaceHierarchy, SurfaceId},
    surface_mapping::ViewportError,
    surface_observer::{ObserverId, SurfaceObserver},
};
use lawn_toolkit::base::geometry::{RectF, Size, round_to_int};
use std::{cell::Cell, rc::Rc};
use wayland_protocols::wp::viewporter::server::{wp_viewport, wp_viewporter};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
    backend::{ClientId, GlobalId},
};

pub const WP_VIEWPORTER_VERSION: u32 = 1;
/// The source Viewport observer owns only its actual resource association;
/// crop/destination and their cached commit snapshot remain in Surface.
pub(super) struct ViewportBinding {
    surface: Cell<Option<SurfaceId>>,
    observer: Cell<Option<ObserverId>>,
    resource: Weak<wp_viewport::WpViewport>,
}
impl ViewportBinding {
    fn new(surface: SurfaceId, resource: &wp_viewport::WpViewport) -> Rc<Self> {
        Rc::new(Self {
            surface: Cell::new(Some(surface)),
            observer: Cell::new(None),
            resource: resource.downgrade(),
        })
    }
    fn attach(self: &Rc<Self>, tree: &mut SurfaceHierarchy) -> bool {
        let Some(surface) = self.surface.get() else {
            return false;
        };
        if tree.surface(surface).is_none_or(|s| s.has_viewport()) {
            return false;
        }
        let observer: Rc<dyn SurfaceObserver> = self.clone();
        let Some(id) = tree.add_surface_observer(surface, &observer) else {
            return false;
        };
        self.observer.set(Some(id));
        tree.surface_mut(surface).unwrap().set_has_viewport(true);
        true
    }
    fn detach(&self, tree: &mut SurfaceHierarchy) {
        if let Some(surface) = self.surface.take() {
            if let Some(observer) = self.observer.take() {
                tree.remove_surface_observer(surface, observer);
            }
            if let Some(actual) = tree.surface_mut(surface) {
                actual.set_crop(None);
                actual.set_viewport(None);
                actual.set_has_viewport(false);
            }
        }
    }
    fn surface(&self, resource: &wp_viewport::WpViewport) -> Option<SurfaceId> {
        if let Some(surface) = self.surface.get() {
            return Some(surface);
        }
        resource.post_error(
            wp_viewport::Error::NoSurface as u32,
            "the associated surface was destroyed",
        );
        None
    }
}
impl SurfaceObserver for ViewportBinding {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, surface: SurfaceId) {
        if self.surface.get() == Some(surface) {
            if let Some(observer) = self.observer.take() {
                tree.remove_surface_observer(surface, observer);
            }
            self.surface.set(None);
        }
    }
    fn on_surface_state_applying(&self, tree: &mut SurfaceHierarchy, surface: SurfaceId) -> bool {
        let Ok(resource) = self.resource.upgrade() else {
            return true;
        };
        let Some(actual) = tree.surface(surface) else {
            return false;
        };
        match actual.cached_viewport_error() {
            ViewportError::None => true,
            ViewportError::BadSize => {
                resource.post_error(
                    wp_viewport::Error::BadSize as u32,
                    "source size must be integral without a destination",
                );
                false
            }
            ViewportError::OutOfBuffer => {
                resource.post_error(
                    wp_viewport::Error::OutOfBuffer as u32,
                    "source rectangle exceeds effective buffer contents",
                );
                false
            }
        }
    }
}

pub fn create_viewporter_global(display: &DisplayHandle) -> GlobalId {
    display
        .create_global::<ProtocolState, wp_viewporter::WpViewporter, _>(WP_VIEWPORTER_VERSION, ())
}
impl GlobalDispatch<wp_viewporter::WpViewporter, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wp_viewporter::WpViewporter>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}
impl Dispatch<wp_viewporter::WpViewporter, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &wp_viewporter::WpViewporter,
        request: wp_viewporter::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wp_viewporter::Request::GetViewport { id, surface } = request {
            let resource = init.init(id, ());
            let Some(surface) = state.surface_resources.surface_from_resource(&surface) else {
                manager.post_error(
                    wp_viewporter::Error::ViewportExists as u32,
                    "invalid surface association",
                );
                return;
            };
            let binding = ViewportBinding::new(surface, &resource);
            if state.mutate_surfaces(|tree| binding.attach(tree)) == Some(true) {
                state.viewports.insert(resource.id(), binding);
            } else {
                manager.post_error(
                    wp_viewporter::Error::ViewportExists as u32,
                    "a viewport for that surface already exists",
                );
            }
        }
    }
}
impl Dispatch<wp_viewport::WpViewport, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wp_viewport::WpViewport,
        request: wp_viewport::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, wp_viewport::Request::Destroy) {
            return;
        }
        let Some(binding) = state.viewports.get(&resource.id()) else {
            return;
        };
        let Some(surface) = binding.surface(resource) else {
            return;
        };
        match request {
            wp_viewport::Request::SetSource {
                x,
                y,
                width,
                height,
            } => {
                let crop = if [x, y, width, height] == [-1.0; 4] {
                    None
                } else if x < 0.0 || y < 0.0 || width <= 0.0 || height <= 0.0 {
                    resource.post_error(
                        wp_viewport::Error::BadValue as u32,
                        "source must have nonnegative origin and positive size",
                    );
                    return;
                } else {
                    Some(RectF::new(x, y, width, height))
                };
                state.mutate_surfaces(|tree| {
                    if let Some(surface) = tree.surface_mut(surface) {
                        surface.set_crop(crop);
                    }
                });
            }
            wp_viewport::Request::SetDestination { width, height } => {
                let scale = state
                    .server()
                    .map(|s| s.client_scale(&client.id()))
                    .unwrap_or(1.);
                let viewport = if width == -1 && height == -1 {
                    None
                } else if width <= 0 || height <= 0 {
                    resource.post_error(
                        wp_viewport::Error::BadValue as u32,
                        "destination size must be positive",
                    );
                    return;
                } else if scale == 1.0 {
                    Some(Size::new(width, height))
                } else {
                    Some(Size::new(
                        round_to_int(f64::from(width) / scale).max(1),
                        round_to_int(f64::from(height) / scale).max(1),
                    ))
                };
                state.mutate_surfaces(|tree| {
                    if let Some(surface) = tree.surface_mut(surface) {
                        surface.set_viewport(viewport);
                    }
                });
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &wp_viewport::WpViewport, _: &()) {
        if let Some(binding) = state.viewports.remove(&resource.id()) {
            state
                .surfaces
                .mutate_when_idle(move |tree| binding.detach(tree));
        }
    }
}
