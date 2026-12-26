// Copyright 2019 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: ash/wm/desks/root_window_desk_switch_animator.cc and desks_animations.cc
// Revision: 8abbac30b9cf2fe976422c58c000c94685648b65
use super::{
    animation_types::DeskFrames,
    finger_track::FingerTrack,
    motion::{self, Spring},
    node::{Content, Node, NodeView},
    node_behavior::NodeBehavior,
};
use crate::render::{
    output_scheduler::monotonic_now,
    renderer::{Color, LocalTextureVersion, Renderer},
    texture::Texture,
};
use lawn_toolkit::base::geometry::{PointF, Rect, RectF};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SwitchType {
    Quick,
    #[default]
    Continuous,
    Glide,
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Motion {
    #[default]
    Still,
    Tracking,
    Tween,
    Spring,
}
type Frames = BTreeMap<String, BTreeMap<i32, Option<Rc<dyn Texture>>>>;
#[derive(Default)]
struct State {
    kind: SwitchType,
    desks: i32,
    starting: i32,
    ending: i32,
    width: i32,
    strip: BTreeSet<i32>,
    frames: Frames,
    still: BTreeMap<String, Rc<dyn Texture>>,
    capture: Option<i32>,
    // Output-local exact candidates, not completed desk screenshots.
    pending: BTreeMap<String, Rc<dyn Texture>>,
    motion: Motion,
    pos: f64,
    fingers: FingerTrack,
    coast: Option<Spring>,
    coast_start: f64,
    anim: (f64, f64, f64),
    spring: Spring,
    anim_start: f64,
    finished: bool,
    edge: bool,
    wall: Option<bool>,
}
fn tween(x2: f64, t: f64) -> f64 {
    if t <= 0. {
        0.
    } else if t >= 1. {
        1.
    } else {
        motion::cubic_bezier(0.2, 0., x2, 1., t)
    }
}
fn scaled(ms: f64) -> f64 {
    (ms * motion::duration_scale()).round().max(1.)
}
fn snap(x: f64, scale: f64) -> f64 {
    if scale > 0. {
        (x * scale).round() / scale
    } else {
        x
    }
}
impl State {
    fn active(&self) -> bool {
        !self.frames.is_empty() || !self.still.is_empty()
    }
    fn animating(&self) -> bool {
        matches!(self.motion, Motion::Tween | Motion::Spring) && !self.finished
    }
    fn slot(&self, d: i32) -> i32 {
        self.strip
            .iter()
            .position(|&x| x == d)
            .map_or(0, |v| v as i32)
    }
    fn distance(&self, w: i32) -> f64 {
        if self.kind == SwitchType::Quick {
            w as f64 * 0.25
        } else {
            w as f64 + 50.
        }
    }
    fn last(&self) -> f64 {
        self.strip.len() as f64 - 1.
    }
    fn edge_slots(&self) -> f64 {
        (self.width as f64 * 0.1).round() / self.distance(self.width)
    }
    fn rubber_band(&self, p: f64) -> f64 {
        let end = self.last();
        let e = self.edge_slots();
        if e <= 0. {
            return p.clamp(0., end.max(0.));
        }
        let give = |x: f64| e * (1. - 1. / (1. + x * 0.55 / e));
        if p < 0. {
            -give(-p)
        } else if p > end {
            end + give(p - end)
        } else {
            p
        }
    }
    fn pulled(&self, p: f64) -> f64 {
        let end = self.last();
        let e = self.edge_slots();
        if e <= 0. {
            return p;
        }
        let pull = |x: f64| e / 0.55 * (1. / (1. - x.min(e * 0.999) / e) - 1.);
        if p < 0. {
            -pull(-p)
        } else if p > end {
            end + pull(p - end)
        } else {
            p
        }
    }
    fn finger_position(&self, now: f64) -> f64 {
        if self.fingers.is_empty() {
            self.pos
        } else {
            self.fingers.position(now)
        }
    }
    fn position(&self, now: f64) -> f64 {
        match self.motion {
            Motion::Still => self.pos,
            Motion::Tracking => {
                if let Some(s) = self.coast.filter(|_| now > self.coast_start) {
                    s.value(now)
                } else {
                    self.rubber_band(self.finger_position(now - FingerTrack::RESAMPLE_LATENCY_MS))
                }
            }
            Motion::Spring => self.spring.value(now),
            Motion::Tween => {
                let t = ((now - self.anim_start) / self.anim.2).clamp(0., 1.);
                self.anim.0
                    + (self.anim.1 - self.anim.0)
                        * tween(
                            if self.kind == SwitchType::Glide {
                                0.4
                            } else {
                                0.
                            },
                            t,
                        )
            }
        }
    }
    fn shift(&mut self, by: f64, now: f64) {
        self.pos += by;
        self.fingers.shift(by);
        self.anim.0 += by;
        self.anim.1 += by;
        if self.motion == Motion::Spring {
            self.spring.reset(
                now,
                self.spring.value(now) + by,
                self.spring.target() + by,
                self.spring.velocity(now),
            );
        }
        if let Some(s) = self.coast.as_mut() {
            let t = self.coast_start;
            s.reset(t, s.value(t) + by, s.target() + by, s.velocity(t));
        }
    }
    fn add(&mut self, desk: i32, now: f64) {
        if !self.strip.insert(desk) {
            return;
        }
        let index = self.slot(desk);
        if index as f64 <= self.position(now).round() {
            self.shift(1., now);
        }
    }
    fn settle(&mut self, now: f64, from: f64, target: f64, v: f64, response: f64) {
        self.spring = motion::settling_spring(now, from, target, v, response);
        self.motion = Motion::Spring;
        self.fingers.clear();
        self.coast = None;
        self.anim_start = now;
        self.finished = false;
    }
    fn settled(&self, now: f64, d: f64, scale: f64) -> bool {
        match self.motion {
            Motion::Tween => now - self.anim_start >= self.anim.2,
            Motion::Spring => {
                let pixels = d * scale.max(1.);
                (self.spring.value(now) - self.spring.target()).abs() * pixels < 0.5
                    && self.spring.velocity(now).abs() * pixels < 60.
            }
            _ => false,
        }
    }
    fn flick(&self, p: f64, v: f64) -> i32 {
        let x = if v >= 0.5 {
            p.floor() + 1.
        } else if v <= -0.5 {
            p.ceil() - 1.
        } else {
            p.round()
        };
        (x as i32).clamp(0, self.strip.len() as i32 - 1)
    }
    fn update_coast(&mut self) {
        self.coast = None;
        let Some(v) = self.fingers.recent_velocity().filter(|v| v.abs() >= 0.5) else {
            return;
        };
        let end = self.fingers.prediction_end();
        let p = self.finger_position(end);
        if p < 0. || p > self.last() {
            return;
        }
        self.coast_start = end + FingerTrack::RESAMPLE_LATENCY_MS;
        self.coast = Some(motion::settling_spring(
            self.coast_start,
            p,
            self.flick(p, v) as f64,
            v,
            0.4,
        ));
    }
    fn track(&mut self, delta: f64, t: f64, now: f64) -> Option<i32> {
        if self.strip.is_empty() {
            return None;
        }
        let coasted = self.motion == Motion::Tracking
            && self.coast.is_some()
            && t > self.coast_start - FingerTrack::RESAMPLE_LATENCY_MS
                + FingerTrack::RESAMPLE_MAX_PREDICTION_MS;
        if self.motion != Motion::Tracking || coasted {
            self.pos = self.pulled(self.position(now));
            self.motion = Motion::Tracking;
            self.fingers.clear();
            self.coast = None;
            self.anim_start = -1.;
            self.finished = false;
        }
        self.pos -= delta;
        self.fingers.add(t, self.pos);
        self.update_coast();
        let last = self.last();
        self.edge = self.pos < 0. || self.pos > last;
        if delta == 0. || self.capture.is_some() {
            return None;
        }
        let left = delta < 0.;
        let threshold = 40. / self.distance(self.width);
        if (if left { last - self.pos } else { self.pos }) >= threshold {
            return None;
        }
        let i = self.pos.round().clamp(0., last) as usize;
        let d = self.strip.iter().nth(i)? + if left { 1 } else { -1 };
        (d >= 0 && d < self.desks && !self.strip.contains(&d)).then_some(d)
    }
    fn end_swipe(&mut self, t: f64, now: f64) -> i32 {
        if self.strip.is_empty() {
            return self.ending;
        }
        if let Some(s) = self.coast.filter(|_| self.motion == Motion::Tracking) {
            self.spring = s;
            self.motion = Motion::Spring;
            self.fingers.clear();
            self.coast = None;
            self.anim_start = self.coast_start;
            self.finished = false;
        } else {
            let mut v = if self.motion == Motion::Tracking {
                self.fingers.release_velocity(t)
            } else {
                0.
            };
            let p = self.position(now);
            if (p < 0. && v < 0.) || (p > self.last() && v > 0.) {
                v = 0.
            }
            self.settle(now, p, self.flick(p, v) as f64, v, 0.4);
        }
        let mut slot = self.spring.target().round() as usize;
        if let Some(p) = self
            .capture
            .filter(|p| self.strip.iter().nth(slot) != Some(p))
        {
            self.capture = None;
            self.pending.clear();
            for f in self.frames.values_mut() {
                f.remove(&p);
            }
            let i = self.slot(p) as usize;
            self.strip.remove(&p);
            if i < slot {
                self.shift(-1., now);
                slot -= 1;
            }
        }
        self.ending = *self.strip.iter().nth(slot).unwrap();
        self.ending
    }
}
pub struct DeskSwitchNode {
    clock: Box<dyn Fn() -> i64>,
    s: RefCell<State>,
    // A same-index replacement is still a new capture request.
    generation: Cell<u64>,
    ending_cb: RefCell<Option<Rc<dyn Fn()>>>,
    finished_cb: RefCell<Option<Rc<dyn Fn()>>>,
}
impl DeskSwitchNode {
    pub fn create(clock: Option<Box<dyn Fn() -> i64>>) -> Node {
        Node::with_behavior(
            "desk-switch",
            Rc::new(Self {
                clock: clock.unwrap_or_else(|| Box::new(|| (monotonic_now() / 1_000_000) as i64)),
                s: RefCell::new(State {
                    starting: -1,
                    ending: -1,
                    anim_start: -1.,
                    ..Default::default()
                }),
                generation: Cell::new(0),
                ending_cb: Default::default(),
                finished_cb: Default::default(),
            }),
        )
    }
    fn now(&self) -> f64 {
        (self.clock)() as f64
    }
    pub fn start(
        &self,
        n: &NodeView,
        kind: SwitchType,
        desks: i32,
        start: i32,
        end: i32,
        frames: DeskFrames,
        width: i32,
    ) {
        self.stop(n);
        let mut s = self.s.borrow_mut();
        s.kind = kind;
        s.desks = desks;
        s.starting = start;
        s.ending = end;
        s.width = width.max(1);
        for (id, t) in frames {
            if let Some(t) = t {
                t.metadata().content_opaque.set(true);
                s.frames
                    .entry(id)
                    .or_default()
                    .insert(start, Some(Rc::from(t)));
            }
        }
        s.strip.insert(start);
        drop(s);
        n.notify_changed();
    }
    pub fn start_removal(
        &self,
        n: &NodeView,
        desks: i32,
        removed: i32,
        end: i32,
        frames: DeskFrames,
        outputs: BTreeSet<String>,
        width: i32,
    ) {
        self.stop(n);
        let mut s = self.s.borrow_mut();
        s.kind = SwitchType::Quick;
        s.desks = desks;
        s.starting = removed;
        s.ending = end;
        s.width = width.max(1);
        for id in outputs {
            s.frames.entry(id).or_default();
        }
        s.still = frames
            .into_iter()
            .filter_map(|(id, t)| Some((id, Rc::from(t?))))
            .collect();
        s.strip.insert(removed);
        drop(s);
        n.notify_changed();
    }
    pub fn take_ending_screenshot(&self, n: &NodeView, desk: i32) {
        self.generation.set(self.generation.get().wrapping_add(1));
        let mut s = self.s.borrow_mut();
        s.ending = desk;
        s.add(desk, self.now());
        for frames in s.frames.values_mut() {
            frames.remove(&desk);
        }
        s.capture = Some(desk);
        s.pending.clear();
        drop(s);
        n.notify_changed();
    }
    pub fn start_animation(&self, n: &NodeView) {
        let now = self.now();
        let mut s = self.s.borrow_mut();
        let from = s.position(now);
        let to = s.slot(s.ending) as f64;
        if s.kind == SwitchType::Continuous {
            let v = if s.motion == Motion::Spring {
                s.spring.velocity(now)
            } else {
                0.
            };
            s.settle(now, from, to, v, 0.5);
        } else {
            s.anim = (
                from,
                to,
                scaled(if s.kind == SwitchType::Glide {
                    320.
                } else {
                    150.
                }),
            );
            s.motion = Motion::Tween;
            s.pos = from;
            s.anim_start = now;
            s.finished = false;
        }
        drop(s);
        n.notify_changed();
    }
    pub fn replace_animation(&self, end: i32) -> bool {
        // A cached replacement can advance without taking another screenshot.
        // Fence both posted phase callbacks even in that case.
        self.generation.set(self.generation.get().wrapping_add(1));
        let mut s = self.s.borrow_mut();
        s.starting = s.ending;
        s.ending = end;
        !s.strip.contains(&end) || s.frames.values().any(|f| !f.contains_key(&end))
    }
    pub fn update_swipe_animation(&self, n: &NodeView, delta: f64, t: f64) -> Option<i32> {
        let d = self.s.borrow_mut().track(delta, t, self.now());
        n.notify_changed();
        d
    }
    pub fn end_swipe_animation(&self, n: &NodeView, t: f64) -> i32 {
        let mut s = self.s.borrow_mut();
        let before = (s.capture, s.ending);
        let d = s.end_swipe(t, self.now());
        if before != (s.capture, s.ending) {
            self.generation.set(self.generation.get().wrapping_add(1));
        }
        drop(s);
        n.notify_changed();
        d
    }
    pub fn most_visible_desk(&self) -> i32 {
        let s = self.s.borrow();
        if s.strip.is_empty() {
            return s.ending;
        }
        *s.strip
            .iter()
            .nth(s.position(self.now()).round().clamp(0., s.last()) as usize)
            .unwrap()
    }
    pub fn ending_screenshot_taken(&self) -> bool {
        self.s.borrow().capture.is_none()
    }
    /// Identity of the current transition/capture request, including
    /// same-index replacements and terminal retirement.
    pub fn transition_generation(&self) -> u64 {
        self.generation.get()
    }
    pub fn ending_desk(&self) -> i32 {
        self.s.borrow().ending
    }
    pub fn is_active(&self) -> bool {
        self.s.borrow().active()
    }
    pub fn is_tracking(&self) -> bool {
        self.s.borrow().motion == Motion::Tracking
    }
    pub fn is_animating(&self) -> bool {
        self.s.borrow().animating()
    }
    pub fn reached_edge(&self) -> bool {
        self.s.borrow().edge
    }
    pub fn slot_distance(&self, w: i32) -> f64 {
        self.s.borrow().distance(w)
    }
    pub fn set_ending_screenshot_callback(&self, f: Option<Rc<dyn Fn()>>) {
        self.ending_cb.replace(f);
    }
    pub fn set_finished_callback(&self, f: Option<Rc<dyn Fn()>>) {
        self.finished_cb.replace(f);
    }
    pub fn hit_the_wall(&self, n: &NodeView, left: bool, frames: DeskFrames, width: i32) {
        self.stop(n);
        let mut s = self.s.borrow_mut();
        s.width = width.max(1);
        for (id, t) in frames {
            if let Some(t) = t {
                t.metadata().content_opaque.set(true);
                s.frames.entry(id).or_default().insert(0, Some(Rc::from(t)));
            }
        }
        if s.frames.is_empty() {
            return;
        }
        s.wall = Some(left);
        s.anim_start = self.now();
        s.finished = false;
        drop(s);
        n.notify_changed();
    }
    pub fn stop(&self, n: &NodeView) {
        self.generation.set(self.generation.get().wrapping_add(1));
        let mut s = self.s.borrow_mut();
        let active = s.active();
        *s = State {
            kind: s.kind,
            desks: s.desks,
            starting: s.starting,
            ending: s.ending,
            width: s.width,
            anim_start: -1.,
            ..Default::default()
        };
        drop(s);
        if active {
            n.notify_changed();
        }
    }
    pub fn paint_covered_content(&self, n: &NodeView, r: &mut dyn Renderer) {
        r.clear(Color::default());
        let Some(kids) = n.parent().and_then(|p| p.with(NodeView::children)) else {
            return;
        };
        let end = kids
            .iter()
            .position(|v| *v == n.reference())
            .unwrap_or(kids.len());
        let start = kids[..end]
            .iter()
            .rposition(|v| {
                v.with(|k| k.is_visible() && k.occludes_output(r))
                    .unwrap_or(false)
            })
            .unwrap_or(0);
        for k in &kids[start..end] {
            k.with(|k| k.render(r));
        }
    }
    fn commit_capture(
        &self,
        output: &str,
        generation: u64,
        desk: i32,
        texture: Option<Rc<dyn Texture>>,
    ) {
        if self.generation.get() != generation {
            return;
        }
        let mut s = self.s.borrow_mut();
        if s.capture != Some(desk) {
            return;
        }
        let Some(f) = s.frames.get_mut(output) else {
            return;
        };
        f.insert(desk, texture);
        s.pending.remove(output);
        let done = s.frames.values().all(|f| f.contains_key(&desk));
        if done {
            s.capture = None;
        }
        drop(s);
        if done {
            let cb = self.ending_cb.borrow().clone();
            if let Some(f) = cb {
                f();
            }
        }
    }
    fn take_frame(&self, n: &NodeView, r: &mut dyn Renderer, viewport: Rect) {
        if r.state().capturing {
            return;
        }
        let output = r.state().output_context().output_id.clone();
        let generation = self.generation.get();
        let (desk, pending) = {
            let s = self.s.borrow();
            let Some(d) = s.capture else { return };
            if s.frames.get(&output).is_none_or(|f| f.contains_key(&d)) {
                return;
            }
            (d, s.pending.get(&output).cloned())
        };
        if let Some(texture) = pending {
            match r.local_texture_version(texture.as_ref()) {
                LocalTextureVersion::SubmittedReusable => {
                    self.commit_capture(&output, generation, desk, Some(texture));
                    return;
                }
                LocalTextureVersion::CurrentRecording => {
                    // The issuing graph can sample its own producer, but this
                    // does not complete any output or the desk phase.
                    n.notify_changed();
                    return;
                }
                LocalTextureVersion::Unavailable => {
                    // The old candidate never became reusable. This output is
                    // still in this exact capture request: the WM has not
                    // been told that it can advance to a different desk.
                    self.s.borrow_mut().pending.remove(&output);
                }
            }
        }
        let mut tex = None;
        let ok = r.render_to_texture(&mut tex, viewport, viewport, &mut |r| {
            self.paint_covered_content(n, r)
        });
        if self.generation.get() != generation {
            return;
        }
        if let Some(tex) = tex.filter(|_| ok) {
            tex.metadata().content_opaque.set(true);
            let texture: Rc<dyn Texture> = Rc::from(tex);
            match r.local_texture_version(texture.as_ref()) {
                LocalTextureVersion::SubmittedReusable => {
                    self.commit_capture(&output, generation, desk, Some(texture));
                    return;
                }
                LocalTextureVersion::CurrentRecording => {
                    let mut s = self.s.borrow_mut();
                    if s.capture == Some(desk) && s.frames.contains_key(&output) {
                        s.pending.insert(output, texture);
                    }
                }
                LocalTextureVersion::Unavailable => {}
            }
        } else if !r.local_texture_proof_deferred() {
            // Original synchronous backend's explicit failed-capture fallback.
            self.commit_capture(&output, generation, desk, None);
            return;
        }
        // Rendering failure or a deferred producer is not a completed
        // screenshot. Wake an actual next frame while the phase is pending;
        // the controller retains its existing bounded timeout.
        n.notify_changed();
    }
    fn unusable_committed_frame(&self, r: &dyn Renderer) -> bool {
        let output = &r.state().output_context().output_id;
        let s = self.s.borrow();
        s.frames
            .get(output)
            .into_iter()
            .flat_map(|frames| frames.values().flatten())
            .chain(s.still.get(output))
            .any(|texture| !r.can_reuse_texture(texture.as_ref()))
    }
    fn render_strip(&self, r: &mut dyn Renderer, v: Rect, now: f64) {
        let ctx = r.state().output_context().clone();
        let s = self.s.borrow();
        let Some(frames) = s.frames.get(&ctx.output_id) else {
            return;
        };
        let dist = s.distance(v.width());
        let cur = s.position(now);
        let x = v.x() as f64;
        let y = v.y() as f64;
        let w = v.width() as f64;
        let h = v.height() as f64;
        let ending_alpha = if s.kind != SwitchType::Quick {
            1.
        } else if s.motion == Motion::Tween {
            tween(0., ((now - s.anim_start) / scaled(100.)).clamp(0., 1.)) as f32
        } else {
            0.
        };
        let mut draws = Vec::new();
        let mut place = |slot: usize, desk: i32| {
            let frame = frames.get(&desk).and_then(Option::as_ref).or_else(|| {
                (s.capture == Some(desk))
                    .then(|| s.pending.get(&ctx.output_id))
                    .flatten()
            });
            if let Some(f) = frame.filter(|f| r.can_reuse_texture(f.as_ref())) {
                let rect = RectF::new(x + snap((slot as f64 - cur) * dist, ctx.scale), y, w, h);
                if rect.intersects(RectF::new(x, y, w, h)) {
                    let a = if s.kind == SwitchType::Quick && desk == s.ending && desk != s.starting
                    {
                        ending_alpha
                    } else {
                        1.
                    };
                    draws.push((f.clone(), rect, a));
                }
            }
        };
        let mut end = None;
        for (slot, &desk) in s.strip.iter().enumerate() {
            if desk == s.ending {
                end = Some(slot);
            } else {
                place(slot, desk);
            }
        }
        if let Some(slot) = end {
            place(slot, s.ending);
        }
        let still = s
            .still
            .get(&ctx.output_id)
            .filter(|f| r.can_reuse_texture(f.as_ref()))
            .cloned();
        drop(s);
        let mut covered: Vec<_> = draws
            .iter()
            .filter(|(_, _, a)| *a >= 1.)
            .map(|(_, v, _)| (v.x(), v.x() + v.width()))
            .collect();
        covered.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
        let mut at = x;
        for (left, right) in covered {
            if left > at {
                r.fill_rect_f(RectF::new(at, y, left - at, h), Color::default());
            }
            at = at.max(right);
        }
        if at < x + w {
            r.fill_rect_f(RectF::new(at, y, x + w - at, h), Color::default());
        }
        for (f, rect, a) in draws {
            r.draw_texture_f(f.as_ref(), rect, a);
        }
        if let Some(f) = still {
            r.draw_texture(f.as_ref(), v, 1.);
        }
    }
    fn render_wall(&self, r: &mut dyn Renderer, v: Rect, now: f64) {
        let ctx = r.state().output_context().clone();
        let s = self.s.borrow();
        let Some(f) = s
            .frames
            .get(&ctx.output_id)
            .and_then(|f| f.get(&0))
            .cloned()
        else {
            return;
        };
        let t = ((now - s.anim_start) / scaled(150.)).clamp(0., 2.);
        let amount = if t < 1. {
            1. - (1. - t).powi(2)
        } else {
            1. - (t - 1.).powi(2)
        };
        let x = v.x() as f64;
        let y = v.y() as f64;
        let w = v.width() as f64;
        let h = v.height() as f64;
        let offset = snap(
            0.1 * w * if s.wall == Some(true) { 1. } else { -1. } * amount,
            ctx.scale,
        );
        drop(s);
        if f.is_none() || offset != 0. {
            let uncovered = if f.is_none() {
                RectF::new(x, y, w, h)
            } else if offset > 0. {
                RectF::new(x, y, offset, h)
            } else {
                RectF::new(x + w + offset, y, -offset, h)
            };
            r.fill_rect_f(uncovered, Color::default());
        }
        if let Some(f) = f {
            r.draw_texture_f(f.as_ref(), RectF::new(x + offset, y, w, h), 1.);
        }
    }
}
impl NodeBehavior for DeskSwitchNode {
    fn render(&self, n: &NodeView, r: &mut dyn Renderer) {
        if !self.is_active() || !n.is_visible() {
            return;
        }
        let now = if r.state().frame_time >= 0. {
            r.state().frame_time
        } else {
            self.now()
        };
        let ctx = r.state().output_context().clone();
        let viewport = if ctx.logical_viewport.is_empty() {
            n.absolute_geometry()
        } else {
            ctx.logical_viewport
        };
        if self.unusable_committed_frame(r) {
            if !r.state().capturing {
                // A proved old-desk image can become incompatible after
                // output/device retirement. Never recapture that historical
                // desk from the currently active scene. Terminate the visual
                // effect, not the ending-screenshot proof; the distinct
                // finished callback retires the WM animation/timeout.
                let already_finished = self.s.borrow().finished;
                let cb = self.finished_cb.borrow().clone();
                let stopped_generation = self.generation.get().wrapping_add(1);
                self.stop(n);
                // stop notifies observers. If scheduling synchronously
                // replaced the owner, never deliver this old terminal event
                // to the replacement generation or callback.
                if !already_finished
                    && self.generation.get() == stopped_generation
                    && let Some(cb) = cb
                {
                    cb();
                }
            }
            return;
        }
        let wall = self.s.borrow().wall.is_some();
        let generation = self.generation.get();
        if wall {
            self.render_wall(r, viewport, now);
        } else {
            self.take_frame(n, r, viewport);
            if self.generation.get() != generation {
                return;
            }
            self.render_strip(r, viewport, now);
        }
        if r.state().capturing {
            return;
        }
        let mut s = self.s.borrow_mut();
        let (notify, finish) = if wall {
            let done = now - s.anim_start >= 2. * scaled(150.);
            (!done, done && !s.finished)
        } else if s.motion == Motion::Tracking {
            let px = s.distance(viewport.width()) * ctx.scale.max(1.);
            (
                s.coast.is_some_and(|c| {
                    (c.value(now) - c.target()).abs() * px >= 0.5
                        || c.velocity(now).abs() * px >= 60.
                }) || s.fingers.is_catching_up(now),
                false,
            )
        } else if s.animating() {
            let done = s.settled(now, s.distance(viewport.width()), ctx.scale);
            (!done, done)
        } else {
            (false, false)
        };
        // Gesture motion can settle while a requested desk image is still
        // unissued. The old phase must not retire before proof.
        let finish = finish && s.capture.is_none();
        if finish {
            s.finished = true;
        }
        drop(s);
        if finish {
            let cb = self.finished_cb.borrow().clone();
            if let Some(cb) = cb {
                cb();
            }
        } else if notify {
            n.notify_changed();
        }
    }
    fn content(&self) -> Content {
        if self.is_active() {
            Content::Opaque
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
    fn occludes_output(&self, _: &NodeView, r: &dyn Renderer) -> bool {
        if self.unusable_committed_frame(r) {
            return false;
        }
        let s = self.s.borrow();
        s.frames
            .get(&r.state().output_context().output_id)
            .is_some_and(|f| s.wall.is_none() || f.contains_key(&0))
    }
    fn release_render_resources(&self, n: &NodeView) {
        self.generation.set(self.generation.get().wrapping_add(1));
        let mut s = self.s.borrow_mut();
        s.frames.clear();
        s.still.clear();
        s.pending.clear();
        drop(s);
        for c in n.children() {
            c.with(NodeView::release_render_resources);
        }
    }
}
