// Copyright 2020 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/wm/desks/desks_animations.cc (WindowMoveToDeskAnimation)
// Revision: 8abbac30b9cf2fe976422c58c000c94685648b65

use super::{
    animation_types::DeskFrames,
    motion::duration_scale,
    node::{Content, Node, NodeView},
    node_behavior::NodeBehavior,
};
use crate::render::{output_scheduler::monotonic_now, renderer::Renderer};
use lawn_toolkit::base::geometry::{PointF, Rect, RectF};
use std::{cell::RefCell, rc::Rc};
struct Slide {
    frames: DeskFrames,
    distance: i32,
    start: i64,
}
pub struct SlideOutNode {
    now: Box<dyn Fn() -> i64>,
    slides: RefCell<Vec<Slide>>,
}
impl SlideOutNode {
    pub const DURATION_MS: i64 = 200;
    fn duration() -> f64 {
        (Self::DURATION_MS as f64 * duration_scale()).max(1.)
    }
    pub fn create(clock: Option<Box<dyn Fn() -> i64>>) -> Node {
        Node::with_behavior(
            "window-move-to-desk",
            Rc::new(Self {
                now: clock.unwrap_or_else(|| Box::new(|| (monotonic_now() / 1_000_000) as i64)),
                slides: RefCell::default(),
            }),
        )
    }
    pub fn slide_out(
        node: &NodeView,
        frames: DeskFrames,
        window: Rect,
        output: Rect,
        going_left: bool,
    ) {
        if frames.is_empty() {
            return;
        }
        let Some(s) = node.behavior::<Self>() else {
            return;
        };
        let distance = if going_left {
            -(window.right() - output.x())
        } else {
            output.right() - window.x()
        };
        let now = (s.now)();
        let mut slides = s.slides.borrow_mut();
        let duration = Self::duration();
        slides.retain(|slide| ((now - slide.start) as f64) < duration);
        slides.push(Slide {
            frames,
            distance,
            start: now,
        });
        drop(slides);
        node.notify_changed();
    }
    pub fn is_active(&self) -> bool {
        !self.slides.borrow().is_empty()
    }
}
impl NodeBehavior for SlideOutNode {
    fn idle_render_noop(&self) -> bool {
        !self.is_active()
    }
    fn render(&self, node: &NodeView, renderer: &mut dyn Renderer) {
        if !self.is_active() || !node.is_visible() {
            return;
        }
        let now = (self.now)();
        let context = renderer.state().output_context().clone();
        let viewport = if context.logical_viewport.is_empty() {
            node.absolute_geometry()
        } else {
            context.logical_viewport
        };
        let duration = Self::duration();
        for slide in self.slides.borrow().iter() {
            let Some(Some(frame)) = slide.frames.get(&context.output_id) else {
                continue;
            };
            let t = ((now - slide.start) as f64 / duration).clamp(0., 1.);
            let offset = f64::from(slide.distance) * t * t;
            renderer.draw_texture_f(
                frame.as_ref(),
                RectF::new(
                    f64::from(viewport.x()) + offset,
                    f64::from(viewport.y()),
                    f64::from(viewport.width()),
                    f64::from(viewport.height()),
                ),
                1.,
            );
        }
        if renderer.state().capturing {
            return;
        }
        self.slides
            .borrow_mut()
            .retain(|slide| ((now - slide.start) as f64) < duration);
        node.notify_changed();
    }
    fn content(&self) -> Content {
        if self.is_active() {
            Content::Translucent
        } else {
            Content::None
        }
    }
    fn paints_subtree(&self) -> bool {
        self.is_active()
    }
    fn accepts_input(&self, _: PointF) -> bool {
        false
    }
    fn finish_retiring(&self, node: &NodeView) {
        self.slides.borrow_mut().clear();
        for child in node.children() {
            child.with(NodeView::finish_retiring);
        }
    }
    fn release_render_resources(&self, node: &NodeView) {
        self.slides.borrow_mut().clear();
        for child in node.children() {
            child.with(NodeView::release_render_resources);
        }
    }
}
