// Copyright 2023 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/wp_fractional_scale.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use super::ProtocolState;
use crate::compositor::{
    sub_surface::{SurfaceHierarchy, SurfaceId},
    surface_observer::{ObserverId, SurfaceObserver},
};
use std::{cell::Cell, rc::Rc};
use wayland_protocols::wp::fractional_scale::v1::server::{
    wp_fractional_scale_manager_v1 as manager, wp_fractional_scale_v1 as scale,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
    backend::{ClientId, GlobalId},
};

pub const WP_FRACTIONAL_SCALE_VERSION: u32 = 1;
pub(super) struct FractionalBinding {
    surface: Cell<Option<SurfaceId>>,
    observer: Cell<Option<ObserverId>>,
    resource: Weak<scale::WpFractionalScaleV1>,
    wire_scale: Cell<u32>,
}
impl FractionalBinding {
    fn new(id: SurfaceId, resource: &scale::WpFractionalScaleV1) -> Rc<Self> {
        Rc::new(Self {
            surface: Cell::new(Some(id)),
            observer: Cell::new(None),
            resource: resource.downgrade(),
            wire_scale: Cell::new(0),
        })
    }
    fn attach(self: &Rc<Self>, tree: &mut SurfaceHierarchy) -> bool {
        let Some(id) = self.surface.get() else {
            return false;
        };
        if tree.surface(id).is_none_or(|s| s.has_fractional_scale()) {
            return false;
        }
        let observer: Rc<dyn SurfaceObserver> = self.clone();
        let Some(observer) = tree.add_surface_observer(id, &observer) else {
            return false;
        };
        self.observer.set(Some(observer));
        tree.surface_mut(id).unwrap().set_has_fractional_scale(true);
        self.on_scale_factor_changed(tree, id);
        true
    }
    fn detach(&self, tree: &mut SurfaceHierarchy) {
        if let Some(id) = self.surface.take() {
            if let Some(observer) = self.observer.take() {
                tree.remove_surface_observer(id, observer);
            }
            if let Some(actual) = tree.surface_mut(id) {
                actual.set_has_fractional_scale(false);
            }
        }
    }
}
impl SurfaceObserver for FractionalBinding {
    fn on_scale_factor_changed(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
        let value = tree.preferred_scale_for(Some(id));
        if self.wire_scale.replace(value) != value {
            if let Ok(resource) = self.resource.upgrade() {
                resource.preferred_scale(value);
            }
        }
    }
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
        if self.surface.get() == Some(id) {
            if let Some(observer) = self.observer.take() {
                tree.remove_surface_observer(id, observer);
            }
            self.surface.set(None);
        }
    }
}
pub fn create_fractional_scale_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, manager::WpFractionalScaleManagerV1, _>(
        WP_FRACTIONAL_SCALE_VERSION,
        (),
    )
}
impl GlobalDispatch<manager::WpFractionalScaleManagerV1, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<manager::WpFractionalScaleManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}
impl Dispatch<manager::WpFractionalScaleManagerV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &manager::WpFractionalScaleManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetFractionalScale { id, surface } = request {
            let resource = init.init(id, ());
            let Some(id) = state.surface_resources.surface_from_resource(&surface) else {
                manager.post_error(
                    manager::Error::FractionalScaleExists as u32,
                    "invalid surface association",
                );
                return;
            };
            let binding = FractionalBinding::new(id, &resource);
            if state.mutate_surfaces(|tree| binding.attach(tree)) == Some(true) {
                state.fractional_scales.insert(resource.id(), binding);
            } else {
                manager.post_error(
                    manager::Error::FractionalScaleExists as u32,
                    "a fractional scale object for that surface already exists",
                );
            }
        }
    }
}
impl Dispatch<scale::WpFractionalScaleV1, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &scale::WpFractionalScaleV1,
        _: scale::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &scale::WpFractionalScaleV1, _: &()) {
        if let Some(binding) = state.fractional_scales.remove(&resource.id()) {
            state
                .surfaces
                .mutate_when_idle(move |tree| binding.detach(tree));
        }
    }
}
