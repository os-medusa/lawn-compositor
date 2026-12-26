// Copyright 2015 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/rotator/screen_rotation_animator.cc
//           chromium/src/ash/rotator/screen_rotation_animation.cc
//           chromium/src/ui/gfx/geometry/cubic_bezier.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use super::{
    motion::cubic_bezier,
    node::{Content, Node, NodeView},
    node_behavior::NodeBehavior,
};
use crate::render::{
    output_scheduler::monotonic_now,
    renderer::{Color, Renderer},
    texture::Texture,
};
use lawn_toolkit::base::{
    geometry::{PointF, RectF, SizeF},
    transform::AffineTransform,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};

pub struct Output {
    pub outgoing: Option<Box<dyn Texture>>,
    /// In original AffineTransform degrees: 90, -90 or -180 (also 0).
    pub degrees: i32,
}
pub type Outputs = BTreeMap<String, Output>;
pub type Paint = Rc<dyn Fn(&mut dyn Renderer)>;

struct OutputState {
    output: Output,
    incoming: Option<Box<dyn Texture>>,
    incoming_failed: bool,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RotationSample {
    pub old_degrees: f64,
    pub old_opacity: f32,
    pub new_degrees: f64,
}

pub struct ScreenTransitionNode {
    outputs: RefCell<BTreeMap<String, OutputState>>,
    paint_incoming: RefCell<Option<Paint>>,
    ready: RefCell<Option<Rc<dyn Fn() -> bool>>>,
    render_allowed: RefCell<Option<Rc<dyn Fn() -> bool>>>,
    now: Box<dyn Fn() -> i64>,
    deadline: Cell<i64>,
    animation_started: Cell<i64>,
    // Do not install a texture from a retired transition if a paint callback
    // releases the node or starts a replacement transition synchronously.
    generation: Cell<u64>,
}
impl ScreenTransitionNode {
    pub const ROTATION_DEGREES: i32 = 20;
    pub const ROTATION_DURATION_MS: i64 = 250;
    pub fn create(clock: Option<Box<dyn Fn() -> i64>>) -> Node {
        Node::with_behavior(
            "screen-transition",
            Rc::new(Self {
                outputs: RefCell::default(),
                paint_incoming: RefCell::default(),
                ready: RefCell::default(),
                render_allowed: RefCell::default(),
                now: clock.unwrap_or_else(|| Box::new(|| (monotonic_now() / 1_000_000) as i64)),
                deadline: Cell::new(0),
                animation_started: Cell::new(-1),
                generation: Cell::new(0),
            }),
        )
    }
    pub fn fast_out_linear_in(t: f64) -> f64 {
        // The same cubic as the original upstream. Use the shared motion solver,
        // whose bisection is more precise than the source's 1e-7 cutoff.
        if t <= 0. {
            0.
        } else if t >= 1. {
            1.
        } else {
            cubic_bezier(0.4, 0., 1., 1., t)
        }
    }
    pub fn sample_rotation(degrees: i32, progress: f64) -> RotationSample {
        let t = Self::fast_out_linear_in(progress);
        let direction = f64::from(degrees.signum());
        let swing = direction * f64::from(Self::ROTATION_DEGREES);
        RotationSample {
            old_degrees: f64::from(degrees) - swing * t,
            old_opacity: (1. - t) as f32,
            new_degrees: swing * (1. - t),
        }
    }
    pub fn cover_rect(source: SizeF, degrees: i32, viewport: RectF) -> RectF {
        if source.is_empty() || viewport.is_empty() {
            return viewport;
        }
        let turned = if degrees.abs() == 90 {
            SizeF::new(source.height, source.width)
        } else {
            source
        };
        let scale = (viewport.width() / turned.width).max(viewport.height() / turned.height);
        let w = source.width * scale;
        let h = source.height * scale;
        let center = viewport.center();
        RectF::new(center.x - w / 2., center.y - h / 2., w, h)
    }
    pub fn about_center(center: PointF, degrees: f64) -> AffineTransform {
        let mut transform = AffineTransform::default();
        transform
            .translate(center.x, center.y)
            .rotate(degrees)
            .translate(-center.x, -center.y);
        transform
    }
    pub fn start(
        node: &NodeView,
        outputs: Outputs,
        paint: Option<Paint>,
        ready: Option<Rc<dyn Fn() -> bool>>,
        timeout_ms: i64,
    ) {
        let Some(s) = node.behavior::<Self>() else {
            return;
        };
        s.generation.set(s.generation.get().wrapping_add(1));
        *s.outputs.borrow_mut() = outputs
            .into_iter()
            .map(|(id, output)| {
                (
                    id,
                    OutputState {
                        output,
                        incoming: None,
                        incoming_failed: false,
                    },
                )
            })
            .collect();
        *s.paint_incoming.borrow_mut() = paint;
        *s.ready.borrow_mut() = ready;
        s.deadline.set((s.now)().saturating_add(timeout_ms));
        s.animation_started.set(-1);
        node.notify_changed();
    }
    /// Native retained screen snapshots must not outlive the source privacy
    /// gate. The startup/no-carry and standalone source nodes keep no gate.
    pub(crate) fn set_render_allowed(node: &NodeView, allowed: Option<Rc<dyn Fn() -> bool>>) {
        if let Some(transition) = node.behavior::<Self>() {
            transition.render_allowed.replace(allowed);
        }
    }
    pub(crate) fn cancel(node: &NodeView) {
        if let Some(transition) = node.behavior::<Self>()
            && transition.is_active()
        {
            transition.finish(node);
        }
    }
    fn allowed(&self) -> bool {
        let gate = self.render_allowed.borrow().clone();
        gate.is_none_or(|allowed| allowed())
    }
    pub fn stop_animating(node: &NodeView) {
        if let Some(s) = node.behavior::<Self>() {
            if s.is_animating() {
                s.finish(node);
            }
        }
    }
    fn clear(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.outputs.borrow_mut().clear();
        self.paint_incoming.borrow_mut().take();
        self.ready.borrow_mut().take();
        self.animation_started.set(-1);
    }
    fn finish(&self, node: &NodeView) {
        self.clear();
        node.notify_changed();
    }
    pub fn is_active(&self) -> bool {
        !self.outputs.borrow().is_empty()
    }
    pub fn has_frame_for(&self, id: &str) -> bool {
        self.outputs.borrow().contains_key(id)
    }
    pub fn is_animating(&self) -> bool {
        self.animation_started.get() >= 0
    }
}
impl NodeBehavior for ScreenTransitionNode {
    fn sparse_repaint_safe(&self) -> bool {
        // Both source transition layers remain attached while idle, but
        // render returns before drawing anything in that state. start and
        // finish invalidate the node, and an active outgoing/incoming image
        // still requires the original complete repaint and capture path.
        !self.is_active()
    }
    fn render(&self, node: &NodeView, renderer: &mut dyn Renderer) {
        if !self.is_active() || !node.is_visible() {
            return;
        }
        if !self.allowed() {
            self.finish(node);
            return;
        }
        let now = (self.now)();
        let generation = self.generation.get();
        // Capture records the held frame without starting or copying the incoming frame.
        if !self.is_animating() && !renderer.state().capturing {
            let ready = self.ready.borrow().clone();
            if now >= self.deadline.get() || ready.as_ref().is_none_or(|ready| ready()) {
                if generation != self.generation.get() {
                    return;
                }
                if !self.allowed() {
                    self.finish(node);
                    return;
                }
                self.animation_started.set(now);
            }
        }
        let animating = self.is_animating();
        let progress = if animating {
            (now - self.animation_started.get()) as f64 / Self::ROTATION_DURATION_MS as f64
        } else {
            0.
        };
        if progress >= 1. {
            self.finish(node);
            return;
        }
        let context = renderer.state().output_context().clone();
        let viewport = if context.logical_viewport.is_empty() {
            node.absolute_geometry()
        } else {
            context.logical_viewport
        };
        // A successful nested recording is not necessarily an issued image.
        // On a canceled native frame an old incoming wrapper can still exist,
        // but its producer is gone. Only retry the current live transition on
        // its own output; a foreign capture must not evict the live cache.
        let needs_capture = {
            let mut outputs = self.outputs.borrow_mut();
            let Some(layers) = outputs.get_mut(&context.output_id) else {
                return;
            };
            let outgoing_ready = layers
                .output
                .outgoing
                .as_deref()
                .is_some_and(|texture| renderer.can_reuse_texture(texture));
            if !renderer.state().capturing
                && layers
                    .incoming
                    .as_deref()
                    .is_some_and(|texture| !renderer.can_reuse_texture(texture))
            {
                layers.incoming = None;
                layers.incoming_failed = false;
            }
            outgoing_ready && layers.incoming.is_none() && !layers.incoming_failed
        };
        if animating && needs_capture && !renderer.state().capturing {
            let paint = self.paint_incoming.borrow().clone();
            if let Some(paint) = paint {
                let mut incoming = None;
                let success =
                    renderer
                        .render_to_texture(&mut incoming, viewport, viewport, &mut |r| paint(r));
                if generation != self.generation.get() {
                    return;
                }
                if !self.allowed() {
                    self.finish(node);
                    return;
                }
                if let Some(layers) = self.outputs.borrow_mut().get_mut(&context.output_id) {
                    layers.incoming = incoming
                        .filter(|texture| success && renderer.can_reuse_texture(texture.as_ref()));
                    layers.incoming_failed = !success;
                }
            }
        }
        if !self.allowed() {
            self.finish(node);
            return;
        }
        if let Some(layers) = self.outputs.borrow().get(&context.output_id) {
            if let Some(outgoing) = layers
                .output
                .outgoing
                .as_deref()
                .filter(|texture| renderer.can_reuse_texture(*texture))
            {
                let incoming = layers
                    .incoming
                    .as_deref()
                    .filter(|texture| renderer.can_reuse_texture(*texture));
                let sample = Self::sample_rotation(layers.output.degrees, progress);
                let center = RectF::from(viewport).center();
                if !animating || incoming.is_some() {
                    renderer.fill_rect(
                        viewport,
                        Color {
                            r: 0.,
                            g: 0.,
                            b: 0.,
                            a: 1.,
                        },
                    );
                }
                if let Some(incoming) = incoming {
                    renderer.draw_texture_transformed(
                        incoming,
                        RectF::from(viewport),
                        &Self::about_center(center, sample.new_degrees),
                        1.,
                    );
                }
                renderer.draw_texture_transformed(
                    outgoing,
                    Self::cover_rect(
                        SizeF::from(outgoing.size()),
                        layers.output.degrees,
                        RectF::from(viewport),
                    ),
                    &Self::about_center(center, sample.old_degrees),
                    sample.old_opacity,
                );
            }
        }
        if animating {
            node.notify_changed();
        }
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
    fn release_render_resources(&self, node: &NodeView) {
        self.clear();
        for child in node.children() {
            child.with(NodeView::release_render_resources);
        }
    }
}
