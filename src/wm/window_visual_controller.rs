// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    types::{InsetsExt, WindowRole, WindowStateType},
    window::{Window, WindowObserverId},
    window_modality_controller::modal_transient,
    window_observer::WindowObserver,
};
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    decoration::window_visual_style::WindowVisualStyle,
    render::{renderer::Color, rounded_shape::RoundedShape},
    scene::{
        node::NodeRef,
        window_visual_node::{WindowVisualMode, WindowVisualNode, WindowVisualState},
    },
};
use lawn_toolkit::{
    base::geometry::{Rect, RectF},
    ui::path::Path,
};
use std::{
    cell::Cell,
    rc::{Rc, Weak},
};

fn path_bounds(path: &Path) -> RectF {
    let r = path.bounding_rect();
    RectF::new(r.x, r.y, r.width, r.height)
}
fn shell_outline(
    state: &mut WindowVisualState,
    window: &Window,
    tree: &SurfaceHierarchy,
    style: &WindowVisualStyle,
) {
    if window
        .root_surface()
        .and_then(|id| tree.surface(id))
        .is_some_and(|s| s.glass().enabled && s.glass().rim > 0.)
    {
        let transparent = Color {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 0.,
        };
        state.outline_color = transparent;
        state.highlight_color = transparent;
        return;
    }
    let dock = window.role() == WindowRole::Dock;
    state.outline_color = if dock {
        style.dock_outline
    } else {
        style.shell_outline
    };
    state.highlight_color = if dock {
        style.dock_highlight
    } else {
        style.highlight
    };
}
pub struct WindowVisualController {
    window: Weak<Window>,
    node: Option<NodeRef>,
    observer: Cell<Option<WindowObserverId>>,
}
impl WindowVisualController {
    pub fn evaluate(
        window: &Window,
        tree: &SurfaceHierarchy,
        style: &WindowVisualStyle,
    ) -> WindowVisualState {
        let mut state = WindowVisualState::default();
        state.shape.bounds = RectF::from(window.presented_bounds(tree));
        state.surface_origin = window.frame_insets().top_left() + window.surface_origin();
        let root = window.root_surface().and_then(|id| tree.surface(id));
        if window.is_popup() || !matches!(window.role(), WindowRole::Normal | WindowRole::Sheet) {
            if !window.is_popup() && window.role() == WindowRole::Panel {
                return state;
            }
            if root
                .is_some_and(|s| !s.background_blur_items().is_empty() && s.body_shape().is_empty())
            {
                return state;
            }
            let origin = state.surface_origin;
            let path = root
                .filter(|s| !s.background_blur_is_region())
                .map(|s| s.background_blur_shape())
                .unwrap_or_default();
            if !path.is_empty() {
                state.outline_path = path.translated(f64::from(origin.x), f64::from(origin.y));
                state.outline_shape = RoundedShape {
                    bounds: path_bounds(&state.outline_path),
                    ..Default::default()
                };
                state.draw_outline = true;
                state.outline_width_px = style.outline_width_px;
                shell_outline(&mut state, window, tree, style);
                return state;
            }
            if let Some(surface) = root.filter(|s| !s.body_shape().is_empty()) {
                state.outline_path = surface
                    .body_shape()
                    .translated(f64::from(origin.x), f64::from(origin.y));
                state.outline_shape = RoundedShape {
                    bounds: path_bounds(&state.outline_path),
                    ..Default::default()
                };
                return state;
            }
            let content = root
                .map(|s| Rect::from(s.content_size()))
                .unwrap_or_default();
            let body = root.map(|s| s.background_blur_rect()).unwrap_or_default();
            let radius = root.map(|s| s.background_blur_radius()).unwrap_or(0);
            if !body.intersected(content).is_empty() && radius > 0 {
                let radius = (f64::from(radius))
                    .min(f64::from(body.width()) / 2.)
                    .min(f64::from(body.height()) / 2.);
                state.outline_shape = RoundedShape {
                    bounds: RectF::from(body.translated(origin.x, origin.y)),
                    radius,
                    ..Default::default()
                };
                if !content.contains_rect(body) {
                    state.outline_clip = RectF::from(content.translated(origin.x, origin.y));
                }
                state.draw_outline = true;
                state.outline_width_px = style.outline_width_px;
                shell_outline(&mut state, window, tree, style);
            }
            return state;
        }
        if !window.is_decorated() {
            if let Some(root) = root.filter(|s| !s.body_shape().is_empty()) {
                let origin = state.surface_origin;
                state.outline_path = root
                    .body_shape()
                    .translated(f64::from(origin.x), f64::from(origin.y));
                state.outline_shape = RoundedShape {
                    bounds: path_bounds(&state.outline_path),
                    ..Default::default()
                };
                return state;
            }
        }
        state.mode = if window.is_decorated() {
            WindowVisualMode::ServerFrame
        } else {
            WindowVisualMode::ServerExterior
        };
        let exterior = window.client_exterior_insets();
        state.shape.bounds = state.shape.bounds.adjusted(
            f64::from(exterior.left),
            f64::from(exterior.top),
            -f64::from(exterior.right),
            -f64::from(exterior.bottom),
        );
        state.clip_content = !exterior.is_null();
        if window.state_type().is_rounded() {
            state.shape.radius = f64::from(WindowVisualStyle::radius_for(
                state.shape.bounds.size().to_size(),
            ));
            state.clip_content = true;
            state.draw_outline = true;
            state.outline_width_px = style.outline_width_px;
        }
        state.outline_color = if window.is_active() {
            style.active_outline
        } else {
            style.inactive_outline
        };
        state.highlight_color = style.highlight;
        if modal_transient(window).is_some() || !window.is_responsive() {
            state.dim_opacity = style.dim_opacity;
        }
        state
    }
    pub fn new(window: &Rc<Window>, tree: &mut SurfaceHierarchy) -> Rc<Self> {
        let node = window.node().and_then(|n| {
            n.with(|n| n.add_child(WindowVisualNode::create()))
                .and_then(Result::ok)
        });
        let this = Rc::new(Self {
            window: Rc::downgrade(window),
            node,
            observer: Cell::new(None),
        });
        let observer: Rc<dyn WindowObserver> = this.clone();
        this.observer.set(Some(window.add_observer(&observer)));
        this.update(tree);
        this
    }
    pub fn node(&self) -> Option<NodeRef> {
        self.node.clone().filter(NodeRef::is_alive)
    }
    pub fn detach(&self, window: &Window) {
        if let Some(id) = self.observer.take() {
            window.remove_observer(id);
        }
    }
    pub fn update(&self, tree: &SurfaceHierarchy) {
        if let (Some(window), Some(node)) = (self.window.upgrade(), self.node()) {
            let style = window.host().map(|h| h.visual_style()).unwrap_or_default();
            let state = Self::evaluate(&window, tree, &style);
            node.with(|n| WindowVisualNode::set_state(n, state));
        }
    }
    fn refresh(window: Option<&Window>, tree: &SurfaceHierarchy) {
        if let Some(window) = window {
            window.refresh_visual(tree);
        }
    }
}
impl WindowObserver for WindowVisualController {
    fn on_window_bounds_changed(&self, t: &mut SurfaceHierarchy, _: &Window, _: Rect) {
        self.update(t);
    }
    fn on_window_content_changed(&self, t: &mut SurfaceHierarchy, _: &Window) {
        self.update(t);
    }
    fn on_window_frame_changed(&self, t: &mut SurfaceHierarchy, _: &Window) {
        self.update(t);
    }
    fn on_window_client_decoration_changed(&self, t: &mut SurfaceHierarchy, _: &Window) {
        self.update(t);
    }
    fn on_window_state_type_changed(
        &self,
        t: &mut SurfaceHierarchy,
        _: &Window,
        _: WindowStateType,
    ) {
        self.update(t);
    }
    fn on_window_activation_changed(&self, t: &mut SurfaceHierarchy, _: &Window, _: bool) {
        self.update(t);
    }
    fn on_window_responsive_changed(&self, t: &mut SurfaceHierarchy, _: &Window) {
        self.update(t);
    }
    fn on_window_visibility_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: bool) {
        Self::refresh(w.transient_parent().as_deref(), t);
    }
    fn on_window_modal_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        Self::refresh(w.transient_parent().as_deref(), t);
    }
    fn on_window_transient_parent_changed(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        old: Option<&Window>,
    ) {
        Self::refresh(old, t);
        Self::refresh(w.transient_parent().as_deref(), t);
    }
}
