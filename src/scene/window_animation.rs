// Copyright 2013 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/wm/window_animations.cc
//           chromium/src/ui/wm/core/window_animations.cc
//           chromium/src/ui/gfx/animation/tween.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original WindowAnimation presentation state and native snapshot ownership.
use super::{
    damage_tracker::DamageTracker,
    genie::{
        GenieFrame, GenieSetup, genie_duration, genie_envelope, genie_frame_into, genie_over_dock,
        genie_rise, genie_rise_ms,
    },
    motion::{self, Spring, SpringParameters},
    node::{Content, Node, NodeView},
    node_behavior::NodeBehavior,
    surface_node::SurfaceNode,
    window_visual_node::{
        WindowVisualMode, WindowVisualNode, WindowVisualState, client_body_snap,
        paint_shape_outline, paint_window_outline,
    },
};
use crate::render::{
    damage::cover_samples,
    output_scheduler::monotonic_now,
    renderer::{
        AnimationLandingTexture, AnimationSnapshotCallback, AnimationSnapshotRequest, BackdropPass,
        Renderer, WindowCorners,
    },
    rounded_shape::RoundedShape,
    texture::{PixelFormat, Texture},
};
use lawn_toolkit::{
    base::{
        geometry::{PointF, Rect, RectF, Size, SizeF, fuzzy_is_null},
        transform::AffineTransform,
    },
    ui::{
        bitmap::{Bitmap, Format},
        path::Path,
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnimationType {
    #[default]
    Open,
    Close,
    Minimize,
    Restore,
    Bounds,
    DragBounds,
}
impl AnimationType {
    pub const fn is_cross_fade(self) -> bool {
        matches!(self, Self::Bounds | Self::DragBounds)
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnimationStyle {
    #[default]
    Window,
    Launchpad,
    Popup,
    Fade,
    None,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub bounds: RectF,
    pub opacity: f32,
    pub progress: f64,
}
impl Default for Sample {
    fn default() -> Self {
        Self {
            bounds: RectF::default(),
            opacity: 1.,
            progress: 0.,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Presentation {
    pub bounds: RectF,
    pub opacity: f32,
    pub uniform: f64,
    pub radius: f64,
}
impl Default for Presentation {
    fn default() -> Self {
        Self {
            bounds: RectF::default(),
            opacity: 1.,
            uniform: 0.,
            radius: 0.,
        }
    }
}

const OPEN_MOTION: f64 = 0.36;
const OPEN_FADE: f64 = 0.12;
const CLOSE_MOTION: f64 = 0.26;
const CLOSE_FADE: f64 = 0.16;
const OPEN_DURATION_MS: i32 = 360;
const CLOSE_DURATION_MS: i32 = 220;
const SCALE_DURATION_MS: f64 = 250.;
const LAUNCHPAD_ZOOM: f64 = 1.05;
const DIRECT_REFRESH: i32 = 8;
const CROSS_FADE_CONTENT_SHARE: f64 = 1. / 3.;
fn shrink(bounds: RectF, scale: f64) -> RectF {
    let w = bounds.width() * scale;
    let h = bounds.height() * scale;
    RectF::new(bounds.center().x - w / 2., bounds.center().y - h / 2., w, h)
}
fn smooth_step(t: f64) -> f64 {
    let t = t.clamp(0., 1.);
    t * t * t * (10. + t * (-15. + 6. * t))
}
fn ease_out(t: f64, power: f64) -> f64 {
    1. - (1. - t.clamp(0., 1.)).powf(power)
}
fn accel_20_decel_60(t: f64) -> f64 {
    motion::cubic_bezier(0.2, 0., 0.4, 1., t)
}
fn spring_step(response: f64, elapsed: f64, duration: f64) -> f64 {
    let t = elapsed / duration;
    if t <= 0. {
        return 0.;
    }
    if t >= 1. {
        return 1.;
    }
    let mut spring = Spring::new(SpringParameters {
        response,
        damping_ratio: 1.,
    });
    spring.reset(0., 0., 1., 0.);
    spring.value(elapsed / (1. - t * t)).clamp(0., 1.)
}
fn interpolate(from: RectF, to: RectF, eased: f64) -> RectF {
    RectF::new(
        from.x() + (to.x() - from.x()) * eased,
        from.y() + (to.y() - from.y()) * eased,
        from.width() + (to.width() - from.width()) * eased,
        from.height() + (to.height() - from.height()) * eased,
    )
}
#[derive(Clone, Copy)]
struct Timing {
    from: RectF,
    to: RectF,
    drag_offset: PointF,
    drag_scale: SizeF,
    ty: AnimationType,
    style: AnimationStyle,
    handoff: Option<Sample>,
    frame_time: f64,
    frame_period: f64,
    started: f64,
    first_step: bool,
    first_step_at: f64,
    running: bool,
    first_frame: bool,
    closing: bool,
    bounds_content_ready: bool,
    start_opacity: f32,
    opacity: f32,
    scale_from: f64,
    scale_to: f64,
    scale_started: f64,
    scale_anchor: PointF,
    presented: Sample,
    hold_at_end: bool,
    genie: bool,
    drew_above_panels: bool,
    genie_duration_ms: f64,
    genie_risen: bool,
    genie_rise: f64,
    genie_rise_known: bool,
    genie_grid: f64,
    genie_screen: Rect,
    genie_dock: Rect,
    holding: bool,
    dock_window: RectF,
    dock_slot: RectF,
    presented_at: Option<Presentation>,
    direct_frames: i32,
    content_changed: bool,
    direct_frame_time: f64,
    texture_drawn_at: f64,
}
impl Default for Timing {
    fn default() -> Self {
        Self {
            from: RectF::default(),
            to: RectF::default(),
            drag_offset: PointF::default(),
            drag_scale: SizeF::new(1., 1.),
            ty: AnimationType::Open,
            style: AnimationStyle::Window,
            handoff: None,
            frame_time: -1.,
            frame_period: 0.,
            started: -1.,
            first_step: false,
            first_step_at: -1.,
            running: false,
            first_frame: true,
            closing: false,
            bounds_content_ready: true,
            start_opacity: 1.,
            opacity: 1.,
            scale_from: 1.,
            scale_to: 1.,
            scale_started: -1.,
            scale_anchor: PointF::default(),
            presented: Sample::default(),
            hold_at_end: false,
            genie: false,
            drew_above_panels: false,
            genie_duration_ms: 490.,
            genie_risen: false,
            genie_rise: 0.,
            genie_rise_known: false,
            genie_grid: 30.,
            genie_screen: Rect::default(),
            genie_dock: Rect::default(),
            holding: false,
            dock_window: RectF::default(),
            dock_slot: RectF::default(),
            presented_at: None,
            direct_frames: 0,
            content_changed: false,
            direct_frame_time: -1.,
            texture_drawn_at: 0.,
        }
    }
}
impl Timing {
    fn animating(self) -> bool {
        self.running || self.holding || self.first_frame || self.closing
    }
    fn presented_scaled(self) -> bool {
        self.scale_from != 1. || self.scale_to != 1.
    }
    fn retired(self) -> bool {
        self.closing && !self.running
    }
    fn paints_when_hidden(self) -> bool {
        !self.retired()
            && (self.closing
                || (self.ty == AnimationType::Minimize && (self.running || self.holding)))
    }
    fn paints_subtree(self) -> bool {
        self.animating() || self.opacity < 1. || self.presented_scaled()
    }
    fn settled(self) -> bool {
        !self.animating()
            && self.ty != AnimationType::Minimize
            && self.opacity >= 1.
            && !self.presented_scaled()
            && self.presented_at.is_none()
    }
    fn uses_genie(self) -> bool {
        self.genie && matches!(self.ty, AnimationType::Minimize | AnimationType::Restore)
    }
    fn is_dock_transition(self) -> bool {
        (self.running || self.holding)
            && self.style == AnimationStyle::Window
            && matches!(self.ty, AnimationType::Minimize | AnimationType::Restore)
    }
    fn is_presented_hidden(self, node: &NodeView) -> bool {
        self.presented_at.is_some() && !node.is_visible()
    }
    fn keeps_snapshot_while_animating(self) -> bool {
        self.uses_genie() && self.ty == AnimationType::Restore && self.running
    }
}
struct TargetAdjustment {
    position: PointF,
    size: SizeF,
    progress: f64,
}
struct TextureSlot {
    preview_epoch: Option<u64>,
    texture: Option<Box<dyn Texture>>,
    blur_suppressed: bool,
    mipmapped: bool,
    damage: DamageTracker,
    reusable: bool,
    direct_backdrop: bool,
    scale: f64,
    viewport: Rect,
    root_revision: u64,
    coverage: Rect,
    bounds: Rect,
}
impl Default for TextureSlot {
    fn default() -> Self {
        Self {
            preview_epoch: None,
            texture: None,
            blur_suppressed: false,
            mipmapped: false,
            damage: DamageTracker::new(true),
            reusable: false,
            direct_backdrop: false,
            scale: 0.,
            viewport: Rect::default(),
            root_revision: 0,
            coverage: Rect::default(),
            bounds: Rect::default(),
        }
    }
}
struct BelowTexture {
    texture: Option<Box<dyn Texture>>,
    damage: DamageTracker,
    scale: f64,
    viewport: Rect,
    root_revision: u64,
}
impl Default for BelowTexture {
    fn default() -> Self {
        Self {
            texture: None,
            damage: DamageTracker::new(true),
            scale: 0.,
            viewport: Rect::default(),
            root_revision: 0,
        }
    }
}
#[derive(Default)]
struct Cache {
    current: TextureSlot,
    stash: Option<Box<TextureSlot>>,
    old_texture: Option<Box<dyn Texture>>,
    old_coverage: Rect,
    old_bounds: Rect,
    visual: WindowVisualState,
    old_visual: WindowVisualState,
    landing_texture: Option<AnimationLandingTexture>,
    below: BTreeMap<String, BelowTexture>,
}
type SnapshotCallback = Rc<dyn Fn(&Bitmap<'_>)>;
type SnapshotReceiptCallback = Rc<dyn Fn(&Bitmap<'_>, AnimationSnapshotReceipt)>;
#[derive(Clone, Copy, Default)]
struct SnapshotGeneration {
    generation: u64,
    delivered_rank: u8,
}
/// Current animation request and initial/landing rank, rechecked by the WM
/// after posting its thumbnail update. Weak ownership prevents a retired
/// animation from authorizing a delayed result.
#[derive(Clone)]
pub struct AnimationSnapshotReceipt {
    pub(crate) preview_epoch: Option<u64>,
    owner: Weak<Cell<SnapshotGeneration>>,
    generation: u64,
    rank: u8,
}
impl AnimationSnapshotReceipt {
    pub fn is_current(&self) -> bool {
        self.owner.upgrade().is_some_and(|owner| {
            let current = owner.get();
            current.generation == self.generation && current.delivered_rank == self.rank
        })
    }
}
fn next_snapshot_generation(owner: &Cell<SnapshotGeneration>) {
    owner.set(SnapshotGeneration {
        generation: owner.get().generation.wrapping_add(1),
        delivered_rank: 0,
    });
}
fn snapshot_delivery(
    owner: &Rc<Cell<SnapshotGeneration>>,
    rank: u8,
    callback: SnapshotReceiptCallback,
) -> AnimationSnapshotCallback {
    let generation = owner.get().generation;
    let owner = Rc::downgrade(owner);
    Rc::new(move |image| {
        if image.is_null() {
            return false;
        }
        let Some(live) = owner.upgrade() else {
            return false;
        };
        let before = live.get();
        if before.generation != generation || before.delivered_rank >= rank {
            return false;
        }
        live.set(SnapshotGeneration {
            generation,
            delivered_rank: rank,
        });
        let receipt = AnimationSnapshotReceipt {
            preview_epoch: None,
            owner: owner.clone(),
            generation,
            rank,
        };
        callback(image, receipt.clone());
        receipt.is_current()
    })
}
pub struct WindowAnimation {
    timing: Cell<Timing>,
    cache: RefCell<Cache>,
    clock: Box<dyn Fn() -> f64>,
    minimize_adjustments: RefCell<Vec<TargetAdjustment>>,
    genie_frame: RefCell<GenieFrame>,
    snapshot: RefCell<Option<SnapshotReceiptCallback>>,
    landing_snapshot: RefCell<Option<SnapshotReceiptCallback>>,
    snapshot_generation: Rc<Cell<SnapshotGeneration>>,
    snapshot_pixels: Cell<i32>,
    finished: RefCell<Option<Rc<dyn Fn()>>>,
    above_panels_changed: RefCell<Option<Rc<dyn Fn()>>>,
}
impl WindowAnimation {
    pub fn create(clock: Option<Box<dyn Fn() -> f64>>) -> Node {
        Node::with_behavior(
            "window",
            Rc::new(Self {
                timing: Cell::new(Timing::default()),
                cache: RefCell::default(),
                clock: clock.unwrap_or_else(|| Box::new(|| monotonic_now() as f64 / 1e6)),
                minimize_adjustments: RefCell::default(),
                genie_frame: RefCell::default(),
                snapshot: RefCell::default(),
                landing_snapshot: RefCell::default(),
                snapshot_generation: Rc::new(Cell::new(SnapshotGeneration::default())),
                snapshot_pixels: Cell::new(0),
                finished: RefCell::default(),
                above_panels_changed: RefCell::default(),
            }),
        )
    }
    pub fn duration(ty: AnimationType, from: RectF, to: RectF, style: AnimationStyle) -> i32 {
        match (style, ty) {
            (AnimationStyle::Launchpad, AnimationType::Open) => 360,
            (AnimationStyle::Launchpad, AnimationType::Close) => 160,
            (AnimationStyle::Popup, AnimationType::Open) => 100,
            (AnimationStyle::Popup, AnimationType::Close) => 80,
            (_, AnimationType::Open) => {
                (OPEN_DURATION_MS as f64 * motion::duration_scale()).round() as i32
            }
            (_, AnimationType::Close) => {
                (CLOSE_DURATION_MS as f64 * motion::duration_scale()).round() as i32
            }
            (_, AnimationType::Minimize | AnimationType::Restore) => 320,
            (_, AnimationType::DragBounds) => 120,
            _ => {
                let a = from.width() * from.height();
                let b = to.width() * to.height();
                let largest = a.max(b);
                200 + if largest > 0. {
                    (200. * (a - b).abs() / largest).round() as i32
                } else {
                    0
                }
            }
        }
    }
    pub fn sample(
        ty: AnimationType,
        from: RectF,
        to: RectF,
        progress: f64,
        style: AnimationStyle,
    ) -> Sample {
        let t = progress.clamp(0., 1.);
        if style == AnimationStyle::Launchpad
            && matches!(ty, AnimationType::Open | AnimationType::Close)
        {
            let eased = if ty == AnimationType::Open {
                ease_out(t, 4.)
            } else {
                t + 0.6 * t * (1. - t)
            };
            return Sample {
                bounds: interpolate(from, to, eased),
                opacity: if ty == AnimationType::Open {
                    ease_out(t / 0.6, 3.) as f32
                } else {
                    (1. - t) as f32
                },
                progress: t,
            };
        }
        if style == AnimationStyle::Popup
            && matches!(ty, AnimationType::Open | AnimationType::Close)
        {
            return Sample {
                bounds: to,
                opacity: (if ty == AnimationType::Open {
                    ease_out(t, 2.)
                } else {
                    1. - ease_out(t, 2.)
                }) as f32,
                progress: t,
            };
        }
        if style == AnimationStyle::Fade && matches!(ty, AnimationType::Open | AnimationType::Close)
        {
            return Sample {
                bounds: to,
                opacity: (if ty == AnimationType::Open {
                    smooth_step(t / 0.55)
                } else {
                    1. - smooth_step(t)
                }) as f32,
                progress: t,
            };
        }
        let mut eased = if ty == AnimationType::DragBounds {
            t
        } else {
            accel_20_decel_60(t)
        };
        let mut opacity = 1.;
        if ty == AnimationType::Restore {
            opacity = smooth_step(t / 0.3);
        } else if matches!(ty, AnimationType::Open | AnimationType::Close) {
            let length = Self::duration(ty, from, to, style) as f64;
            let elapsed = t * length;
            let open = ty == AnimationType::Open;
            eased = spring_step(
                if open { OPEN_MOTION } else { CLOSE_MOTION },
                elapsed,
                length,
            );
            let fade = spring_step(if open { OPEN_FADE } else { CLOSE_FADE }, elapsed, length);
            opacity = if open { fade } else { 1. - fade };
        }
        Sample {
            bounds: interpolate(from, to, eased),
            opacity: opacity as f32,
            progress: t,
        }
    }
    fn now(&self, s: Timing) -> f64 {
        if s.frame_time >= 0. {
            s.frame_time
        } else {
            (self.clock)()
        }
    }
    fn current(&self, s: Timing) -> Sample {
        let mut length = Self::duration(s.ty, s.from, s.to, s.style) as f64;
        if s.uses_genie() {
            length = (s.genie_duration_ms * motion::duration_scale()).max(1.);
        }
        if s.style == AnimationStyle::Launchpad
            && s.ty == AnimationType::Close
            && s.frame_period > 0.
        {
            length = (length / s.frame_period).round().max(1.) * s.frame_period;
        }
        let t = if s.started >= 0. {
            (self.now(s) - s.started) / length
        } else {
            0.
        };
        let mut value = Self::sample(s.ty, s.from, s.to, t, s.style);
        if s.ty == AnimationType::Minimize && value.progress < 1. {
            for adj in self.minimize_adjustments.borrow().iter() {
                let remaining = (value.progress - adj.progress) / (1. - adj.progress);
                let weight = smooth_step(remaining) - accel_20_decel_60(value.progress);
                value.bounds = value
                    .bounds
                    .translated(adj.position.x * weight, adj.position.y * weight);
                value.bounds.set_size(
                    value.bounds.width() + adj.size.width * weight,
                    value.bounds.height() + adj.size.height * weight,
                );
            }
        }
        match s.ty {
            AnimationType::Close => value.opacity *= s.start_opacity,
            AnimationType::Minimize => {
                value.opacity = s.start_opacity
                    + (1. - s.start_opacity) * smooth_step(value.progress / 0.6) as f32
            }
            AnimationType::Restore | AnimationType::Open => {
                value.opacity = s.start_opacity + (1. - s.start_opacity) * value.opacity
            }
            AnimationType::Bounds | AnimationType::DragBounds => {
                value.opacity =
                    s.start_opacity + (1. - s.start_opacity) * smooth_step(value.progress) as f32
            }
        }
        value
    }
    fn changed(node: &NodeView) {
        node.notify_changed();
        if !node.is_visible() {
            if let Some(p) = node.parent() {
                p.with(NodeView::request_frame);
            }
        }
    }
    fn finish_impl(&self, node: &NodeView) {
        let mut s = self.timing.get();
        s.running = false;
        s.holding = false;
        s.first_frame = false;
        s.bounds_content_ready = true;
        self.timing.set(s);
        let mut c = self.cache.borrow_mut();
        c.old_texture = None;
        c.landing_texture = None;
        drop(c);
        next_snapshot_generation(&self.snapshot_generation);
        self.snapshot.borrow_mut().take();
        self.landing_snapshot.borrow_mut().take();
        Self::changed(node);
    }
    pub fn finish(node: &NodeView) {
        if let Some(a) = node.behavior::<Self>() {
            a.finish_impl(node);
        }
    }
    pub fn skip(node: &NodeView, ty: AnimationType) {
        if let Some(a) = node.behavior::<Self>() {
            let mut s = a.timing.get();
            s.ty = ty;
            a.timing.set(s);
            a.finish_impl(node);
        }
    }
    pub fn start(node: &NodeView, ty: AnimationType, from: Rect, to: Rect, request_frame: bool) {
        if let Some(a) = node.behavior::<Self>() {
            a.start_impl(node, ty, from, to, request_frame);
        }
    }
    fn start_impl(
        &self,
        node: &NodeView,
        ty: AnimationType,
        from: Rect,
        to: Rect,
        request_frame: bool,
    ) {
        let mut s = self.timing.get();
        if s.style == AnimationStyle::None {
            s.ty = ty;
            self.timing.set(s);
            self.finish_impl(node);
            return;
        }
        let interrupted = s.running;
        let previous = if interrupted {
            s.presented
        } else {
            Sample {
                bounds: RectF::from(from),
                opacity: 1.,
                progress: 0.,
            }
        };
        s.from = if interrupted {
            previous.bounds
        } else {
            RectF::from(from)
        };
        s.to = RectF::from(to);
        s.start_opacity = if !interrupted && ty == AnimationType::Open {
            0.
        } else {
            previous.opacity
        };
        s.ty = ty;
        s.holding = false;
        s.genie_risen = false;
        s.genie_rise = 0.;
        s.genie_rise_known = false;
        self.minimize_adjustments.borrow_mut().clear();
        next_snapshot_generation(&self.snapshot_generation);
        self.snapshot.borrow_mut().take();
        self.landing_snapshot.borrow_mut().take();
        if ty == AnimationType::Minimize {
            s.dock_window = RectF::from(from);
            s.dock_slot = RectF::from(to);
        } else if ty == AnimationType::Restore {
            s.dock_window = RectF::from(to);
            s.dock_slot = RectF::from(from);
        }
        s.bounds_content_ready = true;
        s.running = true;
        s.first_frame = false;
        s.started = -1.;
        let launchpad = s.style == AnimationStyle::Launchpad;
        let in_place = matches!(s.style, AnimationStyle::Popup | AnimationStyle::Fade);
        if ty == AnimationType::Open && !interrupted {
            s.from = if in_place {
                RectF::from(to)
            } else {
                shrink(
                    RectF::from(to),
                    if launchpad { LAUNCHPAD_ZOOM } else { 0.94 },
                )
            };
        }
        if ty == AnimationType::Close {
            s.to = if in_place {
                s.from
            } else if launchpad {
                shrink(RectF::from(from), LAUNCHPAD_ZOOM)
            } else {
                shrink(s.from, 0.95)
            };
        }
        s.presented = Sample {
            bounds: s.from,
            opacity: s.start_opacity,
            progress: 0.,
        };
        if ty == AnimationType::DragBounds && !to.is_empty() {
            s.drag_offset = RectF::from(from).top_left() - RectF::from(to).top_left();
            s.drag_scale = SizeF::new(
                from.width() as f64 / to.width() as f64,
                from.height() as f64 / to.height() as f64,
            );
        }
        self.timing.set(s);
        let mut c = self.cache.borrow_mut();
        c.landing_texture = None;
        c.current.reusable = false;
        c.current.direct_backdrop = false;
        c.stash = None;
        if ty.is_cross_fade() && c.current.texture.is_some() {
            c.old_texture = c.current.texture.take();
            c.old_coverage = c.current.coverage;
            c.old_bounds = c.current.bounds;
            c.old_visual = c.visual.clone();
        }
        if !ty.is_cross_fade() {
            if c.current.texture.is_none() && c.old_texture.is_some() {
                c.current.texture = c.old_texture.take();
                c.current.coverage = c.old_coverage;
                c.current.bounds = c.old_bounds;
                c.visual = c.old_visual.clone();
            }
            c.old_texture = None;
        }
        drop(c);
        if request_frame {
            Self::changed(node);
        }
    }
    pub fn set_finished_callback(&self, callback: Option<Rc<dyn Fn()>>) {
        *self.finished.borrow_mut() = callback;
    }
    pub fn set_above_panels_changed(&self, callback: Option<Rc<dyn Fn()>>) {
        *self.above_panels_changed.borrow_mut() = callback;
    }
    pub fn request_snapshot(node: &NodeView, callback: SnapshotCallback, maximum_pixels: i32) {
        Self::request_snapshot_with_receipt(
            node,
            Rc::new(move |image, _| callback(image)),
            maximum_pixels,
        );
    }
    pub fn request_snapshot_with_receipt(
        node: &NodeView,
        callback: SnapshotReceiptCallback,
        maximum_pixels: i32,
    ) {
        if let Some(a) = node.behavior::<Self>() {
            next_snapshot_generation(&a.snapshot_generation);
            a.cache.borrow_mut().landing_texture = None;
            *a.snapshot.borrow_mut() = Some(callback.clone());
            *a.landing_snapshot.borrow_mut() = Some(callback);
            a.snapshot_pixels.set(maximum_pixels.max(1));
            Self::changed(node);
        }
    }
    pub fn set_minimize_target(node: &NodeView, target: Rect) {
        let Some(a) = node.behavior::<Self>() else {
            return;
        };
        let mut s = a.timing.get();
        let target = RectF::from(target);
        if s.genie
            && s.ty == AnimationType::Restore
            && s.running
            && !target.is_empty()
            && !s.from.fuzzy_compare(target)
        {
            s.from = target;
            s.dock_slot = target;
            a.timing.set(s);
            Self::changed(node);
            return;
        }
        if s.ty != AnimationType::Minimize
            || (!s.running && !s.holding)
            || target.is_empty()
            || s.to.fuzzy_compare(target)
        {
            return;
        }
        if s.running && s.started >= 0. && !s.genie {
            let progress = a.current(s).progress;
            if progress < 1. {
                a.minimize_adjustments.borrow_mut().push(TargetAdjustment {
                    position: target.top_left() - s.to.top_left(),
                    size: SizeF::new(
                        target.width() - s.to.width(),
                        target.height() - s.to.height(),
                    ),
                    progress,
                });
            }
        }
        s.to = target;
        s.dock_slot = target;
        a.timing.set(s);
        Self::changed(node);
    }
    pub fn set_hold_at_end(&self, hold: bool) {
        let mut s = self.timing.get();
        s.hold_at_end = hold;
        self.timing.set(s);
    }
    pub fn release_hold(node: &NodeView) {
        let Some(a) = node.behavior::<Self>() else {
            return;
        };
        let mut s = a.timing.get();
        if !s.holding {
            return;
        }
        s.holding = false;
        a.timing.set(s);
        let mut c = a.cache.borrow_mut();
        c.current.texture = None;
        c.stash = None;
        c.old_texture = None;
        c.landing_texture = None;
        c.current.reusable = false;
        c.current.direct_backdrop = false;
        drop(c);
        Self::changed(node);
    }
    pub fn set_genie(
        &self,
        genie: bool,
        duration_ms: f64,
        grid_resolution: f64,
        screen: Rect,
        dock: Rect,
    ) {
        let mut s = self.timing.get();
        s.genie = genie;
        s.genie_duration_ms = duration_ms;
        s.genie_grid = grid_resolution;
        s.genie_screen = screen;
        s.genie_dock = dock;
        self.timing.set(s);
    }
    pub fn set_genie_dock(node: &NodeView, dock: Rect) {
        let Some(a) = node.behavior::<Self>() else {
            return;
        };
        let mut s = a.timing.get();
        if s.genie_dock == dock {
            return;
        }
        s.genie_dock = dock;
        a.timing.set(s);
        if s.running {
            Self::changed(node);
        }
    }
    pub fn is_running(&self) -> bool {
        self.timing.get().running
    }
    pub fn is_holding(&self) -> bool {
        self.timing.get().holding
    }
    pub fn animation_type(&self) -> AnimationType {
        self.timing.get().ty
    }
    pub fn style(&self) -> AnimationStyle {
        self.timing.get().style
    }
    pub fn target_bounds(&self) -> RectF {
        self.timing.get().to
    }
    pub fn opacity(&self) -> f32 {
        self.timing.get().opacity
    }
    pub fn is_waiting_for_bounds_content(&self) -> bool {
        !self.timing.get().bounds_content_ready
    }
    pub fn uses_genie(&self) -> bool {
        self.timing.get().uses_genie()
    }
    pub fn presented_sample(&self) -> Sample {
        self.timing.get().presented
    }
    pub fn set_bounds_content_ready(node: &NodeView, ready: bool) {
        let Some(a) = node.behavior::<Self>() else {
            return;
        };
        let mut s = a.timing.get();
        if !s.ty.is_cross_fade() || s.bounds_content_ready == ready {
            return;
        }
        s.bounds_content_ready = ready;
        a.timing.set(s);
        Self::changed(node);
    }
    pub fn set_drag_target(node: &NodeView, bounds: Rect) {
        let Some(a) = node.behavior::<Self>() else {
            return;
        };
        let mut s = a.timing.get();
        let bounds = RectF::from(bounds);
        if s.ty != AnimationType::DragBounds
            || !s.running
            || bounds.is_empty()
            || s.to.fuzzy_compare(bounds)
        {
            return;
        }
        s.to = bounds;
        let p = s.to.top_left() + s.drag_offset;
        s.from = RectF::new(
            p.x,
            p.y,
            s.to.width() * s.drag_scale.width,
            s.to.height() * s.drag_scale.height,
        );
        a.timing.set(s);
        Self::changed(node);
    }
    pub fn set_bounds_target(node: &NodeView, bounds: Rect) {
        let Some(a) = node.behavior::<Self>() else {
            return;
        };
        let mut s = a.timing.get();
        let bounds = RectF::from(bounds);
        if s.ty != AnimationType::Bounds
            || !s.running
            || bounds.is_empty()
            || s.to.fuzzy_compare(bounds)
        {
            return;
        }
        s.to = bounds;
        a.timing.set(s);
        Self::changed(node);
    }
    pub fn set_style(node: &NodeView, style: AnimationStyle) {
        let Some(a) = node.behavior::<Self>() else {
            return;
        };
        let mut s = a.timing.get();
        s.style = style;
        a.timing.set(s);
        if style != AnimationStyle::Launchpad || !s.first_frame {
            return;
        }
        if let Some(parent) = node.parent() {
            parent.with(|p| {
                for sibling in p.children() {
                    if sibling.damage_id() == node.damage_id() {
                        continue;
                    }
                    let handed = sibling
                        .with(|n| {
                            let Some(closing) = n.behavior::<Self>() else {
                                return false;
                            };
                            let mut old = closing.timing.get();
                            if old.style != AnimationStyle::Launchpad
                                || !old.closing
                                || !old.running
                            {
                                return false;
                            }
                            let bounds = RectF::from(closing.cache.borrow().current.bounds);
                            if bounds.is_empty() {
                                return false;
                            }
                            let presented = old.presented.bounds;
                            s.handoff = Some(Sample {
                                bounds: RectF::new(
                                    (presented.x() - bounds.x()) / bounds.width(),
                                    (presented.y() - bounds.y()) / bounds.height(),
                                    presented.width() / bounds.width(),
                                    presented.height() / bounds.height(),
                                ),
                                opacity: old.presented.opacity,
                                progress: 0.,
                            });
                            a.timing.set(s);
                            old.running = false;
                            closing.timing.set(old);
                            Self::changed(n);
                            true
                        })
                        .unwrap_or(false);
                    if handed {
                        break;
                    }
                }
            });
        }
    }
    pub fn set_opacity(node: &NodeView, opacity: f32) {
        let Some(a) = node.behavior::<Self>() else {
            return;
        };
        let mut s = a.timing.get();
        let opacity = opacity.clamp(0., 1.);
        if s.opacity == opacity {
            return;
        }
        s.opacity = opacity;
        a.timing.set(s);
        Self::changed(node);
    }
    pub fn set_presentation_scale(node: &NodeView, scale: f64, anchor: PointF, animate: bool) {
        let Some(a) = node.behavior::<Self>() else {
            return;
        };
        let mut s = a.timing.get();
        s.scale_from = if animate {
            a.presentation_scale()
        } else {
            scale
        };
        s.scale_to = scale;
        s.scale_started = -1.;
        s.scale_anchor = anchor;
        a.timing.set(s);
        let mut c = a.cache.borrow_mut();
        c.current.reusable = false;
        c.current.direct_backdrop = false;
        drop(c);
        Self::changed(node);
    }
    pub fn presentation_scale(&self) -> f64 {
        let s = self.timing.get();
        if s.scale_from == s.scale_to || s.scale_started < 0. {
            return s.scale_from;
        }
        let t = (self.now(s) - s.scale_started) / (SCALE_DURATION_MS * motion::duration_scale());
        if t >= 1. {
            s.scale_to
        } else {
            s.scale_from + (s.scale_to - s.scale_from) * ease_out(t, 3.)
        }
    }
    pub fn target_presentation_scale(&self) -> f64 {
        self.timing.get().scale_to
    }
    pub fn close(node: &NodeView) {
        let Some(a) = node.behavior::<Self>() else {
            return;
        };
        let mut s = a.timing.get();
        let mut c = a.cache.borrow_mut();
        if !node.is_visible()
            || (s.ty == AnimationType::Minimize && !s.running)
            || (c.current.texture.is_none() && c.old_texture.is_none())
        {
            s.running = false;
            s.holding = false;
            s.closing = true;
            a.timing.set(s);
            drop(c);
            Self::changed(node);
            return;
        }
        let mut bounds = if c.current.texture.is_some() {
            c.current.bounds
        } else {
            c.old_bounds
        };
        if !s.running
            && s.presented
                .bounds
                .size()
                .fuzzy_compare(SizeF::new(bounds.width() as f64, bounds.height() as f64))
        {
            let moved = s.presented.bounds.top_left().to_point() - bounds.top_left();
            bounds = bounds.translated(moved.x, moved.y);
            if c.current.texture.is_some() {
                c.current.bounds = bounds;
                c.current.coverage = c.current.coverage.translated(moved.x, moved.y);
            } else {
                c.old_bounds = bounds;
                c.old_coverage = c.old_coverage.translated(moved.x, moved.y);
            }
        }
        drop(c);
        a.start_impl(node, AnimationType::Close, bounds, bounds, true);
        s = a.timing.get();
        s.closing = true;
        a.timing.set(s);
    }
}

fn subtree_bounds(node: &NodeView) -> Rect {
    let mut bounds = node.absolute_paint_bounds();
    for child in node.children() {
        if let Some(rect) = child
            .with(|n| n.is_visible().then(|| subtree_bounds(n)))
            .flatten()
        {
            bounds = bounds.united(rect);
        }
    }
    bounds
}
fn visit_children(node: &NodeView, predicate: &mut dyn FnMut(&NodeView) -> bool) -> bool {
    node.children().iter().any(|child| {
        child
            .with(|n| predicate(n) || visit_children(n, predicate))
            .unwrap_or(false)
    })
}
fn has_promoted_surface(node: &NodeView) -> bool {
    node.is_promoted_to_overlay() || visit_children(node, &mut |n| n.is_promoted_to_overlay())
}
fn record_presentation(renderer: &mut dyn Renderer, node: &NodeView) {
    if !node.is_visible() {
        return;
    }
    if let Some(surface) = node.behavior::<SurfaceNode>() {
        if surface.texture().is_some()
            && surface.alpha() > 0.
            && !node.absolute_geometry().is_empty()
        {
            let content = surface.presentation_content();
            renderer.record_presentation(content.as_ref(), node.absolute_geometry());
        }
    }
    for child in node.children() {
        child.with(|n| record_presentation(renderer, n));
    }
}
fn root_revision(node: &NodeView) -> u64 {
    let mut root = node.reference();
    while let Some(parent) = root.with(NodeView::parent).flatten() {
        root = parent;
    }
    root.with(NodeView::revision).unwrap_or(0)
}
fn viewport(renderer: &dyn Renderer, node: &NodeView) -> Rect {
    let viewport = renderer.state().output_context().logical_viewport;
    if !viewport.is_empty() {
        return viewport;
    }
    let mut root = node.reference();
    while let Some(parent) = root.with(NodeView::parent).flatten() {
        root = parent;
    }
    root.with(NodeView::geometry).unwrap_or_default()
}
fn texture_coverage(node: &NodeView) -> Rect {
    let mut coverage = node.absolute_geometry();
    for child in node.children() {
        if let Some(bounds) = child
            .with(|n| n.is_visible().then(|| subtree_bounds(n)))
            .flatten()
        {
            coverage = coverage.united(bounds);
        }
    }
    coverage.adjusted(-64, -64, 64, 64)
}
fn has_opaque_surface(node: &NodeView) -> bool {
    visit_children(node, &mut |n| {
        n.behavior::<SurfaceNode>().is_some_and(|s| s.is_opaque())
    })
}
fn has_background_blurs(node: &NodeView) -> bool {
    visit_children(node, &mut |n| {
        n.behavior::<SurfaceNode>()
            .is_some_and(|s| s.has_background_blur())
    })
}
fn reads_background_blurs(node: &NodeView) -> bool {
    visit_children(node, &mut |n| {
        n.behavior::<SurfaceNode>().is_some_and(|s| {
            s.reads_background_blur() || s.reads_subsurface_blur() || s.reads_content_glass()
        })
    })
}
fn same_device_phase(slot: &TextureSlot, coverage: Rect, scale: f64) -> bool {
    if slot.scale != scale || slot.coverage.size() != coverage.size() {
        return false;
    }
    let p = coverage.top_left() - slot.coverage.top_left();
    fuzzy_is_null(p.x as f64 * scale - (p.x as f64 * scale).round())
        && fuzzy_is_null(p.y as f64 * scale - (p.y as f64 * scale).round())
}
fn texture_reusable(
    s: Timing,
    slot: &TextureSlot,
    node: &NodeView,
    coverage: Rect,
    viewport: Rect,
    scale: f64,
) -> bool {
    if !slot.reusable
        || slot.texture.is_none()
        || (s.animating() && !s.keeps_snapshot_while_animating())
        || coverage.size() != slot.coverage.size()
        || scale != slot.scale
        || viewport != slot.viewport
        || root_revision(node) != slot.root_revision
        || has_promoted_surface(node)
    {
        return false;
    }
    let p = coverage.top_left() - slot.coverage.top_left();
    let moved = PointF::new(p.x as f64 * scale, p.y as f64 * scale);
    fuzzy_is_null(moved.x - moved.x.round()) && fuzzy_is_null(moved.y - moved.y.round())
}
fn swap_stashed_texture(c: &mut Cache, node: &NodeView, blur_suppressed: bool) {
    let wanted = c
        .stash
        .as_ref()
        .is_some_and(|s| s.blur_suppressed == blur_suppressed);
    let other = c.current.texture.is_some() && c.current.blur_suppressed != blur_suppressed;
    if !wanted && !(other && has_background_blurs(node)) {
        return;
    }
    let stash = c
        .stash
        .get_or_insert_with(|| Box::new(TextureSlot::default()));
    std::mem::swap(&mut c.current, stash.as_mut());
    if stash.texture.is_none() {
        c.stash = None;
    }
}
fn texture_is_current(
    s: Timing,
    slot: &mut TextureSlot,
    node: &NodeView,
    renderer: &mut dyn Renderer,
    coverage: Rect,
) -> (bool, Rect) {
    let suppressed = renderer.state().suppress_background_blur
        || s.presented_scaled()
        || s.presented_at.is_some();
    let scope = renderer.state().backdrop_scope;
    let scale = renderer.state().raster_scale();
    let damage = if suppressed {
        slot.damage.update(node, coverage, scale, 0, None)
    } else {
        slot.damage.update(
            node,
            coverage,
            scale,
            0,
            Some(&|owner, sampled| {
                renderer
                    .kept_backdrop_change(scope, owner)
                    .unwrap_or_else(|| {
                        if renderer.repaints(sampled) {
                            sampled
                        } else {
                            Rect::default()
                        }
                    })
            }),
        )
    };
    let valid = !slot.direct_backdrop
        && texture_reusable(s, slot, node, coverage, viewport(renderer, node), scale);
    let repaint = if !valid {
        Rect::default()
    } else if suppressed {
        damage.bounding_rect()
    } else {
        cover_samples(
            damage.bounding_rect(),
            &slot.damage.samples(Some(&|owner| {
                renderer.kept_backdrop_change(scope, owner).is_some()
            })),
        )
    };
    (
        valid
            && damage.is_empty()
            && (slot.blur_suppressed == suppressed || !has_background_blurs(node)),
        repaint,
    )
}
fn target_rect(coverage: Rect, original: Rect, value: Sample) -> RectF {
    let sx = value.bounds.width() / original.width() as f64;
    let sy = value.bounds.height() / original.height() as f64;
    let offset = coverage.top_left() - original.top_left();
    RectF::new(
        value.bounds.x() + offset.x as f64 * sx,
        value.bounds.y() + offset.y as f64 * sy,
        coverage.width() as f64 * sx,
        coverage.height() as f64 * sy,
    )
}
fn draw(
    renderer: &mut dyn Renderer,
    texture: Option<&dyn Texture>,
    coverage: Rect,
    original: Rect,
    value: Sample,
    alpha: f32,
) {
    let Some(texture) = texture else {
        return;
    };
    if original.is_empty() {
        return;
    }
    let target = target_rect(coverage, original, value);
    if renderer.draws_into(target.to_enclosing_rect()) {
        renderer.draw_texture_f(
            texture,
            target,
            value.opacity * alpha * renderer.state().opacity_scale,
        );
    }
}
fn draw_current(renderer: &mut dyn Renderer, c: &Cache, value: Sample, alpha: f32) {
    draw(
        renderer,
        c.current.texture.as_deref(),
        c.current.coverage,
        c.current.bounds,
        value,
        alpha,
    );
}
fn draw_cross_fade(renderer: &mut dyn Renderer, c: &Cache, value: Sample, blend: f32) {
    let (Some(old), Some(texture)) = (c.old_texture.as_deref(), c.current.texture.as_deref())
    else {
        return;
    };
    if c.old_bounds.is_empty() || c.current.bounds.is_empty() {
        return;
    }
    let from = target_rect(c.old_coverage, c.old_bounds, value);
    let to = target_rect(c.current.coverage, c.current.bounds, value);
    if renderer.draws_into(from.united(to).to_enclosing_rect()) {
        renderer.draw_cross_fade(
            old,
            from,
            texture,
            to,
            blend,
            value.opacity * renderer.state().opacity_scale,
        );
    }
}
fn transformed_shape(mut shape: RoundedShape, original: Rect, value: Sample) -> RoundedShape {
    if original.is_empty() {
        return shape;
    }
    let sx = value.bounds.width() / original.width() as f64;
    let sy = value.bounds.height() / original.height() as f64;
    shape.bounds = RectF::new(
        value.bounds.x() + shape.bounds.x() * sx,
        value.bounds.y() + shape.bounds.y() * sy,
        shape.bounds.width() * sx,
        shape.bounds.height() * sy,
    );
    shape.radius_scale = SizeF::new(sx, sy);
    shape
}
fn body_shape(visual: &WindowVisualState, original: Rect, bounds: RectF) -> RoundedShape {
    if visual.shape.bounds.is_empty() {
        RoundedShape {
            bounds,
            ..Default::default()
        }
    } else {
        transformed_shape(
            visual.shape,
            original,
            Sample {
                bounds,
                opacity: 1.,
                progress: 1.,
            },
        )
    }
}
fn outline(renderer: &mut dyn Renderer, visual: &WindowVisualState, original: Rect, value: Sample) {
    if !visual.draw_outline || renderer.state().suppress_window_outlines {
        return;
    }
    let snap = client_body_snap(
        renderer,
        visual,
        PointF::new(original.x() as f64, original.y() as f64),
    );
    if !visual.outline_path.is_empty() && !original.is_empty() {
        if value.bounds.size().fuzzy_compare(SizeF::new(
            original.width() as f64,
            original.height() as f64,
        )) {
            let mut placed = visual.clone();
            let origin = value.bounds.top_left() + snap;
            placed.outline_path.translate(origin.x, origin.y);
            paint_shape_outline(
                renderer,
                &placed,
                &AffineTransform::default(),
                value.opacity,
            );
            return;
        }
        let mut transform = AffineTransform::default();
        transform.translate(value.bounds.x(), value.bounds.y());
        transform.scale(
            value.bounds.width() / original.width() as f64,
            value.bounds.height() / original.height() as f64,
        );
        transform.translate(snap.x, snap.y);
        paint_shape_outline(renderer, visual, &transform, value.opacity);
        return;
    }
    let mut outlined = visual.outlined();
    outlined.bounds = outlined.bounds.translated(snap.x, snap.y);
    paint_window_outline(
        renderer,
        transformed_shape(outlined, original, value),
        visual,
        value.opacity,
    );
}
fn morphs_exterior(s: Timing, c: &Cache) -> bool {
    let plain = |v: &WindowVisualState| {
        v.mode != WindowVisualMode::PreserveClient
            && v.outline_path.is_empty()
            && v.outline_shape.bounds.is_empty()
            && !v.shape.bounds.is_empty()
    };
    s.running
        && s.ty == AnimationType::Bounds
        && c.old_texture.is_some()
        && plain(&c.visual)
        && plain(&c.old_visual)
}
fn morphed_radius(c: &Cache, value: Sample) -> f64 {
    c.old_visual.shape.radius
        + (c.visual.shape.radius - c.old_visual.shape.radius) * accel_20_decel_60(value.progress)
}
fn draw_exterior_morph(renderer: &mut dyn Renderer, c: &Cache, value: Sample, blend: f32) {
    let progress = accel_20_decel_60(value.progress) as f32;
    let old = c.old_visual.draw_outline;
    let new = c.visual.draw_outline;
    let mut body = transformed_shape(c.visual.shape, c.current.bounds, value);
    body.radius = morphed_radius(c, value);
    body.radius_scale = SizeF::new(1., 1.);
    let exterior = if new {
        if old { 1. } else { progress }
    } else {
        0.
    };
    if exterior >= 1. && blend >= 1. {
        draw_current(renderer, c, value, 1.);
    } else {
        if (old && !new) || exterior > 0. {
            renderer.push_excluded_rounded_clip(body);
            if old && !new {
                draw(
                    renderer,
                    c.old_texture.as_deref(),
                    c.old_coverage,
                    c.old_bounds,
                    value,
                    1. - progress,
                );
            }
            if exterior > 0. {
                draw_current(renderer, c, value, exterior);
            }
            renderer.pop_rounded_clip();
        }
        renderer.push_rounded_clip(body);
        if blend < 1. {
            draw_cross_fade(renderer, c, value, blend);
        } else {
            draw_current(renderer, c, value, 1.);
        }
        renderer.pop_rounded_clip();
    }
    let alpha = (if old { 1. - progress } else { 0. }) + (if new { progress } else { 0. });
    if alpha > 0. && !renderer.state().suppress_window_outlines {
        paint_window_outline(
            renderer,
            body,
            if new { &c.visual } else { &c.old_visual },
            alpha * value.opacity,
        );
    }
}
fn genie_setup(s: Timing, c: &Cache) -> GenieSetup {
    let restore = s.ty == AnimationType::Restore;
    let frame = if restore { s.to } else { s.from };
    let icon = if restore { s.from } else { s.to };
    let drawn = if c.current.bounds.is_empty() {
        frame
    } else {
        target_rect(
            c.current.coverage,
            c.current.bounds,
            Sample {
                bounds: frame,
                opacity: 1.,
                progress: 0.,
            },
        )
    };
    GenieSetup {
        restore,
        frame,
        icon,
        drawn,
        screen: if s.genie_screen.is_empty() {
            frame.united(icon)
        } else {
            RectF::from(s.genie_screen)
        },
        duration_ms: (s.genie_duration_ms * motion::duration_scale()).max(1.),
        grid_resolution: s.genie_grid,
        dock: RectF::from(s.genie_dock),
        ..Default::default()
    }
}
impl WindowAnimation {
    fn genie_elapsed(&self, s: Timing) -> f64 {
        if s.started >= 0. {
            (self.now(s) - s.started).max(0.)
        } else {
            0.
        }
    }
    fn stepped_genie(&self, s: &mut Timing, c: &Cache, elapsed: f64) -> (GenieSetup, f64) {
        let mut setup = genie_setup(*s, c);
        let model_ms = elapsed.clamp(0., genie_duration(&setup));
        if s.ty == AnimationType::Restore {
            if !s.genie_rise_known {
                s.genie_rise = genie_rise(&setup);
                s.genie_rise_known = true;
            }
        } else {
            if !s.genie_risen && (!s.genie_rise_known || s.genie_rise > 0.) {
                s.genie_rise = s.genie_rise.max(genie_rise(&setup));
            }
            s.genie_rise_known = true;
        }
        setup.bump = Some(s.genie_rise);
        if s.ty != AnimationType::Restore
            && (s.genie_rise == 0. || elapsed >= genie_rise_ms(&setup))
        {
            s.genie_risen = true;
        }
        self.timing.set(*s);
        (setup, model_ms)
    }
    fn above_panels(&self, s: &mut Timing, c: &Cache) -> bool {
        if !s.is_dock_transition() {
            return false;
        }
        if !s.uses_genie() || !s.running {
            return true;
        }
        let elapsed = self.genie_elapsed(*s);
        let (setup, ms) = self.stepped_genie(s, c, elapsed);
        genie_over_dock(&setup, ms)
    }
    pub fn draws_above_panels(&self) -> bool {
        let mut s = self.timing.get();
        self.above_panels(&mut s, &self.cache.borrow())
    }
    fn draw_genie(&self, s: &mut Timing, c: &Cache, renderer: &mut dyn Renderer, value: Sample) {
        let elapsed = self.genie_elapsed(*s);
        let (setup, model_ms) = self.stepped_genie(s, c, elapsed);
        let mut frame = self.genie_frame.borrow_mut();
        genie_frame_into(&setup, model_ms, &mut frame);
        let Some(first) = frame.points.first() else {
            return;
        };
        let (mut left, mut right, mut top, mut bottom) = (first.x, first.x, first.y, first.y);
        for p in &frame.points {
            left = left.min(p.x);
            right = right.max(p.x);
            top = top.min(p.y);
            bottom = bottom.max(p.y);
        }
        if !renderer.draws_into(RectF::from_edges(left, top, right, bottom).to_enclosing_rect()) {
            return;
        }
        if let Some(clip) = frame.clip {
            renderer.push_rounded_clip(RoundedShape {
                bounds: clip,
                ..Default::default()
            });
        }
        if let Some(texture) = c.current.texture.as_deref() {
            renderer.draw_texture_grid(
                texture,
                &frame.points,
                frame.columns,
                frame.rows,
                value.opacity * renderer.state().opacity_scale,
            );
        }
        if frame.clip.is_some() {
            renderer.pop_rounded_clip();
        }
    }
    fn exterior_opacity(s: Timing, node: &NodeView, value: Sample) -> f32 {
        if !s.is_dock_transition() || s.is_presented_hidden(node) {
            return 1.;
        }
        let range = s.dock_window.width() - s.dock_slot.width();
        if range <= 0. {
            1.
        } else {
            ((value.bounds.width() - s.dock_slot.width()) / range).clamp(0., 1.) as f32
        }
    }
    fn read_snapshot(
        &self,
        renderer: &mut dyn Renderer,
        c: &mut Cache,
        s: Timing,
        landing: bool,
    ) -> Option<(AnimationSnapshotCallback, Bitmap<'static>)> {
        if !renderer.animation_snapshot_available() {
            return None;
        }
        let callback = if landing {
            self.landing_snapshot.borrow_mut().take()
        } else {
            self.snapshot.borrow_mut().take()
        }?;
        let texture = c.current.texture.as_deref()?;
        if c.current.bounds.is_empty() || (landing && (s.to.width() <= 1. || s.to.height() <= 1.)) {
            return None;
        }
        let scale = renderer.state().raster_scale();
        let mut pixels = if landing {
            s.to.size()
        } else {
            SizeF::new(
                c.current.bounds.width() as f64,
                c.current.bounds.height() as f64,
            )
        } * scale;
        let maximum = self.snapshot_pixels.get() as f64;
        if pixels.width > maximum || pixels.height > maximum {
            let width = maximum * pixels.width / pixels.height;
            pixels = if width <= maximum {
                SizeF::new(width, maximum)
            } else {
                SizeF::new(maximum, maximum * pixels.height / pixels.width)
            };
        }
        let round = |v: f64| {
            1.max(if landing {
                v.ceil() as i32
            } else {
                v.round() as i32
            })
        };
        let size = Size::new(round(pixels.width), round(pixels.height));
        let sx = size.width as f64 / c.current.bounds.width() as f64;
        let sy = size.height as f64 / c.current.bounds.height() as f64;
        let target = RectF::new(
            (c.current.coverage.x() - c.current.bounds.x()) as f64 * sx,
            (c.current.coverage.y() - c.current.bounds.y()) as f64 * sy,
            c.current.coverage.width() as f64 * sx,
            c.current.coverage.height() as f64 * sy,
        );
        let minification = (texture.size().width as f64 / target.width())
            .min(texture.size().height as f64 / target.height());
        let level = minification.max(1.).log2().floor() as i32;
        let provenance = c.current.preview_epoch;
        let callback = Rc::new(
            move |image: &Bitmap<'_>, mut receipt: AnimationSnapshotReceipt| {
                receipt.preview_epoch = provenance;
                callback(image, receipt);
            },
        );
        let ready = snapshot_delivery(
            &self.snapshot_generation,
            if landing { 2 } else { 1 },
            callback,
        );
        renderer.limit_mipmap_level(texture, level);
        let image = renderer.snapshot_animation_texture(
            texture,
            AnimationSnapshotRequest {
                size,
                target,
                body: body_shape(&c.visual, c.current.bounds, RectF::from(Rect::from(size))),
                landing,
            },
            ready.clone(),
        );
        renderer.limit_mipmap_level(texture, -1);
        let image = image?;
        if landing {
            c.landing_texture = if let Some(bitmap) = &image.immediate {
                // Original synchronous source: restore LOD, then create the
                // landing texture from the completed RGBA bitmap.
                let rgba = bitmap.converted(Format::Rgba8888Premultiplied);
                renderer
                    .create_owned_texture(
                        rgba.size(),
                        rgba.bits(),
                        rgba.stride() as i32,
                        PixelFormat::Rgba8888,
                    )
                    .map(AnimationLandingTexture::proved)
            } else {
                image.landing
            };
        }
        image.immediate.map(|bitmap| (ready, bitmap))
    }
    fn draws_directly(&self, s: Timing, node: &NodeView, content_changed: bool) -> bool {
        if s.style == AnimationStyle::Popup {
            return false;
        }
        let period = if s.frame_period > 0. {
            s.frame_period
        } else {
            1000. / 60.
        };
        content_changed
            && s.content_changed
            && s.direct_frames < DIRECT_REFRESH - 1
            && (self.clock)() - s.texture_drawn_at < (DIRECT_REFRESH as f64 - 0.5) * period
            && s.settled()
            && has_opaque_surface(node)
    }
}

/// A snapshot pass normally suppresses presentation; a window/underlay is
/// shown in the same frame, so its participant set returns to the caller.
/// The native pass guard still restores the original on unwind.
fn render_snapshot(
    renderer: &mut dyn Renderer,
    texture: &mut Option<Box<dyn Texture>>,
    bounds: Rect,
    repaint: Rect,
    mut paint: impl FnMut(&mut dyn Renderer),
) -> bool {
    let submission = renderer.state().presentation_submission.clone();
    let mut collected = None;
    let mut painted = false;
    let ok = renderer.render_to_texture(texture, bounds, repaint, &mut |r| {
        r.state_mut().presentation_submission = submission.clone();
        paint(r);
        collected = r.state_mut().presentation_submission.take();
        painted = true;
    });
    if painted {
        renderer.state_mut().presentation_submission = collected;
    }
    ok
}
struct SnapshotFlags<'a> {
    renderer: &'a mut dyn Renderer,
    outline: bool,
    blur: bool,
    revealed: bool,
}
impl Drop for SnapshotFlags<'_> {
    fn drop(&mut self) {
        let state = self.renderer.state_mut();
        state.window_corners = None;
        state.suppress_window_outlines = self.outline;
        state.suppress_background_blur = self.blur;
        state.reveal_hidden_surfaces = self.revealed;
    }
}
fn render_direct(node: &NodeView, renderer: &mut dyn Renderer) {
    if node.is_visible() {
        node.render_subtree(renderer);
    }
}
fn presented_body(c: &Cache, node: &NodeView, p: Presentation, bounds: RectF) -> RoundedShape {
    let original = if c.current.bounds.is_empty() {
        node.absolute_geometry()
    } else {
        c.current.bounds
    };
    let mut body = body_shape(&c.visual, original, bounds);
    let own = body.radius * body.radius_scale.width.min(body.radius_scale.height);
    let uniform = p.radius.clamp(
        0.,
        body.bounds.width().min(body.bounds.height()).max(0.) / 2.,
    );
    body.radius = own + (uniform - own) * p.uniform.clamp(0., 1.);
    body.radius_scale = SizeF::new(1., 1.);
    body
}
fn draw_presented_blurs(
    node: &NodeView,
    renderer: &mut dyn Renderer,
    s: Timing,
    c: &Cache,
    value: Sample,
) {
    if renderer.state().suppress_background_blur || c.current.bounds.is_empty() {
        return;
    }
    let sx = value.bounds.width() / c.current.bounds.width() as f64;
    let sy = value.bounds.height() / c.current.bounds.height() as f64;
    let scale = sx.min(sy);
    let mut transform = AffineTransform::default();
    transform.translate(value.bounds.x(), value.bounds.y());
    transform.scale(sx, sy);
    transform.translate(-c.current.bounds.x() as f64, -c.current.bounds.y() as f64);
    fn visit(
        node: &NodeView,
        renderer: &mut dyn Renderer,
        transform: &AffineTransform,
        scale: f64,
        value: Sample,
        reveal: bool,
    ) {
        for child in node.children() {
            child.with(|child| {
                let surface = child.behavior::<SurfaceNode>();
                if !child.is_visible()
                    && !(reveal && surface.as_ref().is_some_and(|s| s.is_hidden_with_window()))
                {
                    return;
                }
                if let Some(surface) = surface {
                    if surface.has_background_blur() && surface.texture().is_some() {
                        let geometry = child.absolute_geometry();
                        let blur = surface.background_blur();
                        let mut glass = blur.glass;
                        glass.blur_sigma *= scale as f32;
                        glass.bevel *= scale as f32;
                        glass.depth *= scale as f32;
                        glass.displacement *= scale as f32;
                        glass.ambient_occlusion_radius *= scale as f32;
                        glass.plain_sigma *= scale as f32;
                        glass.aura_spread *= scale as f32;
                        glass.aura_sigma *= scale as f32;
                        glass.opacity *= value.opacity;
                        let lens = transform
                            .map_rect_f(RectF::from(
                                blur.rect.translated(geometry.x(), geometry.y()),
                            ))
                            .to_enclosing_rect();
                        let clip = transform
                            .map_rect_f(RectF::from(geometry))
                            .to_enclosing_rect();
                        if !blur.items.is_empty() {
                            let items = blur
                                .items
                                .iter()
                                .cloned()
                                .map(|mut item| {
                                    item.rect = transform.map_rect_f(
                                        item.rect
                                            .translated(geometry.x() as f64, geometry.y() as f64),
                                    );
                                    item.radius *= scale;
                                    if let Some(g) = item.glass.as_mut() {
                                        g.bevel *= scale as f32;
                                        g.depth *= scale as f32;
                                        g.displacement *= scale as f32;
                                        g.ambient_occlusion_radius *= scale as f32;
                                    }
                                    if !item.clip.is_empty() {
                                        item.clip =
                                            transform.map_rect_f(item.clip.translated(
                                                geometry.x() as f64,
                                                geometry.y() as f64,
                                            ));
                                    }
                                    item
                                })
                                .collect::<Vec<_>>();
                            renderer.draw_background_blur_items(lens, &items, clip, &glass, 0);
                        } else {
                            let path = if blur.shape.is_empty() {
                                Path::new()
                            } else {
                                blur.shape
                                    .translated(geometry.x() as f64, geometry.y() as f64)
                                    .transformed([
                                        transform.m11(),
                                        transform.m12(),
                                        transform.m21(),
                                        transform.m22(),
                                        transform.dx(),
                                        transform.dy(),
                                    ])
                            };
                            renderer.draw_background_blur(
                                lens,
                                (blur.radius as f64 * scale).round() as i32,
                                clip,
                                &glass,
                                &path,
                                0,
                            );
                        }
                    }
                }
                visit(child, renderer, transform, scale, value, reveal);
            });
        }
    }
    visit(
        node,
        renderer,
        &transform,
        scale,
        value,
        s.is_presented_hidden(node),
    );
}
impl WindowAnimation {
    pub fn render_presented(
        node: &NodeView,
        renderer: &mut dyn Renderer,
        presentation: Presentation,
    ) {
        let Some(a) = node.behavior::<Self>() else {
            return;
        };
        let mut s = a.timing.get();
        s.presented_at = Some(presentation);
        a.timing.set(s);
        struct ClearPresentation<'a>(&'a Cell<Timing>);
        impl Drop for ClearPresentation<'_> {
            fn drop(&mut self) {
                let mut s = self.0.get();
                s.presented_at = None;
                self.0.set(s);
            }
        }
        let _clear = ClearPresentation(&a.timing);
        a.render(node, renderer);
    }
    pub fn presented_body(node: &NodeView, presentation: Presentation) -> RoundedShape {
        if let Some(a) = node.behavior::<Self>() {
            presented_body(&a.cache.borrow(), node, presentation, presentation.bounds)
        } else {
            RoundedShape {
                bounds: presentation.bounds,
                ..Default::default()
            }
        }
    }
    fn draw_presented(
        &self,
        node: &NodeView,
        renderer: &mut dyn Renderer,
        s: Timing,
        c: &Cache,
        value: Sample,
    ) {
        let Some(p) = s.presented_at else {
            return;
        };
        renderer.push_rounded_clip(presented_body(c, node, p, value.bounds));
        draw_presented_blurs(node, renderer, s, c, value);
        draw_current(renderer, c, value, 1.);
        renderer.pop_rounded_clip();
        let mut outlined = value;
        outlined.opacity *= 1. - p.uniform.clamp(0., 1.) as f32;
        if outlined.opacity > 0. {
            outline(renderer, &c.visual, c.current.bounds, outlined);
        }
    }
}
impl NodeBehavior for WindowAnimation {
    fn sparse_repaint_safe(&self) -> bool {
        self.timing.get().settled()
    }
    fn content(&self) -> Content {
        Content::Translucent
    }
    fn is_window_animation(&self) -> bool {
        true
    }
    fn is_retired(&self) -> bool {
        self.timing.get().retired()
    }
    fn paints_subtree(&self) -> bool {
        self.timing.get().paints_subtree()
    }
    fn paints_when_hidden(&self) -> bool {
        self.timing.get().paints_when_hidden()
    }
    fn requires_full_repaint(&self) -> bool {
        let s = self.timing.get();
        s.animating() && (s.ty.is_cross_fade() || (s.ty == AnimationType::Minimize && !s.genie))
    }
    fn finish_retiring(&self, node: &NodeView) {
        for child in node.children() {
            child.with(NodeView::finish_retiring);
        }
        let s = self.timing.get();
        if s.closing && s.running {
            self.finish_impl(node);
        }
    }
    fn release_render_resources(&self, node: &NodeView) {
        self.finish_impl(node);
        let mut c = self.cache.borrow_mut();
        c.current.texture = None;
        c.stash = None;
        c.below.clear();
        c.current.reusable = false;
        c.current.direct_backdrop = false;
        drop(c);
        for child in node.children() {
            child.with(NodeView::release_render_resources);
        }
    }
    fn absolute_paint_bounds(&self, node: &NodeView) -> Rect {
        let s = self.timing.get();
        let mut bounds = node.absolute_geometry();
        if !s.paints_subtree() {
            return bounds;
        }
        for child in node.children() {
            if let Some(rect) = child
                .with(|n| n.is_visible().then(|| subtree_bounds(n)))
                .flatten()
            {
                bounds = bounds.united(rect);
            }
        }
        let c = self.cache.borrow();
        if s.uses_genie() && (s.running || s.holding) {
            let setup = genie_setup(s, &c);
            let rise = genie_rise(&setup).max(s.genie_rise);
            bounds = bounds.united(genie_envelope(&setup, rise).to_enclosing_rect());
        }
        if !s.animating() {
            return bounds.united(c.current.coverage);
        }
        bounds
            .united(c.current.coverage)
            .united(c.old_coverage)
            .united(s.presented.bounds.to_enclosing_rect())
            .united(s.from.to_enclosing_rect())
            .united(s.to.to_enclosing_rect())
    }
    fn redraws_subtree_for(&self, node: &NodeView, viewport: Rect, scale: f64) -> bool {
        let s = self.timing.get();
        if !node.is_visible() || s.closing || s.ty == AnimationType::Minimize {
            return false;
        }
        if s.style == AnimationStyle::None && s.settled() && !node.children().is_empty() {
            return false;
        }
        let coverage = texture_coverage(node);
        if !s.animating() && !viewport.is_empty() && !coverage.intersects(viewport) {
            return false;
        }
        let c = self.cache.borrow();
        if texture_reusable(s, &c.current, node, coverage, viewport, scale) {
            return c.current.direct_backdrop
                && c.current.damage.has_damage(node, coverage, scale, 0);
        }
        !same_device_phase(&c.current, coverage, scale)
            || !self.draws_directly(
                s,
                node,
                c.current.damage.has_damage(node, coverage, scale, 0),
            )
    }
    fn occludes_output(&self, node: &NodeView, renderer: &dyn Renderer) -> bool {
        self.occludes_viewport(node, viewport(renderer, node))
    }
    fn occludes_viewport(&self, node: &NodeView, view: Rect) -> bool {
        let s = self.timing.get();
        if view.is_empty() || !node.is_visible() || !s.settled() || s.style == AnimationStyle::Popup
        {
            return false;
        }
        fn covers(node: &NodeView, viewport: Rect) -> bool {
            node.children().iter().any(|child| {
                child
                    .with(|child| {
                        if !child.is_visible() {
                            return false;
                        }
                        if let Some(visual) = child.behavior::<WindowVisualNode>() {
                            let state = visual.state();
                            let p = child.absolute_position();
                            if state.clip_content
                                && (state.shape.radius > 0.
                                    || !state
                                        .shape
                                        .bounds
                                        .translated(p.x as f64, p.y as f64)
                                        .contains_rect(RectF::from(viewport)))
                            {
                                return false;
                            }
                        }
                        (child.content() == Content::Opaque
                            && child.behavior::<SurfaceNode>().is_some()
                            && child.absolute_geometry().contains_rect(viewport))
                            || covers(child, viewport)
                    })
                    .unwrap_or(false)
            })
        }
        if !covers(node, view) {
            return false;
        }
        if let Some(parent) = node.parent() {
            return parent
                .with(|p| {
                    for sibling in p.children() {
                        if sibling.damage_id() == node.damage_id() {
                            break;
                        }
                        if sibling
                            .with(|n| n.paints_subtree() || n.paints_when_hidden())
                            .unwrap_or(false)
                        {
                            return false;
                        }
                    }
                    true
                })
                .unwrap_or(true);
        }
        true
    }
    fn render_siblings_below(
        &self,
        node: &NodeView,
        renderer: &mut dyn Renderer,
        begin: usize,
        end: usize,
    ) -> bool {
        let s = self.timing.get();
        if s.style != AnimationStyle::Launchpad
            || !s.animating()
            || (!node.is_visible() && !s.paints_when_hidden())
        {
            self.cache.borrow_mut().below.clear();
            return false;
        }
        let view = viewport(renderer, node);
        if renderer.state().capturing
            || renderer.state().suppress_background_blur
            || !node.absolute_paint_bounds().intersects(view)
        {
            return false;
        }
        let Some(parent) = node.parent() else {
            return false;
        };
        let siblings = parent.with(NodeView::children).unwrap_or_default();
        if end > siblings.len() || begin > end {
            return false;
        }
        for sibling in &siblings[begin..end] {
            if sibling
                .with(|n| {
                    n.behavior::<Self>()
                        .is_some_and(|a| a.style() == AnimationStyle::Launchpad)
                        || has_promoted_surface(n)
                })
                .unwrap_or(false)
            {
                return false;
            }
        }
        let scale = renderer.state().raster_scale();
        let key = renderer.state().output_context().output_id.clone();
        let mut c = self.cache.borrow_mut();
        let below = c.below.entry(key).or_default();
        below.damage.set_child_range(begin, end);
        if below
            .texture
            .as_deref()
            .is_some_and(|t| !renderer.can_reuse_texture(t))
        {
            below.texture = None;
        }
        let reusable = below.texture.is_some()
            && below.scale == scale
            && below.viewport == view
            && below.root_revision == root_revision(node);
        let record = |renderer: &mut dyn Renderer| {
            for sibling in &siblings[begin..end] {
                sibling.with(|n| record_presentation(renderer, n));
            }
        };
        if reusable && s.ty == AnimationType::Open && !s.closing {
            if parent
                .with(|p| !below.damage.has_damage(p, view, scale, 0))
                .unwrap_or(false)
            {
                record(renderer);
            }
            renderer.draw_texture(below.texture.as_deref().unwrap(), view, 1.);
            return true;
        }
        let Some(damage) = parent.with(|p| below.damage.update(p, view, scale, 0, None)) else {
            return false;
        };
        if reusable && damage.is_empty() {
            record(renderer);
        } else {
            let scope = below.damage.scope();
            let kept = |owner| reusable && renderer.keeps_backdrop(scope, owner);
            let repaint = if reusable {
                cover_samples(damage.bounding_rect(), &below.damage.samples(Some(&kept)))
            } else {
                Rect::default()
            };
            let backdrops = below.damage.kept_backdrops(&kept);
            if !render_snapshot(renderer, &mut below.texture, view, repaint, |r| {
                let mut pass = BackdropPass::new(r, scope, &backdrops);
                for sibling in &siblings[begin..end] {
                    sibling.with(|n| n.render(pass.renderer()));
                }
            }) {
                c.below.clear();
                return false;
            }
            below.scale = scale;
            below.viewport = view;
            below.root_revision = root_revision(node);
            if let Some(texture) = below.texture.as_ref() {
                texture.metadata().label.set(Some("launchpad underlay"));
            } else {
                return false;
            }
        }
        if let Some(texture) = below.texture.as_deref() {
            renderer.draw_texture(texture, view, 1.);
            true
        } else {
            false
        }
    }
    fn render(&self, node: &NodeView, renderer: &mut dyn Renderer) {
        let mut s = self.timing.get();
        if (!node.is_visible()
            && s.ty != AnimationType::Minimize
            && !s.closing
            && s.presented_at.is_none())
            || s.retired()
        {
            return;
        }
        s.frame_time = renderer.state().frame_time;
        s.frame_period = renderer.state().frame_period;
        self.timing.set(s);
        if s.first_frame {
            let geometry = node.absolute_geometry();
            self.start_impl(node, AnimationType::Open, geometry, geometry, false);
            s = self.timing.get();
            if let Some(handoff) = s.handoff.take() {
                let relative = handoff.bounds;
                s.from = RectF::new(
                    geometry.x() as f64 + relative.x() * geometry.width() as f64,
                    geometry.y() as f64 + relative.y() * geometry.height() as f64,
                    relative.width() * geometry.width() as f64,
                    relative.height() * geometry.height() as f64,
                );
                s.start_opacity = handoff.opacity;
                s.presented = Sample {
                    bounds: s.from,
                    opacity: s.start_opacity,
                    progress: 0.,
                };
                self.timing.set(s);
            }
        }
        let mut c = self.cache.borrow_mut();
        // Native recorded images are only reusable after their exact issuing
        // graph is accepted (or from a producer in this recording). A dropped
        // previous frame can leave an unissued wrapper in the animation
        // cache. Neither a frozen minimize/close nor a held crossfade may
        // sample that image: use the existing missing-cache/recapture paths,
        // preserving every still-proved frozen image and synchronous
        // renderer behavior across color-context changes.
        if c.current
            .texture
            .as_deref()
            .is_some_and(|t| !renderer.animation_snapshot_texture_ready(t, false))
        {
            c.current.texture = None;
            c.current.reusable = false;
            c.current.direct_backdrop = false;
        }
        if c.old_texture
            .as_deref()
            .is_some_and(|t| !renderer.animation_snapshot_texture_ready(t, false))
        {
            c.old_texture = None;
        }
        if s.running && s.ty.is_cross_fade() && !s.bounds_content_ready && c.old_texture.is_some() {
            let mut held = s.presented;
            held.opacity *= s.opacity;
            draw(
                renderer,
                c.old_texture.as_deref(),
                c.old_coverage,
                c.old_bounds,
                held,
                1.,
            );
            outline(renderer, &c.old_visual, c.old_bounds, held);
            return;
        }
        if s.running && s.started < 0. {
            s.first_step_at = self.now(s);
            let lead_in = (s.style == AnimationStyle::Window
                && matches!(s.ty, AnimationType::Open | AnimationType::Close))
                || (s.style == AnimationStyle::Launchpad && s.ty == AnimationType::Close);
            s.started = if lead_in {
                s.first_step_at - s.frame_period
            } else {
                s.first_step_at
            };
            s.first_step = true;
        } else if s.running
            && std::mem::replace(&mut s.first_step, false)
            && s.frame_period > 0.
            && self.now(s) - s.first_step_at > s.frame_period
        {
            s.started += self.now(s) - s.first_step_at - s.frame_period;
        }
        self.timing.set(s);
        let frozen = (s.closing || s.ty == AnimationType::Minimize) && !s.is_presented_hidden(node);
        if frozen && c.current.texture.is_none() {
            next_snapshot_generation(&self.snapshot_generation);
            self.snapshot.borrow_mut().take();
            self.landing_snapshot.borrow_mut().take();
            s.holding = false;
            let finished = std::mem::replace(&mut s.running, false);
            self.timing.set(s);
            drop(c);
            if finished {
                let callback = self.finished.borrow().clone();
                if let Some(cb) = callback {
                    cb();
                }
            }
            return;
        }
        if !frozen {
            for child in node.children() {
                if let Some(visual) = child
                    .with(|n| n.behavior::<WindowVisualNode>().map(|v| v.state()))
                    .flatten()
                {
                    c.visual = visual;
                }
            }
            let coverage = texture_coverage(node);
            let view = renderer.state().output_context().logical_viewport;
            if !s.animating()
                && s.presented_at.is_none()
                && !view.is_empty()
                && !coverage.intersects(view)
            {
                return;
            }
            let corners = if morphs_exterior(s, &c) {
                let sample = self.current(s);
                let geometry = node.absolute_geometry();
                (!sample.bounds.is_empty()).then(|| WindowCorners {
                    radius: morphed_radius(&c, sample),
                    radius_scale: SizeF::new(
                        geometry.width() as f64 / sample.bounds.width(),
                        geometry.height() as f64 / sample.bounds.height(),
                    ),
                })
            } else {
                None
            };
            let blur_suppressed = renderer.state().suppress_background_blur
                || s.presented_scaled()
                || s.presented_at.is_some();
            swap_stashed_texture(&mut c, node, blur_suppressed);
            if c.current
                .texture
                .as_deref()
                .is_some_and(|t| !renderer.can_reuse_texture(t))
            {
                c.current.texture = None;
                c.current.reusable = false;
                c.current.direct_backdrop = false;
            }
            if s.style == AnimationStyle::None
                && s.settled()
                && !renderer.state().capturing
                && !node.children().is_empty()
                && !renderer.state().suppress_background_blur
            {
                c.current.texture = None;
                c.current.reusable = false;
                c.current.direct_backdrop = false;
                drop(c);
                render_direct(node, renderer);
                s.presented = Sample {
                    bounds: RectF::from(node.absolute_geometry()),
                    opacity: 1.,
                    progress: 1.,
                };
                self.timing.set(s);
                return;
            }
            let scale = renderer.state().raster_scale();
            // Source snapshot-reuse test requires a whole-device-pixel
            // move without backdrop reads to reuse local texture history.
            // The generic tracker deliberately invalidates changed output
            // viewports; rebase only this proven local texture translation.
            if c.current.coverage.top_left() != coverage.top_left()
                && texture_reusable(
                    s,
                    &c.current,
                    node,
                    coverage,
                    viewport(renderer, node),
                    scale,
                )
                && !reads_background_blurs(node)
            {
                c.current.damage.rebase_root_viewport(coverage);
            }
            let content_changed = c.current.damage.has_damage(node, coverage, scale, 0);
            let direct = !renderer.state().suppress_background_blur
                && same_device_phase(&c.current, coverage, scale)
                && self.draws_directly(s, node, content_changed);
            if !renderer.state().capturing
                && (s.frame_time < 0. || s.frame_time != s.direct_frame_time)
            {
                s.direct_frame_time = s.frame_time;
                s.direct_frames = if direct { s.direct_frames + 1 } else { 0 };
                if !direct {
                    s.texture_drawn_at = (self.clock)();
                }
                s.content_changed = content_changed && s.settled() && c.current.texture.is_some();
            }
            let live_blur = !renderer.state().capturing
                && !renderer.state().suppress_background_blur
                && !blur_suppressed
                && s.settled()
                && !content_changed
                && texture_reusable(
                    s,
                    &c.current,
                    node,
                    coverage,
                    viewport(renderer, node),
                    scale,
                )
                && (c.current.blur_suppressed == blur_suppressed || !has_background_blurs(node))
                && reads_background_blurs(node);
            self.timing.set(s);
            if live_blur && c.current.direct_backdrop {
                drop(c);
                render_direct(node, renderer);
                s.presented = Sample {
                    bounds: RectF::from(node.absolute_geometry()),
                    opacity: 1.,
                    progress: 1.,
                };
                self.timing.set(s);
                return;
            }
            let (current, repaint) =
                texture_is_current(s, &mut c.current, node, renderer, coverage);
            if current {
                record_presentation(renderer, node);
            } else if live_blur {
                c.current.direct_backdrop = true;
                drop(c);
                render_direct(node, renderer);
                s.presented = Sample {
                    bounds: RectF::from(node.absolute_geometry()),
                    opacity: 1.,
                    progress: 1.,
                };
                self.timing.set(s);
                return;
            } else if direct {
                c.current.reusable = false;
                c.current.direct_backdrop = false;
                drop(c);
                render_direct(node, renderer);
                s.presented = Sample {
                    bounds: RectF::from(node.absolute_geometry()),
                    opacity: 1.,
                    progress: 1.,
                };
                self.timing.set(s);
                return;
            } else {
                let reusable = (!s.animating() || s.keeps_snapshot_while_animating())
                    && !has_promoted_surface(node);
                let scope = renderer.state().backdrop_scope;
                let ok =
                    render_snapshot(renderer, &mut c.current.texture, coverage, repaint, |r| {
                        r.state_mut().backdrop_scope = scope;
                        let outline = r.state().suppress_window_outlines;
                        let blur = r.state().suppress_background_blur;
                        let revealed = r.state().reveal_hidden_surfaces;
                        let guard = SnapshotFlags {
                            renderer: r,
                            outline,
                            blur,
                            revealed,
                        };
                        let state = guard.renderer.state_mut();
                        state.suppress_window_outlines = true;
                        state.suppress_background_blur = blur_suppressed;
                        state.reveal_hidden_surfaces = s.is_presented_hidden(node);
                        state.window_corners = corners;
                        node.render_subtree(guard.renderer);
                    });
                if !ok || c.current.texture.is_none() {
                    c.current.reusable = false;
                    c.current.direct_backdrop = false;
                    drop(c);
                    render_direct(node, renderer);
                    let finished = std::mem::replace(&mut s.running, false);
                    self.timing.set(s);
                    if finished {
                        let callback = self.finished.borrow().clone();
                        if let Some(cb) = callback {
                            cb();
                        }
                    }
                    return;
                }
                c.current
                    .texture
                    .as_ref()
                    .unwrap()
                    .metadata()
                    .label
                    .set(Some("window snapshot"));
                let drawn = if repaint.is_empty() {
                    coverage
                } else {
                    repaint
                };
                let output = viewport(renderer, node);
                let samples = c.current.damage.samples(None);
                let backdrop_current = blur_suppressed
                    || samples.iter().all(|&sampled| {
                        !sampled.intersects(drawn)
                            || !sampled.intersects(output)
                            || renderer.repaints(sampled)
                    });
                c.current.reusable = reusable && backdrop_current;
                c.current.direct_backdrop = false;
                c.current.blur_suppressed = blur_suppressed;
                c.current.mipmapped = false;
                c.current.scale = scale;
                c.current.viewport = output;
                // Only a complete, isolated window repaint can establish provenance.
                // A partial repaint can retain it but never sanitize older pixels.
                let privacy = super::preview_privacy::current();
                let clean = (repaint.is_empty() || c.current.preview_epoch == privacy)
                    && !reads_background_blurs(node)
                    && !has_background_blurs(node)
                    && !has_promoted_surface(node)
                    && !node.subtree_has_color_tags()
                    && !crate::wayland::protocols::image_capture::window_capture_excluded(
                        &node.reference(),
                    )
                    && renderer.state().output_context().color_mode
                        == crate::render::color_description::OutputColorMode::Sdr
                    && !renderer.state().output_context().has_hdr_content;
                c.current.preview_epoch = if clean { privacy } else { None };
                c.current.root_revision = root_revision(node);
            }
            c.current.coverage = coverage;
            c.current.bounds = node.absolute_geometry();
            if s.style == AnimationStyle::Popup && s.running {
                s.from = RectF::from(c.current.bounds);
                s.to = s.from;
            }
            self.timing.set(s);
        }
        if s.running && s.ty == AnimationType::Minimize {
            if let Some(texture) = c.current.texture.as_deref() {
                renderer.enable_trilinear_filtering(texture);
            }
        }
        if s.ty == AnimationType::Minimize
            && s.presented_at.is_none()
            && self.snapshot.borrow().is_some()
        {
            if let Some((callback, image)) = self.read_snapshot(renderer, &mut c, s, false) {
                drop(c);
                callback(&image);
                c = self.cache.borrow_mut();
                s = self.timing.get();
            }
        }
        let mut value = if (s.running || s.holding) && !s.is_presented_hidden(node) {
            self.current(s)
        } else {
            Sample {
                bounds: RectF::from(node.absolute_geometry()),
                opacity: 1.,
                progress: 1.,
            }
        };
        if s.presented_at.is_none() {
            s.presented = value;
        }
        value.opacity *= s.opacity;
        if s.scale_from != s.scale_to && s.scale_started < 0. {
            s.scale_started = self.now(s);
        }
        self.timing.set(s);
        let scale = self.presentation_scale();
        if scale != 1. {
            let geometry = node.absolute_geometry();
            let anchor = PointF::new(
                geometry.x() as f64 + s.scale_anchor.x.clamp(0., geometry.width().max(0) as f64),
                geometry.y() as f64 + s.scale_anchor.y.clamp(0., geometry.height().max(0) as f64),
            );
            let p = anchor + (value.bounds.top_left() - anchor) * scale;
            value.bounds = RectF::new(
                p.x,
                p.y,
                value.bounds.width() * scale,
                value.bounds.height() * scale,
            );
        }
        if let Some(p) = s.presented_at {
            let geometry = node.absolute_geometry();
            if !geometry.is_empty() {
                let sx = p.bounds.width() / geometry.width() as f64;
                let sy = p.bounds.height() / geometry.height() as f64;
                let from =
                    value.bounds.top_left() - PointF::new(geometry.x() as f64, geometry.y() as f64);
                value.bounds = RectF::new(
                    p.bounds.x() + from.x * sx,
                    p.bounds.y() + from.y * sy,
                    value.bounds.width() * sx,
                    value.bounds.height() * sy,
                );
                if !c.current.mipmapped && sx.min(sy) < 0.75 {
                    if let Some(texture) = c.current.texture.as_deref() {
                        renderer.enable_trilinear_filtering(texture);
                        c.current.mipmapped = true;
                    }
                }
            }
            value.opacity *= p.opacity;
        }
        if s.running
            && s.ty == AnimationType::Minimize
            && value.progress >= 1.
            && self.landing_snapshot.borrow().is_some()
        {
            if let Some((callback, image)) = self.read_snapshot(renderer, &mut c, s, true) {
                drop(c);
                callback(&image);
                c = self.cache.borrow_mut();
                s = self.timing.get();
            }
        }
        let above = self.above_panels(&mut s, &c);
        if above != s.drew_above_panels {
            s.drew_above_panels = above;
            self.timing.set(s);
            let callback = self.above_panels_changed.borrow().clone();
            if let Some(callback) = callback {
                drop(c);
                callback();
                c = self.cache.borrow_mut();
                s = self.timing.get();
            }
        }
        let draws_genie = s.uses_genie()
            && s.running
            && c.current.texture.is_some()
            && value.progress < 1.
            && s.presented_at.is_none()
            && !s.is_presented_hidden(node)
            && !s.presented_scaled()
            && !c.current.bounds.is_empty();
        if draws_genie {
            self.draw_genie(&mut s, &c, renderer, value);
        } else if (s.running || s.holding)
            && s.ty == AnimationType::Minimize
            && value.progress >= 1.
            && !s.is_presented_hidden(node)
            && let Some(texture) = c
                .landing_texture
                .as_ref()
                .and_then(|landing| landing.texture_if_ready(renderer))
        {
            renderer.draw_texture_f(texture, value.bounds, value.opacity);
        } else if !frozen || s.running || s.holding {
            let dissolved = (value.progress / CROSS_FADE_CONTENT_SHARE).min(1.);
            let blend = if s.running && s.ty.is_cross_fade() {
                (1. - (1. - dissolved).powi(2)) as f32
            } else {
                1.
            };
            let exterior = Self::exterior_opacity(s, node, value);
            if s.presented_at.is_some() {
                self.draw_presented(node, renderer, s, &c, value);
            } else if morphs_exterior(s, &c) {
                draw_exterior_morph(renderer, &c, value, blend);
            } else {
                if exterior < 1. {
                    let body = body_shape(&c.visual, c.current.bounds, value.bounds);
                    if exterior > 0. {
                        renderer.push_excluded_rounded_clip(body);
                        draw_current(renderer, &c, value, exterior);
                        renderer.pop_rounded_clip();
                    }
                    renderer.push_rounded_clip(body);
                    draw_current(renderer, &c, value, 1.);
                    renderer.pop_rounded_clip();
                } else if c.old_texture.is_some() && blend < 1. {
                    if c.visual.clip_content {
                        let body = transformed_shape(c.visual.shape, c.current.bounds, value);
                        renderer.push_excluded_rounded_clip(body);
                        draw_current(renderer, &c, value, 1.);
                        renderer.pop_rounded_clip();
                        renderer.push_rounded_clip(body);
                        draw_cross_fade(renderer, &c, value, blend);
                        renderer.pop_rounded_clip();
                    } else {
                        draw_cross_fade(renderer, &c, value, blend);
                    }
                } else {
                    draw_current(renderer, &c, value, 1.);
                }
                let mut outlined = value;
                outlined.opacity *= exterior;
                outline(renderer, &c.visual, c.current.bounds, outlined);
            }
        }
        let scale_changed = s.scale_from != s.scale_to;
        if scale_changed && self.presentation_scale() == s.scale_to {
            s.scale_from = s.scale_to;
        }
        let running = s.running;
        let mut finished = false;
        if running && value.progress >= 1. {
            s.running = false;
            s.holding = s.hold_at_end && s.ty == AnimationType::Minimize;
            c.old_texture = None;
            finished = true;
        }
        self.timing.set(s);
        drop(c);
        if scale_changed {
            Self::changed(node);
        }
        if running {
            if finished {
                let callback = self.finished.borrow().clone();
                if let Some(cb) = callback {
                    cb();
                }
            }
            Self::changed(node);
        }
    }
}

#[cfg(test)]
mod animation_snapshot_generation_tests {
    use super::*;

    #[test]
    fn delayed_thumbnail_receipt_requires_exact_generation_and_latest_landing_rank() {
        let owner = Rc::new(Cell::new(SnapshotGeneration::default()));
        next_snapshot_generation(&owner);
        let delivered = Rc::new(RefCell::new(Vec::new()));
        let callback: SnapshotReceiptCallback = Rc::new({
            let delivered = delivered.clone();
            move |_, receipt| delivered.borrow_mut().push(receipt)
        });
        let initial = snapshot_delivery(&owner, 1, callback.clone());
        let landing = snapshot_delivery(&owner, 2, callback.clone());
        let image = Bitmap::new(1, 1, Format::Rgba8888Premultiplied);
        assert!(initial(&image));
        let posted_initial = delivered.borrow()[0].clone();
        assert!(posted_initial.is_current());
        assert!(landing(&image));
        let posted_landing = delivered.borrow()[1].clone();
        assert!(
            !posted_initial.is_current(),
            "late initial cannot overwrite landing"
        );
        assert!(posted_landing.is_current());
        assert!(!initial(&image));
        next_snapshot_generation(&owner);
        assert!(
            !posted_landing.is_current(),
            "new minimize invalidates posted thumbnail"
        );
        assert!(
            !landing(&image),
            "old frame callback cannot acquire new generation"
        );
        let new_initial = snapshot_delivery(&owner, 1, callback);
        assert!(new_initial(&image));
        let posted_new = delivered.borrow()[2].clone();
        assert!(posted_new.is_current());
        drop(owner);
        assert!(
            !posted_new.is_current(),
            "destroyed animation revokes receipt"
        );
    }
}
