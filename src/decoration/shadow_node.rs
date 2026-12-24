// Copyright 2012 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/compositor_extra/shadow.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original ShadowNode. The WM WindowShadow provider is integrated with the
//! Window and WindowVisualController modules when those are ported.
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
