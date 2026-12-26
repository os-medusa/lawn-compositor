// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Cutefish overview_node.cpp: active window overview node, transition,
// captured and live backdrop, presented windows and title/ring chrome.
use super::{
    finger_track::FingerTrack,
    motion::{self, Tween},
    node::{Content, Node, NodeRef, NodeView},
    node_behavior::NodeBehavior,
    window_animation::{Presentation, WindowAnimation},
};
use crate::render::{
    glass::GlassParams,
    output_scheduler::monotonic_now,
    renderer::{Color, Renderer},
    rounded_shape::RoundedShape,
    texture::{PixelFormat, Texture, labelled},
};
use lawn_toolkit::{
    base::geometry::{PointF, Rect, RectF, SizeF},
    ui::{
        bitmap::{Bitmap, Format},
        path::Path,
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::Rc,
};
pub type OverviewTextPainter = Rc<dyn Fn(&str, i32, Color, f64, i32) -> Bitmap<'static>>;
pub type Shadow = Rc<dyn Fn(&mut dyn Renderer, &NodeView, RoundedShape, f64, f32, bool)>;
pub type Outline = Rc<dyn Fn(&mut dyn Renderer, RoundedShape, f32)>;
#[derive(Clone, Default)]
pub struct OverviewWindowFrame {
    pub radius: f64,
    pub shadow: Option<Shadow>,
    pub outline: Option<Outline>,
}
#[derive(Clone)]
pub struct Item {
    pub windows: Vec<NodeRef>,
    pub to: RectF,
    pub title: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chrome {
    pub hovered: i32,
    pub selected: i32,
}
impl Default for Chrome {
    fn default() -> Self {
        Self {
            hovered: -1,
            selected: -1,
        }
    }
}
type Entry = (String, Rc<dyn Texture>, SizeF);
#[derive(Default)]
pub(super) struct OverviewChromeCache(RefCell<VecDeque<Entry>>);
impl OverviewChromeCache {
    fn find(&self, k: &str) -> Option<(Rc<dyn Texture>, SizeF)> {
        let mut entries = self.0.borrow_mut();
        let idx = entries.iter().position(|v| v.0 == k)?;
        let e = entries.remove(idx)?;
        let result = (e.1.clone(), e.2);
        entries.push_front(e);
        Some(result)
    }
    fn insert(
        &self,
        r: &mut dyn Renderer,
        k: String,
        b: &Bitmap<'_>,
        size: SizeF,
    ) -> Option<(Rc<dyn Texture>, SizeF)> {
        let t = labelled(
            r.create_owned_texture(b.size(), b.bits(), b.stride() as i32, PixelFormat::Rgba8888),
            "overview",
        )?;
        let t: Rc<dyn Texture> = Rc::from(t);
        let mut entries = self.0.borrow_mut();
        entries.push_front((k, t.clone(), size));
        entries.truncate(32);
        Some((t, size))
    }
    fn label(
        &self,
        r: &mut dyn Renderer,
        p: Option<&OverviewTextPainter>,
        text: &str,
        px: i32,
        color: Color,
        max: i32,
    ) -> Option<(Rc<dyn Texture>, SizeF)> {
        let p = p?;
        if text.is_empty() {
            return None;
        }
        let density = r.state().raster_scale();
        let key = format!(
            "label|{text}|{px}|{},{},{},{}|{max}|{density}",
            color.r, color.g, color.b, color.a
        );
        if let Some(e) = self.find(&key) {
            return Some(e);
        }
        let image = p(text, px, color, density, max);
        if image.is_null() {
            return None;
        }
        let image = image.converted(Format::Rgba8888Premultiplied);
        let size = SizeF::new(
            image.width() as f64 / density,
            image.height() as f64 / density,
        );
        self.insert(r, key, &image, size)
    }
    fn clear(&self) {
        self.0.borrow_mut().clear();
    }
}
#[derive(Clone, Copy, Default)]
enum Motion {
    #[default]
    Still,
    Tracking,
    Tween(Tween),
}
struct State {
    motion: Motion,
    pos: f64,
    track: FingerTrack,
    coast: Option<Tween>,
    coast_start: f64,
    shown_at: f64,
}
impl Default for State {
    fn default() -> Self {
        Self {
            motion: Motion::Still,
            pos: 0.,
            track: Default::default(),
            coast: None,
            coast_start: 0.,
            shown_at: -1.,
        }
    }
}
impl State {
    fn progress(&self, t: f64) -> f64 {
        match self.motion {
            Motion::Still => self.pos,
            Motion::Tween(tween) => tween.value(t),
            Motion::Tracking => {
                if let Some(c) = self.coast.filter(|_| t > self.coast_start) {
                    c.value(t)
                } else {
                    (if self.track.is_empty() {
                        self.pos
                    } else {
                        self.track.position(t - FingerTrack::RESAMPLE_LATENCY_MS)
                    })
                    .clamp(0., 1.)
                }
            }
        }
    }
    fn target(&self) -> f64 {
        match self.motion {
            Motion::Still => self.pos,
            Motion::Tracking => {
                if self.pos >= 0.5 {
                    1.
                } else {
                    0.
                }
            }
            Motion::Tween(t) => t.target(),
        }
    }
    fn tween(now: f64, from: f64, target: f64, v: f64) -> Tween {
        Tween::new(
            now,
            from,
            target,
            250. * (target - from).abs().min(1.).sqrt(),
            v,
            motion::QUICK_START,
        )
    }
    fn settle(&mut self, now: f64, from: f64, target: f64, v: f64) {
        self.motion = Motion::Tween(Self::tween(now, from, target, v));
        self.track.clear();
        self.coast = None;
        self.shown_at = -1.;
    }
    fn track(&mut self, now: f64) {
        self.pos = self.progress(now);
        self.motion = Motion::Tracking;
        self.track.clear();
        self.coast = None;
        self.shown_at = -1.;
    }
    fn update_coast(&mut self) {
        self.coast = None;
        let Some(v) = self.track.recent_velocity().filter(|v| v.abs() >= 0.5) else {
            return;
        };
        let from = self.track.prediction_end();
        let p = self.track.position(from).clamp(0., 1.);
        self.coast_start = from + FingerTrack::RESAMPLE_LATENCY_MS;
        self.coast = Some(Self::tween(
            self.coast_start,
            p,
            if v > 0. { 1. } else { 0. },
            v,
        ));
    }
    fn chrome(&self, time: f64) -> f32 {
        if !matches!(self.motion, Motion::Still) || self.pos < 1. || self.shown_at < 0. {
            return 0.;
        }
        ((time - self.shown_at) / (150. * motion::duration_scale())).clamp(0., 1.) as f32
    }
}
pub(super) fn snap(x: f64, scale: f64) -> f64 {
    if scale > 0. {
        (x * scale).round() / scale
    } else {
        x
    }
}
pub(super) fn snapped(r: RectF, s: f64) -> RectF {
    RectF::from_edges(
        snap(r.left(), s),
        snap(r.top(), s),
        snap(r.right(), s),
        snap(r.bottom(), s),
    )
}
pub(super) fn lerp(a: RectF, b: RectF, t: f64) -> RectF {
    RectF::new(
        a.x() + (b.x() - a.x()) * t,
        a.y() + (b.y() - a.y()) * t,
        a.width() + (b.width() - a.width()) * t,
        a.height() + (b.height() - a.height()) * t,
    )
}
pub(super) fn mapped(r: RectF, from: RectF, to: RectF) -> RectF {
    if from.is_empty() {
        return to;
    }
    let (sx, sy) = (to.width() / from.width(), to.height() / from.height());
    RectF::new(
        to.x() + (r.x() - from.x()) * sx,
        to.y() + (r.y() - from.y()) * sy,
        r.width() * sx,
        r.height() * sy,
    )
}
pub(super) fn faded(mut color: Color, a: f32) -> Color {
    color.a *= a;
    color
}
pub struct OverviewNode {
    clock: Box<dyn Fn() -> i64>,
    state: RefCell<State>,
    items: RefCell<Vec<Item>>,
    from: RefCell<Vec<RectF>>,
    layout: Cell<Option<Tween>>,
    dragged: Cell<i32>,
    drag_rect: Cell<RectF>,
    raised: Cell<i32>,
    hidden: Cell<bool>,
    chrome: Cell<Chrome>,
    backdrop: RefCell<Vec<NodeRef>>,
    fading: RefCell<Vec<NodeRef>>,
    frame: RefCell<OverviewWindowFrame>,
    text: RefCell<Option<OverviewTextPainter>>,
    cache: OverviewChromeCache,
    finished: RefCell<Option<Rc<dyn Fn(f64)>>>,
}
impl OverviewNode {
    pub fn create(clock: Option<Box<dyn Fn() -> i64>>) -> Node {
        Node::with_behavior(
            "overview",
            Rc::new(Self {
                clock: clock.unwrap_or_else(|| Box::new(|| (monotonic_now() / 1_000_000) as i64)),
                state: Default::default(),
                items: Default::default(),
                from: Default::default(),
                layout: Default::default(),
                dragged: Cell::new(-1),
                drag_rect: Default::default(),
                raised: Cell::new(-1),
                hidden: Cell::new(false),
                chrome: Default::default(),
                backdrop: Default::default(),
                fading: Default::default(),
                frame: Default::default(),
                text: Default::default(),
                cache: Default::default(),
                finished: Default::default(),
            }),
        )
    }
    pub fn clock_time(&self) -> f64 {
        (self.clock)() as f64
    }
    pub fn is_tracking(&self) -> bool {
        matches!(self.state.borrow().motion, Motion::Tracking)
    }
    pub fn is_settled(&self) -> bool {
        matches!(self.state.borrow().motion, Motion::Still)
    }
    pub fn is_active(&self) -> bool {
        !self.is_settled() || self.state.borrow().pos > 0.
    }
    pub fn covers(&self) -> bool {
        self.is_active() && !self.hidden.get()
    }
    pub fn target(&self) -> f64 {
        self.state.borrow().target()
    }
    pub fn progress(&self, t: f64) -> f64 {
        self.state.borrow().progress(t)
    }
    pub fn set_window_frame(&self, f: OverviewWindowFrame) {
        self.frame.replace(f);
    }
    pub fn set_text_painter(&self, p: Option<OverviewTextPainter>) {
        self.text.replace(p);
    }
    pub fn set_finished_callback(&self, cb: Option<Rc<dyn Fn(f64)>>) {
        self.finished.replace(cb);
    }
    pub fn set_backdrop(&self, n: &NodeView, v: Vec<NodeRef>) {
        self.backdrop.replace(v);
        n.notify_changed();
    }
    pub fn set_fading_backdrop(&self, n: &NodeView, v: Vec<NodeRef>) {
        self.fading.replace(v);
        n.notify_changed();
    }
    pub fn items(&self) -> Vec<Item> {
        self.items.borrow().clone()
    }
    pub fn set_items(&self, n: &NodeView, items: Vec<Item>, animate: bool) {
        let now = self.clock_time();
        let t = self.layout_progress(now);
        let from = if animate {
            let old = self.items.borrow();
            let origins = self.from.borrow();
            items
                .iter()
                .map(|new| {
                    let Some(root) = new.windows.first() else {
                        return new.to;
                    };
                    old.iter()
                        .position(|i| i.windows.first() == Some(root))
                        .map_or(new.to, |j| {
                            if j as i32 == self.dragged.get() {
                                self.drag_rect.get()
                            } else {
                                lerp(origins[j], old[j].to, t)
                            }
                        })
                })
                .collect()
        } else {
            items.iter().map(|i| i.to).collect()
        };
        self.layout
            .set(animate.then(|| Tween::new(now, 0., 1., 300., 0., motion::ACCEL_20_DECEL_100)));
        self.items.replace(items);
        self.from.replace(from);
        self.dragged.set(-1);
        self.chrome.set(Default::default());
        n.notify_changed();
    }
    pub fn set_dragged(&self, n: &NodeView, index: i32, rect: RectF) {
        self.dragged.set(
            if index >= 0 && (index as usize) < self.items.borrow().len() {
                index
            } else {
                -1
            },
        );
        self.drag_rect.set(rect);
        n.notify_changed();
    }
    pub fn set_raised(&self, n: &NodeView, index: i32) {
        if self.raised.replace(index) != index {
            n.notify_changed();
        }
    }
    pub fn set_content_hidden(&self, n: &NodeView, v: bool) {
        if self.hidden.replace(v) != v {
            n.notify_changed();
        }
    }
    pub fn set_chrome(&self, n: &NodeView, c: Chrome) {
        if self.chrome.replace(c) != c {
            n.notify_changed();
        }
    }
    pub fn animate_to(&self, n: &NodeView, target: f64) {
        let now = self.clock_time();
        let mut s = self.state.borrow_mut();
        if matches!(s.motion, Motion::Still) && s.pos == target {
            return;
        }
        let v = if let Motion::Tween(t) = s.motion {
            t.velocity(now)
        } else {
            0.
        };
        let from = s.progress(now);
        s.settle(now, from, target, v);
        drop(s);
        n.notify_changed();
    }
    pub fn jump_to(&self, n: &NodeView, value: f64) {
        let mut s = self.state.borrow_mut();
        s.motion = Motion::Still;
        s.pos = value;
        s.track.clear();
        s.coast = None;
        s.shown_at = if value >= 1. { self.clock_time() } else { -1. };
        drop(s);
        n.notify_changed();
    }
    pub fn start_tracking(&self, n: &NodeView) {
        self.state.borrow_mut().track(self.clock_time());
        n.notify_changed();
    }
    pub fn update_tracking(&self, n: &NodeView, delta: f64, time: f64) {
        let mut s = self.state.borrow_mut();
        if !matches!(s.motion, Motion::Tracking)
            || (s.coast.is_some()
                && time
                    > s.coast_start - FingerTrack::RESAMPLE_LATENCY_MS
                        + FingerTrack::RESAMPLE_MAX_PREDICTION_MS)
        {
            s.track(self.clock_time());
        }
        s.pos = (s.pos + delta).clamp(0., 1.);
        let p = s.pos;
        s.track.add(time, p);
        s.update_coast();
        drop(s);
        n.notify_changed();
    }
    pub fn end_tracking(&self, n: &NodeView, time: f64) -> f64 {
        let mut s = self.state.borrow_mut();
        if !matches!(s.motion, Motion::Tracking) {
            return s.target();
        }
        let now = self.clock_time();
        let target = if let Some(c) = s.coast.take() {
            s.motion = Motion::Tween(c);
            s.track.clear();
            c.target()
        } else {
            let mut v = s.track.release_velocity(time);
            let current = s.progress(now);
            if (current <= 0. && v < 0.) || (current >= 1. && v > 0.) {
                v = 0.
            }
            let target = if v >= 0.5 {
                1.
            } else if v <= -0.5 {
                0.
            } else if current >= 0.5 {
                1.
            } else {
                0.
            };
            s.settle(now, current, target, v);
            target
        };
        drop(s);
        n.notify_changed();
        target
    }
    fn layout_progress(&self, t: f64) -> f64 {
        self.layout.get().map_or(1., |v| v.value(t))
    }
    pub fn presented_rect(&self, i: usize, p: f64, t: f64) -> RectF {
        let items = self.items.borrow();
        let Some(item) = items.get(i) else {
            return Default::default();
        };
        if i as i32 == self.dragged.get() {
            return self.drag_rect.get();
        }
        let to = lerp(self.from.borrow()[i], item.to, self.layout_progress(t));
        item.windows
            .first()
            .and_then(|r| r.with(|n| RectF::from(n.absolute_geometry())))
            .map_or(to, |from| lerp(from, to, p))
    }
    fn advance(&self, n: &NodeView, time: f64) {
        let mut s = self.state.borrow_mut();
        let mut done = None;
        let mut notify = match s.motion {
            Motion::Still => false,
            Motion::Tracking => {
                s.coast.is_some_and(|c| !c.is_finished(time)) || s.track.is_catching_up(time)
            }
            Motion::Tween(t) => {
                if t.is_finished(time) {
                    s.motion = Motion::Still;
                    s.pos = t.target();
                    s.shown_at = if s.pos >= 1. { time } else { -1. };
                    done = Some(s.pos);
                }
                true
            }
        };
        let a = s.chrome(time);
        notify |= (a > 0. && a < 1.) || self.layout.get().is_some_and(|l| !l.is_finished(time));
        drop(s);
        if let Some(target) = done {
            let cb = self.finished.borrow().clone();
            if let Some(f) = cb {
                f(target);
            }
        }
        if notify {
            n.notify_changed();
        }
    }
    fn render_item(&self, n: &NodeView, r: &mut dyn Renderer, i: usize, p: f64, time: f64) {
        let Some(item) = self.items.borrow().get(i).cloned() else {
            return;
        };
        let Some(from) = item
            .windows
            .first()
            .and_then(|root| root.with(|n| RectF::from(n.absolute_geometry())))
        else {
            return;
        };
        let mut rect = self.presented_rect(i, p, time);
        if p > 0. {
            rect = snapped(rect, r.state().raster_scale());
        }
        let viewport = viewport(n, r);
        if !rect.intersects(RectF::from(viewport.adjusted(-64, -64, 64, 64))) {
            return;
        }
        let uniform = p.clamp(0., 1.);
        let moving = !self.is_settled() || self.layout.get().is_some_and(|l| !l.is_finished(time));
        let frame = self.frame.borrow().clone();
        for win in item.windows {
            win.with(|w| {
                let geom = RectF::from(w.absolute_geometry());
                let bounds = mapped(geom, from, rect);
                let scale = if geom.is_empty() {
                    1.
                } else {
                    bounds.width() / geom.width()
                };
                let presentation = Presentation {
                    bounds,
                    opacity: 1.,
                    uniform,
                    radius: frame.radius * scale,
                };
                let body = WindowAnimation::presented_body(w, presentation);
                if let Some(shadow) = &frame.shadow {
                    shadow(r, w, body, uniform, 1., moving);
                }
                WindowAnimation::render_presented(w, r, presentation);
                if let Some(outline) = &frame.outline {
                    if uniform > 0. {
                        outline(r, body, uniform as f32);
                    }
                }
            });
        }
    }
    pub fn render_dragged(&self, n: &NodeView, r: &mut dyn Renderer) {
        let i = self.dragged.get();
        if !self.is_active() || !n.is_visible() || i < 0 || i as usize >= self.items.borrow().len()
        {
            return;
        }
        let time = frame_now(self, r);
        self.render_item(n, r, i as usize, self.progress(time), time);
    }
    fn resting_body(&self, i: usize, rect: RectF) -> RoundedShape {
        let radius = self.frame.borrow().radius;
        self.items.borrow()[i]
            .windows
            .first()
            .and_then(|win| {
                win.with(|w| {
                    let g = w.absolute_geometry();
                    let s = if g.is_empty() {
                        1.
                    } else {
                        rect.width() / g.width() as f64
                    };
                    WindowAnimation::presented_body(
                        w,
                        Presentation {
                            bounds: rect,
                            opacity: 1.,
                            uniform: 1.,
                            radius: radius * s,
                        },
                    )
                })
            })
            .unwrap_or(RoundedShape {
                bounds: rect,
                radius,
                ..Default::default()
            })
    }
    fn render_chrome(&self, r: &mut dyn Renderer, v: Rect, time: f64) {
        let opacity = self.state.borrow().chrome(time);
        if opacity <= 0. || self.dragged.get() >= 0 {
            return;
        }
        let scale = r.state().raster_scale();
        let c = self.chrome.get();
        let count = self.items.borrow().len();
        let valid = |i: i32| usize::try_from(i).ok().filter(|&i| i < count);
        let hover = valid(c.hovered);
        let selected = valid(c.selected);
        let rect = |i| snapped(self.presented_rect(i, 1., time), scale);
        let mut ring = |i, alpha| {
            let mut shape = self.resting_body(i, rect(i));
            shape.bounds = shape.bounds.adjusted(-3., -3., 3., 3.);
            shape.radius += 3.;
            r.draw_rounded_outline(
                shape,
                faded(
                    Color {
                        r: 1.,
                        g: 1.,
                        b: 1.,
                        a: alpha,
                    },
                    opacity,
                ),
                2. * scale,
            );
        };
        if let Some(i) = selected.filter(|i| Some(*i) != hover) {
            ring(i, 0.55);
        }
        if let Some(i) = hover {
            ring(i, 0.85);
        }
        let Some(i) = hover.or(selected) else { return };
        let bounds = rect(i);
        if !v.intersects(bounds.to_enclosing_rect()) {
            return;
        }
        let max = 360.min((bounds.width() - 48.) as i32);
        if max <= 0 {
            return;
        }
        let title = self.items.borrow()[i].title.clone();
        let text = self.text.borrow().clone();
        let Some((label, size)) = self.cache.label(
            r,
            text.as_ref(),
            &title,
            13,
            Color {
                r: 0.,
                g: 0.,
                b: 0.,
                a: 0.85,
            },
            max,
        ) else {
            return;
        };
        let mut plate = RectF::new(0., 0., size.width + 24., size.height + 12.);
        plate.move_center(bounds.center());
        plate = snapped(plate, scale);
        r.push_rounded_clip(RoundedShape {
            bounds: plate,
            radius: 6.,
            ..Default::default()
        });
        let b = plate.to_enclosing_rect();
        r.draw_background_blur(
            b,
            6,
            b,
            &GlassParams {
                opacity,
                ..Default::default()
            },
            &Path::default(),
            0,
        );
        r.fill_rect_f(
            plate,
            Color {
                r: 1.,
                g: 1.,
                b: 1.,
                a: 0.72 * opacity,
            },
        );
        r.pop_rounded_clip();
        let mut text = RectF::new(0., 0., size.width, size.height);
        text.move_center(plate.center());
        r.draw_texture_f(label.as_ref(), snapped(text, scale), opacity);
    }
}
fn viewport(n: &NodeView, r: &dyn Renderer) -> Rect {
    let v = r.state().output_context().logical_viewport;
    if v.is_empty() {
        n.absolute_geometry()
    } else {
        v
    }
}
fn frame_now(s: &OverviewNode, r: &dyn Renderer) -> f64 {
    let t = r.state().frame_time;
    if t >= 0. { t } else { s.clock_time() }
}
fn covers(n: &NodeView, v: Rect) -> bool {
    n.is_visible()
        && ((n.content() == Content::Opaque && n.absolute_geometry().contains_rect(v))
            || n.children()
                .iter()
                .any(|c| c.with(|n| covers(n, v)).unwrap_or(false)))
}
impl NodeBehavior for OverviewNode {
    fn idle_render_noop(&self) -> bool {
        !self.is_active()
    }
    fn render(&self, n: &NodeView, r: &mut dyn Renderer) {
        if !self.is_active() || !n.is_visible() {
            return;
        }
        let time = frame_now(self, r);
        if self.hidden.get() {
            if !r.state().capturing {
                self.advance(n, time);
            }
            return;
        }
        let v = viewport(n, r);
        let p = self.progress(time);
        let dim = 0.35 * p.clamp(0., 1.) as f32;
        let backdrop = self.backdrop.borrow().clone();
        let inplace = !r.state().capturing
            && backdrop
                .iter()
                .any(|b| b.with(|n| covers(n, v)).unwrap_or(false));
        if !inplace {
            r.fill_rect(v, Color::default());
        }
        let opacity = r.state().opacity_scale;
        let overwrite = r.state().overwrite_opaque;
        r.state_mut().opacity_scale = opacity * (1. - dim);
        r.state_mut().overwrite_opaque = inplace;
        for b in backdrop {
            b.with(|n| {
                if inplace {
                    if n.is_visible() {
                        n.render_subtree(r);
                    }
                } else {
                    n.render(r);
                }
            });
        }
        r.state_mut().overwrite_opaque = overwrite;
        let fade = 1. - p.clamp(0., 1.) as f32;
        if fade > 0. {
            r.state_mut().opacity_scale = opacity * (1. - dim) * fade;
            for b in self.fading.borrow().clone() {
                b.with(|n| n.render(r));
            }
        }
        r.state_mut().opacity_scale = opacity;
        let count = self.items.borrow().len() as i32;
        let raised = if self.raised.get() < count && self.raised.get() != self.dragged.get() {
            self.raised.get()
        } else {
            -1
        };
        for i in 0..count {
            if i != self.dragged.get() && i != raised {
                self.render_item(n, r, i as usize, p, time);
            }
        }
        if raised >= 0 {
            self.render_item(n, r, raised as usize, p, time);
        }
        self.render_chrome(r, v, time);
        if !r.state().capturing {
            self.advance(n, time);
        }
    }
    fn content(&self) -> Content {
        if self.covers() {
            Content::Opaque
        } else {
            Content::None
        }
    }
    fn paints_subtree(&self) -> bool {
        self.covers()
    }
    fn accepts_input(&self, _: PointF) -> bool {
        false
    }
    fn occludes_output(&self, _: &NodeView, _: &dyn Renderer) -> bool {
        self.covers()
    }
    fn release_render_resources(&self, n: &NodeView) {
        self.cache.clear();
        for c in n.children() {
            c.with(NodeView::release_render_resources);
        }
    }
}

#[path = "overview_desk_bar.rs"]
pub mod desk_bar;
