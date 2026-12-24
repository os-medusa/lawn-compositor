// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    motion::{cubic_bezier, duration_scale},
    node::{Content, Node, NodeView},
    node_behavior::NodeBehavior,
};
use crate::render::{
    output_scheduler::monotonic_now,
    renderer::{Color, Renderer},
    rounded_shape::RoundedShape,
};
use lawn_toolkit::base::geometry::{PointF, Rect, RectF};
use std::{cell::Cell, rc::Rc};
const START_SCALE: f64 = 0.75;
pub struct SnapPreviewNode {
    now: Box<dyn Fn() -> f64>,
    started: Cell<f64>,
    fill: Cell<Color>,
    outline: Cell<Color>,
    highlight: Cell<Color>,
}
impl SnapPreviewNode {
    pub const INSET: i32 = 8;
    pub const RADIUS: f64 = 12.;
    pub const SIZE_DURATION_MS: f64 = 150.;
    pub const OPACITY_DURATION_MS: f64 = 50.;
    pub fn create(clock: Option<Box<dyn Fn() -> f64>>) -> Node {
        Node::with_behavior(
            "snap-preview",
            Rc::new(Self {
                now: clock.unwrap_or_else(|| Box::new(|| monotonic_now() as f64 / 1e6)),
                started: Cell::new(-1.),
                fill: Cell::new(Color {
                    r: 0.2,
                    g: 0.52,
                    b: 1.,
                    a: 0.25,
                }),
                outline: Cell::new(Color {
                    r: 0.,
                    g: 0.,
                    b: 0.,
                    a: 0.08,
                }),
                highlight: Cell::new(Color {
                    r: 1.,
                    g: 1.,
                    b: 1.,
                    a: 0.16,
                }),
            }),
        )
    }
    pub fn show(node: &NodeView, window_bounds: Rect) {
        if let Some(preview) = node.behavior::<Self>() {
            let target =
                window_bounds.adjusted(Self::INSET, Self::INSET, -Self::INSET, -Self::INSET);
            if target == node.geometry() {
                return;
            }
            preview.started.set(-1.);
            node.set_geometry(target);
            node.notify_changed();
        }
    }
    pub fn set_colors(node: &NodeView, fill: Color, outline: Color, highlight: Color) {
        if let Some(preview) = node.behavior::<Self>() {
            preview.fill.set(fill);
            preview.outline.set(outline);
            preview.highlight.set(highlight);
            node.notify_changed();
        }
    }
    pub fn entrance_bounds(target: RectF, elapsed_ms: f64) -> RectF {
        let duration = Self::SIZE_DURATION_MS * duration_scale();
        let t = cubic_bezier(0.2, 0., 0., 1., elapsed_ms / duration);
        let scale = START_SCALE + (1. - START_SCALE) * t;
        let width = target.width() * scale;
        let height = target.height() * scale;
        RectF::new(
            target.center().x - width / 2.,
            target.center().y - height / 2.,
            width,
            height,
        )
    }
    pub fn entrance_opacity(elapsed_ms: f64) -> f32 {
        (elapsed_ms / (Self::OPACITY_DURATION_MS * duration_scale())).clamp(0., 1.) as f32
    }
}
impl NodeBehavior for SnapPreviewNode {
    fn content(&self) -> Content {
        Content::Translucent
    }
    fn paints_subtree(&self) -> bool {
        true
    }
    fn requires_full_repaint(&self) -> bool {
        false
    }
    fn accepts_input(&self, _: PointF) -> bool {
        false
    }
    fn paint(&self, node: &NodeView, renderer: &mut dyn Renderer, absolute: Rect) {
        if absolute.is_empty() {
            return;
        }
        let now = if renderer.state().frame_time >= 0. {
            renderer.state().frame_time
        } else {
            (self.now)()
        };
        // Source capture records the screen without beginning the entrance.
        if self.started.get() < 0. && !renderer.state().capturing {
            self.started.set(now);
        }
        let elapsed = if self.started.get() < 0. {
            0.
        } else {
            now - self.started.get()
        };
        let bounds = Self::entrance_bounds(RectF::from(absolute), elapsed);
        let opacity = Self::entrance_opacity(elapsed);
        let faded = |color: Color| Color {
            a: color.a * opacity,
            ..color
        };
        if opacity > 0. {
            let shape = RoundedShape {
                bounds,
                radius: Self::RADIUS,
                ..Default::default()
            };
            renderer.push_rounded_clip(shape);
            renderer.fill_rect_f(bounds, faded(self.fill.get()));
            renderer.pop_rounded_clip();
            renderer.draw_rounded_outline(shape, faded(self.outline.get()), 1.);
            let pixel = 1. / renderer.state().raster_scale();
            let inner = RoundedShape {
                bounds: bounds.adjusted(pixel, pixel, -pixel, -pixel),
                radius: Self::RADIUS,
                ..Default::default()
            };
            renderer.draw_rounded_outline(inner, faded(self.highlight.get()), 1.);
        }
        if elapsed < Self::SIZE_DURATION_MS * duration_scale() {
            node.notify_changed();
        }
    }
}
