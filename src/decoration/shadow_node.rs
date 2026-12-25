// Copyright 2012 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/compositor_extra/shadow.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original ShadowNode and actual WM WindowShadow provider.
use super::{
    decoration_theme::Theme,
    raster::Corners,
    shadow::{ShadowGeometry, paint_shadow},
};
use crate::{
    render::renderer::Renderer,
    scene::{
        node::{Content, Node, NodeView},
        node_behavior::NodeBehavior,
    },
    wm::shadow_types::ShadowElevation,
};
use lawn_toolkit::{
    base::geometry::{Insets, Point, PointF, Rect},
    ui::path::Path,
};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};
#[derive(Clone)]
struct ShadowState {
    content: Rect,
    corners: Corners,
    radius: i32,
    silhouette: Path,
    surface_origin: Point,
    opacity: f32,
    requested: ShadowElevation,
    elevation: ShadowElevation,
    margins: Insets,
}
impl Default for ShadowState {
    fn default() -> Self {
        Self {
            content: Rect::default(),
            corners: Corners::all(),
            radius: 0,
            silhouette: Path::new(),
            surface_origin: Point::default(),
            opacity: 1.,
            requested: ShadowElevation::None,
            elevation: ShadowElevation::None,
            margins: Insets::default(),
        }
    }
}
pub struct ShadowNode {
    theme: Weak<Theme>,
    state: RefCell<ShadowState>,
}
impl ShadowNode {
    pub fn create(theme: &Rc<Theme>) -> Node {
        Node::with_behavior(
            "shadow",
            Rc::new(Self {
                theme: Rc::downgrade(theme),
                state: RefCell::default(),
            }),
        )
    }
    pub fn update(
        node: &NodeView,
        content: Rect,
        elevation: ShadowElevation,
        corners: Corners,
        radius: i32,
        silhouette: Path,
    ) -> bool {
        let Some(shadow) = node.behavior::<Self>() else {
            return false;
        };
        let mut state = shadow.state.borrow_mut();
        if state.content == content
            && state.requested == elevation
            && state.corners == corners
            && state.radius == radius
            && state.silhouette == silhouette
        {
            return false;
        }
        let Some(theme) = shadow.theme.upgrade() else {
            return false;
        };
        let geometry = ShadowGeometry::new(
            content.size(),
            radius,
            theme.metrics().shadow_for(elevation),
            1,
            corners,
            silhouette.clone(),
        );
        let visible = elevation != ShadowElevation::None && !geometry.paint_bounds().is_empty();
        state.content = content;
        state.corners = corners;
        state.radius = radius;
        state.silhouette = silhouette;
        state.requested = elevation;
        state.elevation = if visible {
            elevation
        } else {
            ShadowElevation::None
        };
        state.margins = if visible {
            geometry.margins()
        } else {
            Insets::default()
        };
        let bounds = content.margins_added(state.margins);
        drop(state);
        if !visible {
            node.set_visible(false);
        }
        node.set_geometry(bounds);
        if visible {
            node.set_visible(true);
        }
        node.notify_changed();
        true
    }
    pub fn set_surface_origin(node: &NodeView, origin: Point) {
        if let Some(shadow) = node.behavior::<Self>() {
            let mut state = shadow.state.borrow_mut();
            if origin == state.surface_origin {
                return;
            }
            state.surface_origin = origin;
            drop(state);
            node.notify_changed();
        }
    }
    pub fn set_opacity(node: &NodeView, opacity: f32) {
        if let Some(shadow) = node.behavior::<Self>() {
            let mut state = shadow.state.borrow_mut();
            if opacity == state.opacity {
                return;
            }
            state.opacity = opacity;
            drop(state);
            node.notify_changed();
        }
    }
    pub fn elevation(&self) -> ShadowElevation {
        self.state.borrow().elevation
    }
    pub fn corners(&self) -> Corners {
        self.state.borrow().corners
    }
    pub fn radius(&self) -> i32 {
        self.state.borrow().radius
    }
    pub fn silhouette(&self) -> Path {
        self.state.borrow().silhouette.clone()
    }
    pub fn margins(&self) -> Insets {
        self.state.borrow().margins
    }
    pub fn opacity(&self) -> f32 {
        self.state.borrow().opacity
    }
}
impl NodeBehavior for ShadowNode {
    fn sparse_repaint_safe(&self) -> bool {
        true
    }
    fn content(&self) -> Content {
        if self.elevation() == ShadowElevation::None {
            Content::None
        } else {
            Content::Translucent
        }
    }
    fn paint(&self, _: &NodeView, renderer: &mut dyn Renderer, bounds: Rect) {
        let state = self.state.borrow().clone();
        if state.elevation == ShadowElevation::None || state.content.is_empty() {
            return;
        }
        let Some(theme) = self.theme.upgrade() else {
            return;
        };
        let geometry = ShadowGeometry::new(
            state.content.size(),
            state.radius,
            theme.metrics().shadow_for(state.elevation),
            renderer.state().raster_scale().ceil() as i32,
            state.corners,
            state.silhouette,
        );
        let point = bounds.top_left() + state.surface_origin;
        let surface = PointF::new(point.x as f64, point.y as f64);
        let snap = renderer.state().pixel_aligned(surface) - surface;
        paint_shadow(
            renderer,
            &geometry,
            bounds.top_left() + Point::new(state.margins.left, state.margins.top),
            state.opacity,
            snap,
        );
    }
}

// Source decoration::Shadow and ShadowProvider: each shadow is an actual
// child of its owning Window node, not a second renderer.
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    decoration::window_visual_style::WindowVisualStyle,
    scene::{node::NodeRef, window_visual_node::WindowVisualMode},
    wm::{
        types::{InsetsExt, WindowRole},
        window::Window,
        window_shadow::{ShadowProvider as WmShadowProvider, WindowShadow},
        window_visual_controller::WindowVisualController,
    },
};
use lawn_toolkit::base::geometry::{RectF, round_to_int};
use std::cell::Cell;
pub struct Shadow {
    window: Weak<Window>,
    theme: Rc<Theme>,
    node: RefCell<Option<NodeRef>>,
    content_bounds: Cell<Rect>,
    elevation: Cell<ShadowElevation>,
}
impl Shadow {
    pub fn new(t: &SurfaceHierarchy, w: &Rc<Window>, theme: &Rc<Theme>) -> Rc<Self> {
        let node = w.node().and_then(|parent| {
            parent
                .with(|p| p.add_child(ShadowNode::create(theme)).ok())
                .flatten()
        });
        let shadow = Rc::new(Self {
            window: w.reference(),
            theme: theme.clone(),
            node: RefCell::new(node),
            content_bounds: Cell::new(w.bounds()),
            elevation: Cell::new(ShadowElevation::None),
        });
        shadow.update_node(t);
        shadow
    }
    pub fn node(&self) -> Option<NodeRef> {
        self.node.borrow().clone().filter(NodeRef::is_alive)
    }
    fn update_node(&self, t: &SurfaceHierarchy) {
        let (Some(reference), Some(w)) = (self.node(), self.window.upgrade()) else {
            return;
        };
        reference.with(|node| {
            let mut content = w.presented_bounds(t);
            let elevation = self.elevation.get();
            ShadowNode::set_surface_origin(node, w.frame_insets().top_left() + w.surface_origin());
            if let Some(surface) = w
                .root_surface()
                .and_then(|id| t.surface(id))
                .filter(|_| w.role() == WindowRole::Dock)
            {
                let glass = surface.background_blur_rect();
                let mut corners = Corners::all();
                if !glass.is_empty() {
                    let left = glass.left() >= content.left();
                    let right = glass.right() <= content.right();
                    let top = glass.top() >= content.top();
                    let bottom = glass.bottom() <= content.bottom();
                    corners = Corners {
                        top_left: left && top,
                        top_right: right && top,
                        bottom_left: left && bottom,
                        bottom_right: right && bottom,
                    };
                    content = content.intersected(glass);
                }
                ShadowNode::update(
                    node,
                    content,
                    elevation,
                    corners,
                    surface.background_blur_radius(),
                    Path::new(),
                );
                return;
            }
            let visual = WindowVisualController::evaluate(&w, t, &self.theme.visual_style());
            if !visual.outline_path.is_empty() {
                let bounds = visual.outline_path.bounding_rect();
                content =
                    RectF::new(bounds.x, bounds.y, bounds.width, bounds.height).to_enclosing_rect();
                ShadowNode::update(
                    node,
                    content,
                    elevation,
                    Corners::all(),
                    0,
                    visual
                        .outline_path
                        .translated(-f64::from(content.x()), -f64::from(content.y())),
                );
                return;
            }
            if !visual.outline_shape.bounds.is_empty() {
                content = visual.outline_shape.bounds.to_enclosing_rect();
                ShadowNode::update(
                    node,
                    content,
                    elevation,
                    Corners::all(),
                    round_to_int(visual.outline_shape.radius),
                    Path::new(),
                );
                return;
            }
            content = visual.shape.bounds.to_enclosing_rect();
            let radius = if let Some(surface) = w
                .root_surface()
                .and_then(|id| t.surface(id))
                .filter(|_| w.is_popup())
            {
                surface.background_blur_radius()
            } else if visual.mode == WindowVisualMode::PreserveClient {
                WindowVisualStyle::radius_for(content.size())
            } else {
                visual.shape.radius as i32
            };
            ShadowNode::update(
                node,
                content,
                elevation,
                Corners::all(),
                radius,
                Path::new(),
            );
        });
    }
}
impl WindowShadow for Shadow {
    fn set_elevation(&self, t: &SurfaceHierarchy, elevation: ShadowElevation) {
        self.elevation.set(elevation);
        self.update_node(t);
    }
    fn elevation(&self) -> ShadowElevation {
        self.elevation.get()
    }
    fn set_opacity(&self, opacity: f32) {
        if let Some(node) = self.node() {
            node.with(|n| ShadowNode::set_opacity(n, opacity));
        }
    }
    fn opacity(&self) -> f32 {
        self.node()
            .and_then(|n| {
                n.with(|n| n.behavior::<ShadowNode>().map(|s| s.opacity()))
                    .flatten()
            })
            .unwrap_or(1.)
    }
    fn set_content_bounds(&self, t: &SurfaceHierarchy, bounds: Rect) {
        self.content_bounds.set(bounds);
        self.update_node(t);
    }
    fn content_bounds(&self) -> Rect {
        self.content_bounds.get()
    }
    fn shadow_bounds(&self) -> Rect {
        self.node()
            .and_then(|n| {
                n.with(|n| {
                    if n.is_visible() {
                        let origin = self.content_bounds.get().top_left();
                        n.geometry().translated(origin.x, origin.y)
                    } else {
                        Rect::default()
                    }
                })
            })
            .unwrap_or_default()
    }
    fn stack_at_bottom(&self) {
        if let Some(n) = self.node() {
            if let Some(parent) = n.with(NodeView::parent).flatten() {
                parent.with(|p| p.lower(&n));
            }
        }
    }
    fn detach(&self) {
        let node = self.node.borrow_mut().take();
        if let Some(n) = node {
            if let Some(parent) = n.with(NodeView::parent).flatten() {
                parent.with(|p| p.remove_child(&n));
            }
        }
    }
}
impl Drop for Shadow {
    fn drop(&mut self) {
        self.detach();
    }
}
pub struct ShadowProvider {
    theme: Rc<Theme>,
}
impl ShadowProvider {
    pub fn new(theme: &Rc<Theme>) -> Rc<Self> {
        Rc::new(Self {
            theme: theme.clone(),
        })
    }
}
impl WmShadowProvider for ShadowProvider {
    fn create_shadow(&self, t: &SurfaceHierarchy, w: &Rc<Window>) -> Option<Rc<dyn WindowShadow>> {
        Some(Shadow::new(t, w, &self.theme))
    }
}
