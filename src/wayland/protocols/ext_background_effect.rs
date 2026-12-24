// Copyright 2026 Jordi Gomez <gnugomez@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{ProtocolState, wl_compositor::snapshot_region};
use crate::compositor::{
    sub_surface::{SurfaceHierarchy, SurfaceId},
    surface_observer::{ObserverId, SurfaceObserver},
};
use lawn_toolkit::base::region::Region;
use std::{cell::Cell, rc::Rc};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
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
        wayland_scanner::generate_interfaces!("protocols/ext-background-effect-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/ext-background-effect-v1.xml");
}
use protocol::{
    ext_background_effect_manager_v1 as manager, ext_background_effect_surface_v1 as effect,
};
pub(super) struct BackgroundEffect {
    surface: Cell<Option<SurfaceId>>,
    observer: Cell<Option<ObserverId>>,
    has_blur: Cell<bool>,
}
impl BackgroundEffect {
    fn new(surface: SurfaceId) -> Rc<Self> {
        Rc::new(Self {
            surface: Cell::new(Some(surface)),
            observer: Cell::new(None),
            has_blur: Cell::new(false),
        })
    }
    fn attach(self: &Rc<Self>, tree: &mut SurfaceHierarchy) -> bool {
        let Some(surface) = self.surface.get() else {
            return false;
        };
        let observer: Rc<dyn SurfaceObserver> = self.clone();
        let Some(observer) = tree.add_surface_observer(surface, &observer) else {
            return false;
        };
        self.observer.set(Some(observer));
        true
    }
    fn detach(&self, tree: &mut SurfaceHierarchy) {
        if let Some(id) = self.surface.take() {
            if self.has_blur.get() {
                if let Some(surface) = tree.surface_mut(id) {
                    surface.set_background_blur_region(&Region::default());
                }
            }
            if let Some(observer) = self.observer.take() {
                tree.remove_surface_observer(id, observer);
            }
        }
    }
}
impl SurfaceObserver for BackgroundEffect {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
        if self.surface.take() == Some(id) {
            if let Some(observer) = self.observer.take() {
                tree.remove_surface_observer(id, observer);
            }
        }
    }
}
pub fn create_background_effect_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, manager::ExtBackgroundEffectManagerV1, _>(1, ())
}
impl GlobalDispatch<manager::ExtBackgroundEffectManagerV1, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::ExtBackgroundEffectManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, ()).capabilities(manager::Capability::Blur);
    }
}
impl Dispatch<manager::ExtBackgroundEffectManagerV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &manager::ExtBackgroundEffectManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetBackgroundEffect { id, surface } = request {
            let native = init.init(id, ());
            let Some(surface) = state
                .surface_resources
                .surface_from_resource(&surface)
                .filter(|_| surface.client().is_some_and(|c| c.id() == client.id()))
            else {
                return;
            };
            if state
                .background_effects
                .values()
                .any(|effect| effect.surface.get() == Some(surface))
            {
                r.post_error(
                    manager::Error::BackgroundEffectExists,
                    "the surface already has a background effect object",
                );
                return;
            }
            let binding = BackgroundEffect::new(surface);
            if state.mutate_surfaces(|tree| binding.attach(tree)) == Some(true) {
                state.background_effects.insert(native.id(), binding);
            }
        }
    }
}
impl Dispatch<effect::ExtBackgroundEffectSurfaceV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &effect::ExtBackgroundEffectSurfaceV1,
        request: effect::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let effect::Request::SetBlurRegion { region } = request {
            let Some(binding) = state.background_effects.get(&r.id()) else {
                return;
            };
            let Some(surface) = binding.surface.get() else {
                r.post_error(
                    effect::Error::SurfaceDestroyed,
                    "the surface has been destroyed",
                );
                return;
            };
            let scale = state
                .server()
                .map(|s| s.client_scale(&client.id()))
                .unwrap_or(1.);
            let region = snapshot_region(region.as_ref(), scale).unwrap_or_default();
            state.mutate_surfaces(|tree| {
                if let Some(surface) = tree.surface_mut(surface) {
                    binding.has_blur.set(!region.is_empty());
                    surface.set_background_blur_region(&region);
                }
            });
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &effect::ExtBackgroundEffectSurfaceV1, _: &()) {
        if let Some(binding) = state.background_effects.remove(&r.id()) {
            state
                .surfaces
                .mutate_when_idle(move |tree| binding.detach(tree));
        }
    }
}
