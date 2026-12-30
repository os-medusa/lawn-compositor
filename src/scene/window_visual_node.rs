// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original presented window clip, modal dim and exterior hairline.
use super::{
    node::{Node, NodeView},
    node_behavior::NodeBehavior,
};
use crate::render::{
    renderer::{Color, Renderer, cached_texture_set},
    rounded_shape::RoundedShape,
    shape_mask::{ShapeRaster, rasterize_shape_outline, shape_key},
    texture::{PixelFormat, labelled},
};
use lawn_toolkit::{
    base::{
        geometry::{Point, PointF, Rect, RectF},
        transform::AffineTransform,
    },
    ui::path::Path,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
const DIM_DURATION_MS: f64 = 200.;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowVisualMode {
    ServerFrame,
    ServerExterior,
    #[default]
    PreserveClient,
}
#[derive(Clone, Debug, PartialEq)]
pub struct WindowVisualState {
    pub mode: WindowVisualMode,
    pub shape: RoundedShape,
    pub outline_shape: RoundedShape,
    pub outline_path: Path,
    pub outline_clip: RectF,
    pub surface_origin: Point,
    pub outline_color: Color,
    pub highlight_color: Color,
    pub outline_width_px: f64,
    pub dim_opacity: f32,
    pub clip_content: bool,
    pub draw_outline: bool,
}
impl Default for WindowVisualState {
    fn default() -> Self {
        Self {
            mode: WindowVisualMode::default(),
            shape: RoundedShape::default(),
            outline_shape: RoundedShape::default(),
            outline_path: Path::new(),
            outline_clip: RectF::default(),
            surface_origin: Point::default(),
            outline_color: Color::default(),
            highlight_color: Color {
                r: 0.,
                g: 0.,
                b: 0.,
                a: 0.,
            },
            outline_width_px: 0.,
            dim_opacity: 0.,
            clip_content: false,
            draw_outline: false,
        }
    }
}
impl WindowVisualState {
    pub fn outlined(&self) -> RoundedShape {
        if self.outline_shape.bounds.is_empty() {
            self.shape
        } else {
            self.outline_shape
        }
    }
}
pub fn paint_window_outline(
    renderer: &mut dyn Renderer,
    shape: RoundedShape,
    state: &WindowVisualState,
    opacity: f32,
) {
    let stroke = state.outline_width_px / renderer.state().raster_scale();
    let inner = RoundedShape {
        bounds: renderer.state().pixels_inside(shape.bounds),
        ..shape
    };
    let mut outer = inner;
    outer.bounds = outer.bounds.adjusted(-stroke, -stroke, stroke, stroke);
    if shape.radius > 0. {
        outer.radius += stroke / shape.radius_scale.width.max(shape.radius_scale.height);
    }
    if !renderer.draws_into(outer.bounds.to_enclosing_rect().adjusted(-1, -1, 1, 1)) {
        return;
    }
    let outline = Color {
        a: state.outline_color.a * opacity,
        ..state.outline_color
    };
    renderer.draw_rounded_outline(outer, outline, state.outline_width_px);
    if state.highlight_color.a <= 0. {
        return;
    }
    let highlight = Color {
        a: state.highlight_color.a * opacity,
        ..state.highlight_color
    };
    renderer.draw_rounded_outline(inner, highlight, state.outline_width_px);
}
pub fn paint_shape_outline(
    renderer: &mut dyn Renderer,
    state: &WindowVisualState,
    transform: &AffineTransform,
    opacity: f32,
) {
    let bounds: RectF = state.outline_path.bounding_rect().into();
    let raster = ShapeRaster::covering(
        bounds,
        renderer.state().raster_scale(),
        state.outline_width_px.ceil() as i32 + 1,
    );
    let color = |c: Color| format!(":{},{},{},{}", c.r, c.g, c.b, c.a);
    let key = format!(
        "shape-outline:{}{}{}{}{}",
        shape_key(&state.outline_path),
        raster.key(),
        color(state.outline_color),
        color(state.highlight_color),
        state.outline_width_px
    );
    let textures = cached_texture_set(renderer, key, |r| {
        let image = rasterize_shape_outline(
            &state.outline_path,
            &raster,
            state.outline_width_px,
            state.outline_color,
            state.highlight_color,
        );
        vec![labelled(
            r.create_owned_texture(
                image.size(),
                image.bits(),
                image.stride() as i32,
                PixelFormat::Rgba8888,
            ),
            "window outline",
        )]
    });
    let target = transform.map_rect_f(raster.target());
    if let Some(texture) = textures.first().and_then(|t| t.as_ref()) {
        if renderer.draws_into(target.to_enclosing_rect()) {
            renderer.draw_texture_f(texture.as_ref(), target, opacity);
        }
    }
}
pub fn client_body_snap(
    renderer: &dyn Renderer,
    state: &WindowVisualState,
    position: PointF,
) -> PointF {
    let surface =
        position + PointF::new(state.surface_origin.x as f64, state.surface_origin.y as f64);
    renderer.state().pixel_aligned(surface) - surface
}
pub struct WindowVisualNode {
    state: RefCell<WindowVisualState>,
    dim_from: Cell<f32>,
    dim_presented: Cell<f32>,
    dim_presented_at: Cell<f64>,
    dim_started: Cell<f64>,
    dim_fading: Cell<bool>,
}
impl WindowVisualNode {
    pub fn create() -> Node {
        Node::with_behavior(
            "window-visual",
            Rc::new(Self {
                state: RefCell::default(),
                dim_from: Cell::new(0.),
                dim_presented: Cell::new(0.),
                dim_presented_at: Cell::new(-1.),
                dim_started: Cell::new(-1.),
                dim_fading: Cell::new(false),
            }),
        )
    }
    pub fn set_state(node: &NodeView, state: WindowVisualState) -> bool {
        let Some(visual) = node.behavior::<Self>() else {
            return false;
        };
        if *visual.state.borrow() == state {
            return false;
        }
        if state.dim_opacity != visual.state.borrow().dim_opacity {
            visual.dim_from.set(visual.dim_presented.get());
            visual.dim_started.set(-1.);
            visual.dim_fading.set(true);
        }
        let bounds = state.shape.bounds.to_enclosing_rect();
        *visual.state.borrow_mut() = state;
        node.set_geometry(bounds);
        // Shape coordinates are relative to the window root, not this node.
        node.set_position(Point::default());
        node.notify_changed();
        true
    }
    pub fn state(&self) -> WindowVisualState {
        self.state.borrow().clone()
    }
    pub(super) fn dim_is_animating(&self) -> bool {
        self.dim_fading.get()
    }

    /// Evaluating an opacity does not establish the fade's start, replace
    /// the latest normal output sample, or consume its terminal state.
    fn sample_dim(&self, time: f64, target: f32) -> (f32, bool) {
        if !self.dim_fading.get() {
            return (self.dim_presented.get(), true);
        }
        if time < 0. {
            return (target, true);
        }
        let from = self.dim_from.get();
        let start = self.dim_started.get();
        if start < 0. {
            return (from, false);
        }
        let progress = ((time - start) / DIM_DURATION_MS).clamp(0., 1.);
        (from + (target - from) * progress as f32, progress >= 1.)
    }

    fn presented_dim(
        &self,
        node: &NodeView,
        renderer: &dyn Renderer,
        state: &WindowVisualState,
    ) -> f32 {
        let time = renderer.state().frame_time;
        if renderer.state().capturing {
            return self.sample_dim(time, state.dim_opacity).0;
        }
        if !self.dim_fading.get() {
            if time > self.dim_presented_at.get() {
                self.dim_presented_at.set(time);
            }
            return self.dim_presented.get();
        }
        if time < 0. {
            self.dim_fading.set(false);
            self.dim_presented.set(state.dim_opacity);
            return state.dim_opacity;
        }
        if self.dim_started.get() < 0. {
            // The next target starts from the latest shared sample, not from
            // an older slot of a delayed output.
            if time < self.dim_presented_at.get() {
                node.notify_changed();
                return self.dim_from.get();
            }
            self.dim_started.set(time);
        }
        let (dim, terminal) = self.sample_dim(time, state.dim_opacity);
        // Each output paints its own sample, but retargeting must use the
        // newest progress even if an older slot is drawn afterwards.
        if time >= self.dim_presented_at.get() {
            self.dim_presented_at.set(time);
            self.dim_presented.set(dim);
        }
        if terminal {
            self.dim_fading.set(false);
        } else {
            node.notify_changed();
        }
        dim
    }
}
impl NodeBehavior for WindowVisualNode {
    fn sparse_repaint_safe(&self) -> bool {
        true
    }
    fn absolute_paint_bounds(&self, node: &NodeView) -> Rect {
        let state = self.state.borrow();
        let mut bounds = state.shape.bounds;
        if state.draw_outline {
            bounds = bounds.united(state.outlined().bounds.adjusted(-1., -1., 1., 1.));
        }
        let pos = node.absolute_position();
        bounds
            .translated(pos.x as f64, pos.y as f64)
            .to_enclosing_rect()
    }
    fn requires_full_repaint(&self) -> bool {
        false
    }
    fn paints_subtree(&self) -> bool {
        let s = self.state.borrow();
        s.clip_content || s.draw_outline || s.dim_opacity > 0. || self.dim_fading.get()
    }
    fn render(&self, node: &NodeView, renderer: &mut dyn Renderer) {
        if !node.is_visible() {
            return;
        }
        let state = self.state();
        let p = node.absolute_position();
        let position = PointF::new(p.x as f64, p.y as f64);
        let placed = position + client_body_snap(renderer, &state, position);
        let mut shape = state.shape;
        shape.bounds = renderer
            .state()
            .pixels_inside(shape.bounds.translated(placed.x, placed.y));
        let corners = renderer.state_mut().window_corners.take();
        if let Some(corners) = corners {
            shape.radius = corners.radius;
            shape.radius_scale = corners.radius_scale;
        }
        let clip = state.clip_content || corners.is_some();
        if clip {
            renderer.push_rounded_clip(shape);
        }
        node.render_subtree(renderer);
        let dim = self.presented_dim(node, renderer, &state);
        if dim > 0. && renderer.draws_into(shape.bounds.to_enclosing_rect()) {
            renderer.fill_rect_f(
                shape.bounds,
                Color {
                    r: 0.,
                    g: 0.,
                    b: 0.,
                    a: dim,
                },
            );
        }
        if clip {
            renderer.pop_rounded_clip();
        }
        if state.draw_outline && !renderer.state().suppress_window_outlines {
            if !state.outline_path.is_empty() {
                let mut state = state;
                state.outline_path.translate(placed.x, placed.y);
                paint_shape_outline(renderer, &state, &AffineTransform::default(), 1.);
            } else {
                let mut outline = state.outlined();
                outline.bounds = outline.bounds.translated(placed.x, placed.y);
                let cut = !state.outline_clip.is_empty();
                if cut {
                    renderer.push_rounded_clip(RoundedShape {
                        bounds: state.outline_clip.translated(placed.x, placed.y),
                        ..Default::default()
                    });
                }
                paint_window_outline(renderer, outline, &state, 1.);
                if cut {
                    renderer.pop_rounded_clip();
                }
            }
        }
    }
}
