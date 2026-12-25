// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source ShellWindow's compositor role, metadata, surface and lifetime.
// The existing frame path supplies the actual panel buffer; no fake view.
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
    },
    render::glass::GlassParams,
    wm::{
        shell_surface::ShellSurface,
        types::{FocusPolicy, PanelBehavior, ScreenEdge, WindowRole},
        window::Window,
        window_manager::{ShellWindowMetadata, WindowManager},
    },
};
use lawn_toolkit::{
    base::{
        geometry::{Point, Rect, Size},
        region::Region,
    },
    ui::path::Path,
};
use std::rc::Rc;

pub struct ShellWindowSurface {
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    surface: SurfaceId,
    role: Rc<ShellSurface>,
    zone_token: u64,
    metadata: ShellWindowMetadata,
    size: Size,
    shown: bool,
    dialog: bool,
    under_parent: bool,
    buffer: Option<Rc<dyn SurfaceBuffer>>,
}
impl ShellWindowSurface {
    pub fn new(
        t: &mut SurfaceHierarchy,
        dispatcher: SurfaceDispatcher,
        manager: Rc<WindowManager>,
        zone_token: u64,
        role: WindowRole,
    ) -> Option<Self> {
        if zone_token == 0 {
            return None;
        }
        let surface = t.create_surface();
        let Some(shell) = ShellSurface::new(t, dispatcher.clone(), &manager, surface) else {
            t.destroy_surface(surface);
            return None;
        };
        if !shell.set_toplevel(t) {
            shell.shutdown(t);
            t.destroy_surface(surface);
            return None;
        }
        let metadata = ShellWindowMetadata {
            role,
            focus_policy: if role == WindowRole::Osd {
                FocusPolicy::NoFocus
            } else {
                FocusPolicy::Normal
            },
            ..Default::default()
        };
        manager.set_shell_metadata(t, surface, metadata.clone());
        Some(Self {
            dispatcher,
            manager,
            surface,
            role: shell,
            zone_token,
            metadata,
            size: Size::default(),
            shown: false,
            dialog: false,
            under_parent: false,
            buffer: None,
        })
    }
    pub fn surface(&self) -> SurfaceId {
        self.surface
    }
    pub fn shell_surface(&self) -> &Rc<ShellSurface> {
        &self.role
    }
    pub fn window(&self) -> Option<Rc<Window>> {
        self.role.window()
    }
    pub fn geometry(&self) -> Rect {
        Rect::from_origin_size(self.metadata.position, self.size)
    }
    pub fn drawn_bounds(&self) -> Rect {
        self.window().map_or_else(
            || self.geometry(),
            |w| {
                let offset = w.presentation_offset();
                w.bounds().translated(offset.x, offset.y)
            },
        )
    }
    pub fn shown(&self) -> bool {
        self.shown
    }
    fn apply_metadata(&self, t: &mut SurfaceHierarchy) {
        self.manager
            .set_shell_metadata(t, self.surface, self.metadata.clone());
    }
    pub fn set_focus_policy(&mut self, t: &mut SurfaceHierarchy, policy: FocusPolicy) {
        self.metadata.focus_policy = policy;
        self.apply_metadata(t);
    }
    pub fn set_panel_behavior(&mut self, t: &mut SurfaceHierarchy, behavior: PanelBehavior) {
        self.metadata.panel_behavior = behavior;
        self.apply_metadata(t);
    }
    pub fn set_output(&mut self, t: &mut SurfaceHierarchy, name: String) {
        self.metadata.output_name = name;
        self.apply_metadata(t);
    }
    pub fn set_parent_window(&mut self, t: &mut SurfaceHierarchy, id: u64) {
        self.metadata.parent_window = id;
        self.apply_metadata(t);
    }
    pub fn set_protected_from_control(&mut self, t: &mut SurfaceHierarchy, protected: bool) {
        self.metadata.protected_from_control = protected;
        self.apply_metadata(t);
    }
    pub fn set_edge_reach(&mut self, t: &mut SurfaceHierarchy, reach: i32) {
        self.metadata.edge_reach = reach;
        self.apply_metadata(t);
    }
    pub fn set_position(&mut self, t: &mut SurfaceHierarchy, position: Point) {
        self.metadata.position = position;
        self.metadata.has_position = true;
        self.apply_metadata(t);
    }
    pub fn set_size(&mut self, t: &mut SurfaceHierarchy, size: Size) {
        if self.size == size {
            return;
        }
        self.size = size;
        if self.dialog {
            self.update_size_limits();
        }
        if self.shown {
            self.commit(t);
        }
    }
    pub fn set_geometry(&mut self, t: &mut SurfaceHierarchy, geometry: Rect) {
        self.set_position(t, geometry.top_left());
        self.set_size(t, geometry.size());
    }
    fn update_size_limits(&self) {
        let limit = if self.dialog {
            self.size
        } else {
            Size::default()
        };
        self.role.set_minimum_size(limit);
        self.role.set_maximum_size(limit);
    }
    pub fn set_dialog(&mut self, t: &mut SurfaceHierarchy, dialog: bool) {
        if self.dialog == dialog {
            return;
        }
        self.dialog = dialog;
        t.set_skip_taskbar(self.surface, dialog);
        self.update_size_limits();
        if self.shown {
            self.commit(t);
        }
    }
    pub fn set_under_parent(&mut self, t: &mut SurfaceHierarchy, under: bool) {
        self.under_parent = under;
        if let Some(w) = self.window() {
            w.set_under_panel(t, under);
        }
    }
    pub fn set_exclusive_zone(
        &self,
        t: &mut SurfaceHierarchy,
        edge: ScreenEdge,
        thickness: i32,
        yields: bool,
    ) {
        self.manager.set_exclusive_zone(
            t,
            self.zone_token,
            edge,
            thickness,
            &self.metadata.output_name,
            yields,
        );
    }
    pub fn clear_exclusive_zone(&self, t: &mut SurfaceHierarchy) {
        self.manager.clear_exclusive_zone(t, self.zone_token);
    }
    pub fn set_input_region(&self, t: &mut SurfaceHierarchy, region: Option<&Region>) {
        if let Some(surface) = t.surface_mut(self.surface) {
            if let Some(region) = region {
                surface.set_input_region(region);
            } else {
                surface.reset_input_region();
            }
        }
        if self.shown {
            self.commit(t);
        }
    }
    pub fn set_background_blur(
        &self,
        t: &mut SurfaceHierarchy,
        rect: Rect,
        radius: i32,
        glass: GlassParams,
        shape: Path,
    ) {
        if let Some(surface) = t.surface_mut(self.surface) {
            surface.set_background_blur(rect, radius);
            surface.set_glass(glass);
            surface.set_background_blur_shape(shape);
        }
        if self.shown {
            self.commit(t);
        }
    }
    pub fn set_close_callback(&self, f: Option<Rc<dyn Fn()>>) {
        self.role.set_close_callback(f);
    }
    /// Called with the actual buffer from the ShellWindow frame path.
    pub fn set_buffer(
        &mut self,
        t: &mut SurfaceHierarchy,
        buffer: Rc<dyn SurfaceBuffer>,
        damage: &Region,
    ) {
        self.buffer = Some(buffer.clone());
        if self.shown && !self.size.is_empty() {
            if let Some(surface) = t.surface_mut(self.surface) {
                surface.attach(Some(&buffer), Point::default());
                for rect in damage {
                    surface.damage_buffer(*rect);
                }
                surface.set_viewport(Some(self.size));
            }
            t.commit(self.surface);
            self.observe_window(t);
        }
    }
    pub fn show(&mut self, t: &mut SurfaceHierarchy) {
        if self.shown || self.size.is_empty() {
            return;
        }
        self.shown = true;
        self.commit(t);
    }
    pub fn hide(&mut self, t: &mut SurfaceHierarchy) {
        if !self.shown {
            return;
        }
        self.shown = false;
        if let Some(surface) = t.surface_mut(self.surface) {
            surface.attach(None, Point::default());
        }
        t.commit(self.surface);
        self.observe_window(t);
    }
    fn commit(&self, t: &mut SurfaceHierarchy) {
        if self.size.is_empty() {
            return;
        }
        let Some(buffer) = &self.buffer else {
            return;
        };
        if let Some(surface) = t.surface_mut(self.surface) {
            if surface.buffer().is_none() {
                surface.attach(Some(buffer), Point::default());
            }
            surface.set_viewport(Some(self.size));
        }
        t.commit(self.surface);
        self.observe_window(t);
    }
    fn observe_window(&self, t: &mut SurfaceHierarchy) {
        if let Some(w) = self.window() {
            w.set_under_panel(t, self.under_parent);
        }
    }
}
impl Drop for ShellWindowSurface {
    fn drop(&mut self) {
        let manager = self.manager.clone();
        let surface = self.surface;
        let token = self.zone_token;
        let role = self.role.clone();
        self.dispatcher.mutate_when_idle(move |t| {
            manager.clear_exclusive_zone(t, token);
            manager.clear_shell_metadata(t, surface);
            role.shutdown(t);
            t.destroy_surface(surface);
        });
    }
}
