// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{ProtocolState, surface_blur::path_from_array, wl_compositor::SurfaceResources};
use crate::{
    compositor::{
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::{PlacementAnchor, PlacementEdge, ResizeAnchor, WindowLevel},
    },
    wayland::server::Server,
    wm::{
        window::Window,
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::{
    base::geometry::{Rect, Size},
    ui::path::Path,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    io,
    rc::{Rc, Weak},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
    Weak as WlWeak,
    backend::{ClientId, GlobalId, ObjectId},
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
        wayland_scanner::generate_interfaces!("protocols/cutefish-window-hints-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/cutefish-window-hints-v1.xml");
}
use protocol::cutefish_window_hints_v1 as hints;

#[derive(Clone, Copy)]
pub struct HintsGlobalId(u64);
struct Binding {
    resource: WlWeak<hints::CutefishWindowHintsV1>,
    sent: RefCell<BTreeMap<String, (Rect, bool)>>,
}
impl Binding {
    fn send_work_areas(&self, manager: &WindowManager) {
        let Ok(resource) = self.resource.upgrade() else {
            return;
        };
        for area in manager.output_areas() {
            if area.name.is_empty() || area.work_area.is_empty() {
                continue;
            }
            let entry = (area.work_area, area.primary);
            if self.sent.borrow().get(&area.name) == Some(&entry) {
                continue;
            }
            self.sent.borrow_mut().insert(area.name.clone(), entry);
            let b = area.work_area;
            resource.work_area(
                area.name,
                b.x(),
                b.y(),
                b.width(),
                b.height(),
                u32::from(area.primary),
            );
        }
    }
}
struct Global {
    manager: Option<Weak<WindowManager>>,
    observer: Cell<Option<ManagerObserverId>>,
    registry: Weak<RefCell<Registry>>,
    surface_resources: SurfaceResources,
    bindings: RefCell<HashMap<ObjectId, Rc<Binding>>>,
}
impl Global {
    fn manager(&self) -> Option<Rc<WindowManager>> {
        self.manager.as_ref()?.upgrade()
    }
    fn send_work_areas(&self) {
        let Some(manager) = self.manager() else {
            return;
        };
        let bindings: Vec<_> = self.bindings.borrow().values().cloned().collect();
        for binding in bindings {
            binding.send_work_areas(&manager);
        }
    }
}
impl WindowManagerObserver for Global {
    fn on_outputs_changed(&self, _: &mut SurfaceHierarchy) {
        self.send_work_areas();
    }
    fn on_exclusive_zones_changed(&self, _: &mut SurfaceHierarchy) {
        self.send_work_areas();
    }
    fn on_fullscreen_reveal_changed(
        &self,
        _: &mut SurfaceHierarchy,
        w: &Window,
        offset: i32,
        duration: i32,
    ) {
        if let Some(registry) = self.registry.upgrade() {
            WindowHintsRegistry(registry).send_fullscreen_reveal(
                &self.surface_resources,
                w,
                offset,
                duration,
            );
        }
    }
}
impl Drop for Global {
    fn drop(&mut self) {
        if let Some(manager) = self.manager() {
            if let Some(id) = self.observer.take() {
                manager.remove_observer(id);
            }
        }
    }
}
#[derive(Default)]
struct Registry {
    next: u64,
    globals: BTreeMap<u64, Rc<Global>>,
}
#[derive(Clone, Default)]
pub struct WindowHintsRegistry(Rc<RefCell<Registry>>);
impl WindowHintsRegistry {
    fn register(
        &self,
        manager: Option<&Rc<WindowManager>>,
        surface_resources: SurfaceResources,
    ) -> HintsGlobalId {
        let global = Rc::new(Global {
            manager: manager.map(Rc::downgrade),
            observer: Cell::new(None),
            registry: Rc::downgrade(&self.0),
            surface_resources,
            bindings: RefCell::default(),
        });
        if let Some(manager) = manager {
            let observer: Rc<dyn WindowManagerObserver> = global.clone();
            global.observer.set(Some(manager.add_observer(&observer)));
        }
        let mut state = self.0.borrow_mut();
        state.next = state
            .next
            .checked_add(1)
            .expect("window hints global identity exhausted");
        let id = HintsGlobalId(state.next);
        state.globals.insert(id.0, global);
        id
    }
    fn global(&self, id: HintsGlobalId) -> Option<Rc<Global>> {
        self.0.borrow().globals.get(&id.0).cloned()
    }
    fn resources_for_client(&self, client: &ClientId) -> Vec<hints::CutefishWindowHintsV1> {
        let mut resources = vec![];
        for global in self.0.borrow().globals.values() {
            for b in global.bindings.borrow().values() {
                if let Ok(resource) = b.resource.upgrade() {
                    if resource.client().is_some_and(|c| c.id() == *client) {
                        resources.push(resource);
                    }
                }
            }
        }
        resources
    }
    pub fn send_interactive_resize(
        &self,
        surfaces: &SurfaceResources,
        id: SurfaceId,
        active: bool,
    ) {
        let Some(surface) = surfaces.resource_for_surface(id) else {
            return;
        };
        let Some(client) = surface.client() else {
            return;
        };
        for resource in self.resources_for_client(&client.id()) {
            resource.interactive_resize(&surface, u32::from(active));
        }
    }
    pub fn send_fullscreen_reveal(
        &self,
        surfaces: &SurfaceResources,
        w: &Window,
        offset: i32,
        duration: i32,
    ) {
        let Some(surface) = w
            .root_surface()
            .and_then(|id| surfaces.resource_for_surface(id))
        else {
            return;
        };
        let Some(client) = surface.client() else {
            return;
        };
        for resource in self.resources_for_client(&client.id()) {
            resource.fullscreen_reveal(&surface, offset, duration as u32);
        }
    }
}
pub fn create_window_hints_global(
    server: &Rc<Server<ProtocolState>>,
    manager: Option<&Rc<WindowManager>>,
) -> io::Result<GlobalId> {
    let id = server.with_state(|state| {
        state
            .window_hints
            .register(manager, state.surface_resources.clone())
    })?;
    Ok(server
        .handle()
        .create_global::<ProtocolState, hints::CutefishWindowHintsV1, _>(1, id))
}
impl GlobalDispatch<hints::CutefishWindowHintsV1, HintsGlobalId> for ProtocolState {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<hints::CutefishWindowHintsV1>,
        id: &HintsGlobalId,
        init: &mut DataInit<'_, Self>,
    ) {
        let native = init.init(r, *id);
        if let Some(global) = state.window_hints.global(*id) {
            let binding = Rc::new(Binding {
                resource: native.downgrade(),
                sent: RefCell::default(),
            });
            global
                .bindings
                .borrow_mut()
                .insert(native.id(), binding.clone());
            if let Some(manager) = global.manager() {
                binding.send_work_areas(&manager);
            }
        }
    }
}
fn placement_edge(edge: WEnum<hints::PlacementEdge>) -> Option<PlacementEdge> {
    use hints::PlacementEdge::*;
    match edge {
        WEnum::Value(None) => Some(PlacementEdge::None),
        WEnum::Value(Top) => Some(PlacementEdge::Top),
        WEnum::Value(Bottom) => Some(PlacementEdge::Bottom),
        WEnum::Value(Left) => Some(PlacementEdge::Left),
        WEnum::Value(Right) => Some(PlacementEdge::Right),
        WEnum::Value(TopLeft) => Some(PlacementEdge::TopLeft),
        WEnum::Value(BottomLeft) => Some(PlacementEdge::BottomLeft),
        WEnum::Value(TopRight) => Some(PlacementEdge::TopRight),
        WEnum::Value(BottomRight) => Some(PlacementEdge::BottomRight),
        _ => Option::None,
    }
}
impl Dispatch<hints::CutefishWindowHintsV1, HintsGlobalId> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &hints::CutefishWindowHintsV1,
        request: hints::Request,
        id: &HintsGlobalId,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use hints::Request::*;
        let invalid = |message: &str| r.post_error(hints::Error::InvalidValue, message);
        let surface_id = |surface: &wayland_server::protocol::wl_surface::WlSurface| {
            state
                .surface_resources
                .surface_from_resource(surface)
                .filter(|_| surface.client().is_some_and(|c| c.id() == client.id()))
        };
        // Validation happens before updating the actual Surface, as in C++.
        match request {
            Destroy => {}
            SetSkipTaskbar { surface, skip } => {
                if skip > 1 {
                    invalid("skip_taskbar must be zero or one");
                    return;
                }
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| t.set_skip_taskbar(id, skip != 0));
                }
            }
            SetAlwaysOnTop { surface, on_top } => {
                if on_top > 1 {
                    invalid("always_on_top must be zero or one");
                    return;
                }
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| t.set_always_on_top(id, on_top != 0));
                }
            }
            SetResizeAnchor { surface, anchor } => {
                let value = match anchor {
                    WEnum::Value(hints::ResizeAnchor::TopLeft) => ResizeAnchor::TopLeft,
                    WEnum::Value(hints::ResizeAnchor::Center) => ResizeAnchor::Center,
                    _ => {
                        invalid("unknown resize anchor");
                        return;
                    }
                };
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| {
                        if let Some(s) = t.surface_mut(id) {
                            s.set_resize_anchor(value);
                        }
                    });
                }
            }
            SetServerResize { surface, enabled } => {
                if enabled > 1 {
                    invalid("server_resize must be zero or one");
                    return;
                }
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| {
                        if let Some(s) = t.surface_mut(id) {
                            s.set_server_resize(enabled != 0);
                        }
                    });
                }
            }
            SetRestoreId {
                surface,
                id: restore,
            } => {
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| {
                        if let Some(s) = t.surface_mut(id) {
                            s.set_restore_id(restore);
                        }
                    });
                }
            }
            SetRestoreSize {
                surface,
                width,
                height,
            } => {
                if width < 0 || height < 0 {
                    invalid("restore size must not be negative");
                    return;
                }
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| {
                        if let Some(s) = t.surface_mut(id) {
                            s.set_restore_size(Size::new(width, height));
                        }
                    });
                }
            }
            SetPlacementAnchor {
                surface,
                x,
                y,
                width,
                height,
                anchor,
                gravity,
            } => {
                if width < 0 || height < 0 {
                    invalid("placement anchor size must not be negative");
                    return;
                }
                let (Some(anchor), Some(gravity)) =
                    (placement_edge(anchor), placement_edge(gravity))
                else {
                    invalid("unknown placement edge");
                    return;
                };
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| {
                        if let Some(s) = t.surface_mut(id) {
                            s.set_placement_anchor(Some(PlacementAnchor {
                                rect: Rect::new(x, y, width, height),
                                anchor,
                                gravity,
                            }));
                        }
                    });
                }
            }
            UnsetPlacementAnchor { surface } => {
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| {
                        if let Some(s) = t.surface_mut(id) {
                            s.set_placement_anchor(None);
                        }
                    });
                }
            }
            SetBodyShape { surface, path } => {
                let Some(path) = path_from_array(&path) else {
                    invalid("malformed body shape");
                    return;
                };
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| t.set_body_shape(id, path));
                }
            }
            UnsetBodyShape { surface } => {
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| t.set_body_shape(id, Path::default()));
                }
            }
            SetShadow { surface, shadow } => {
                if shadow > 1 {
                    invalid("shadow must be zero or one");
                    return;
                }
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| t.set_casts_shadow(id, shadow != 0));
                }
            }
            SetOpacity { surface, opacity } => {
                if !(0. ..=1.).contains(&opacity) {
                    invalid("opacity must be between zero and one");
                    return;
                }
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| t.set_opacity(id, opacity as f32));
                }
            }
            HideApplication { surface } => {
                let Some(manager) = state.window_hints.global(*id).and_then(|g| g.manager()) else {
                    return;
                };
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| {
                        let window = manager.window_for_surface(t, id);
                        manager.hide_application(t, window.as_deref());
                    });
                }
            }
            SetFullscreenBars {
                surface,
                height,
                push,
            } => {
                if height < 0 || push > 1 {
                    invalid(
                        "fullscreen bars need a height of zero or more and a push of zero or one",
                    );
                    return;
                }
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| t.set_fullscreen_bars(id, Some(height), push != 0));
                }
            }
            SetLevel { surface, level } => {
                let level = match level {
                    WEnum::Value(hints::Level::Normal) => WindowLevel::Normal,
                    WEnum::Value(hints::Level::Floating) => WindowLevel::Floating,
                    WEnum::Value(hints::Level::AboveDock) => WindowLevel::AboveDock,
                    _ => {
                        invalid("unknown level");
                        return;
                    }
                };
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| t.set_level(id, level));
                }
            }
            UnsetFullscreenBars { surface } => {
                if let Some(id) = surface_id(&surface) {
                    state.mutate_surfaces(|t| t.set_fullscreen_bars(id, None, false));
                }
            }
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &hints::CutefishWindowHintsV1,
        id: &HintsGlobalId,
    ) {
        if let Some(global) = state.window_hints.global(*id) {
            global.bindings.borrow_mut().remove(&r.id());
        }
    }
}
