// Copyright 2020 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: ash/wm/desks/desk_animation_base.cc and desk_animation_impl.cc
// Revision: 8abbac30b9cf2fe976422c58c000c94685648b65
use super::{DesksController, DesksSwitchSource};
use crate::{
    compositor::sub_surface::SurfaceHierarchy as Tree,
    render::renderer::{Color, Renderer},
    scene::{
        animation_types::DeskFrames,
        desk_switch_node::{DeskSwitchNode, SwitchType},
        node::{NodeRef, NodeView},
        slide_out_node::SlideOutNode,
    },
    wm::window::{Window, WindowHost},
};
use lawn_toolkit::base::timer::Timer;
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};
pub type Screenshotter = Rc<dyn Fn(&mut dyn FnMut(&mut dyn Renderer)) -> DeskFrames>;
pub(crate) type TreeScreenshotter =
    Rc<dyn Fn(&mut Tree, &mut dyn FnMut(&mut dyn Renderer)) -> DeskFrames>;
#[derive(Default)]
pub(super) struct AnimationState {
    node: RefCell<Option<NodeRef>>,
    move_node: RefCell<Option<NodeRef>>,
    capture: RefCell<Option<TreeScreenshotter>>,
    active: RefCell<Option<Rc<DeskAnimation>>>,
}
#[derive(Clone, Copy)]
enum Operation {
    Activate {
        start: i32,
        source: DesksSwitchSource,
        update: bool,
    },
    Remove {
        index: i32,
    },
}
pub struct DeskAnimation {
    controller: Weak<DesksController>,
    node: Option<NodeRef>,
    operation: Operation,
    ending: Cell<i32>,
    chosen: Cell<i32>,
    finished: Cell<bool>,
    timeout: Rc<Timer>,
}
impl DeskAnimation {
    pub const ENDING_SCREENSHOT_TIMEOUT_MS: u64 = 500;
    pub fn ending_desk_index(&self) -> i32 {
        self.ending.get()
    }
    pub fn chosen_desk_index(&self) -> i32 {
        self.chosen.get()
    }
    fn continuous(&self) -> bool {
        matches!(
            self.operation,
            Operation::Activate {
                source: DesksSwitchSource::DeskSwitchTouchpad,
                ..
            }
        )
    }
    fn is_current(&self) -> bool {
        !self.finished.get()
            && self
                .controller
                .upgrade()
                .and_then(|c| c.animation())
                .is_some_and(|a| std::ptr::eq(a.as_ref(), self))
    }
    /// Timeout debt is distinct from a completed capture. The original
    /// controller must also retire if its exact weak visual node vanished;
    /// encode that absence separately so a new node/request cannot inherit it.
    fn pending_timeout_receipt(&self) -> Option<Option<u64>> {
        match self
            .with_node(|s, _| (!s.ending_screenshot_taken()).then(|| s.transition_generation()))
        {
            Some(Some(generation)) => Some(Some(generation)),
            Some(None) => None,
            None => Some(None),
        }
    }
    fn with_node<T>(&self, f: impl FnOnce(&DeskSwitchNode, &NodeView) -> T) -> Option<T> {
        self.node
            .as_ref()?
            .with(|n| n.behavior::<DeskSwitchNode>().map(|s| f(&s, n)))?
    }
    fn start(c: &DesksController, t: &mut Tree, operation: Operation, end: i32) {
        let Some(m) = c.manager.upgrade() else { return };
        let timer = Timer::new(m.event_loop());
        timer.set_single_shot(true);
        timer.set_interval(Duration::from_millis(Self::ENDING_SCREENSHOT_TIMEOUT_MS));
        let a = Rc::new(Self {
            controller: c.this.clone(),
            node: c.anim.node.borrow().clone(),
            operation,
            ending: Cell::new(end),
            chosen: Cell::new(match operation {
                Operation::Activate {
                    start,
                    source: DesksSwitchSource::DeskSwitchTouchpad,
                    ..
                } => start,
                _ => -1,
            }),
            finished: Cell::new(false),
            timeout: timer.clone(),
        });
        let weak = Rc::downgrade(&a);
        let dispatcher = m.surface_dispatcher();
        timer.on_timeout(move |_| {
            let Some(receipt) = weak
                .upgrade()
                .filter(|a| a.is_current())
                .and_then(|a| a.pending_timeout_receipt())
            else {
                return;
            };
            let w = weak.clone();
            dispatcher.mutate_when_idle(move |t| {
                if let Some(a) = w.upgrade().filter(|a| {
                    a.is_current() && {
                        let current = a.pending_timeout_receipt();
                        // The exact weak visual node may disappear between
                        // timeout delivery and release of the tree lease.
                        // It cannot resurrect under the same NodeRef.
                        current == Some(receipt) || current == Some(None)
                    }
                }) {
                    a.finish(t, true);
                }
            });
        });
        c.anim.active.replace(Some(a.clone()));
        c.notify(|o| o.on_desk_switch_animation_launching());
        let active = a
            .with_node(|s, n| {
                let width = m.output_for_new_window().width();
                let count = c.desks().len() as i32;
                match operation {
                    Operation::Activate { start, source, .. } => {
                        let frames = c.screenshots(t, &mut |r| s.paint_covered_content(n, r));
                        if frames.is_empty() {
                            return false;
                        }
                        n.set_geometry(m.output_bounds());
                        let kind = match source {
                            DesksSwitchSource::DeskSwitchTouchpad
                            | DesksSwitchSource::DeskSwitchShortcut => SwitchType::Continuous,
                            DesksSwitchSource::MiniViewButton => SwitchType::Glide,
                            _ => SwitchType::Quick,
                        };
                        s.start(n, kind, count, start, end, frames, width);
                    }
                    Operation::Remove { index } => {
                        let Some(removed) = c.desk_at(index) else {
                            return false;
                        };
                        let still = c.window_screenshots(t, |w| {
                            c.desk_of(w).is_some_and(|d| d.id() == removed.id())
                        });
                        if still.is_empty() {
                            return false;
                        }
                        let outputs = still.keys().cloned().collect();
                        n.set_geometry(m.output_bounds());
                        s.start_removal(n, count, index, end, still, outputs, width);
                    }
                }
                s.is_active()
            })
            .unwrap_or(false);
        if !active {
            a.finish(t, true);
            return;
        }
        a.with_node(|s, _| {
            let w = Rc::downgrade(&a);
            let mw = Rc::downgrade(&m);
            s.set_ending_screenshot_callback(Some(Rc::new(move || {
                let Some(generation) = w.upgrade().filter(|a| a.is_current()).and_then(|a| {
                    a.with_node(|s, _| {
                        s.ending_screenshot_taken()
                            .then(|| s.transition_generation())
                    })
                    .flatten()
                }) else {
                    return;
                };
                if let Some(m) = mw.upgrade() {
                    let w = w.clone();
                    m.run_later(
                        Duration::ZERO,
                        Box::new(move |_| {
                            if let Some(a) = w.upgrade().filter(|a| {
                                a.is_current()
                                    && a.with_node(|s, _| {
                                        s.transition_generation() == generation
                                            && s.ending_screenshot_taken()
                                    }) == Some(true)
                            }) {
                                a.captured();
                            }
                        }),
                    );
                }
            })));
            let w = Rc::downgrade(&a);
            let mw = Rc::downgrade(&m);
            s.set_finished_callback(Some(Rc::new(move || {
                let Some(generation) = w
                    .upgrade()
                    .filter(|a| a.is_current())
                    .and_then(|a| a.with_node(|s, _| s.transition_generation()))
                else {
                    return;
                };
                if let Some(m) = mw.upgrade() {
                    let w = w.clone();
                    m.run_later(
                        Duration::ZERO,
                        Box::new(move |t| {
                            if let Some(a) = w.upgrade().filter(|a| {
                                a.is_current()
                                    && a.with_node(|s, _| {
                                        s.transition_generation() == generation
                                            && !s.is_animating()
                                            && !s.is_tracking()
                                    }) == Some(true)
                            }) {
                                a.finish(t, false);
                            }
                        }),
                    );
                }
            })));
        });
        a.prepare(t, end);
        a.capture(end);
    }
    fn prepare(&self, t: &mut Tree, index: i32) {
        let Some(c) = self.controller.upgrade() else {
            return;
        };
        if let Some(d) = c.desk_at(index) {
            c.activate_internal(
                t,
                &d,
                matches!(self.operation, Operation::Activate { update: true, .. }),
            );
        }
    }
    fn capture(&self, desk: i32) {
        self.with_node(|s, n| s.take_ending_screenshot(n, desk));
        let _ = self.timeout.start();
    }
    fn captured(&self) {
        self.timeout.stop();
        if !self.continuous() {
            self.with_node(|s, n| s.start_animation(n));
        }
    }
    fn release(&self, c: &DesksController) {
        self.timeout.stop();
        self.with_node(|s, n| {
            s.set_ending_screenshot_callback(None);
            s.set_finished_callback(None);
            s.stop(n);
        });
        c.notify(|o| o.on_desk_switch_animation_finished());
    }
    pub fn finish_now(&self, t: &mut Tree) {
        self.finish(t, true);
    }
    fn finish(&self, t: &mut Tree, now: bool) {
        if self.finished.replace(true) {
            return;
        }
        let Some(c) = self.controller.upgrade() else {
            return;
        };
        self.timeout.stop();
        if now {
            self.release(&c);
        }
        match self.operation {
            Operation::Activate { .. } => self.prepare(t, self.ending.get()),
            Operation::Remove { index } => {
                if let Some(d) = c.desk_at(index) {
                    let switched = d.id() != c.active_desk().id();
                    c.remove_internal(t, &d, switched);
                }
            }
        }
        if !now {
            self.release(&c);
        }
        if c.animation()
            .is_some_and(|a| std::ptr::eq(a.as_ref(), self))
        {
            c.anim.active.replace(None);
        }
    }
    fn replace(&self, t: &mut Tree, left: bool, src: DesksSwitchSource) -> bool {
        let Operation::Activate { source, .. } = self.operation else {
            return false;
        };
        if source != src {
            return false;
        }
        if self.continuous() {
            self.chosen.set(self.ending.get());
            return true;
        }
        if self.with_node(|s, _| s.ending_screenshot_taken()) != Some(true) {
            return false;
        }
        let end = self.ending.get() + if left { -1 } else { 1 };
        if self
            .controller
            .upgrade()
            .and_then(|c| c.desk_at(end))
            .is_none()
        {
            return false;
        }
        self.ending.set(end);
        if self.with_node(|s, _| s.replace_animation(end)) == Some(false) {
            self.captured();
        } else {
            self.prepare(t, end);
            self.capture(end);
        }
        true
    }
    fn update_swipe(&self, t: &mut Tree, delta: f64, time: f64) {
        if !self.continuous() {
            return;
        }
        if let Some(end) = self
            .with_node(|s, n| s.update_swipe_animation(n, delta, time))
            .flatten()
        {
            self.ending.set(end);
            self.prepare(t, end);
            self.capture(end);
        }
    }
    fn end_swipe(&self, t: &mut Tree, time: f64) -> bool {
        if !self.continuous() {
            return false;
        }
        if let Some(end) = self.with_node(|s, n| s.end_swipe_animation(n, time)) {
            self.ending.set(end);
            self.chosen.set(-1);
            if self.with_node(|s, _| s.ending_screenshot_taken()) == Some(true) {
                self.timeout.stop();
            }
            self.prepare(t, end);
        }
        true
    }
}
impl DesksController {
    pub fn animation(&self) -> Option<Rc<DeskAnimation>> {
        self.anim.active.borrow().clone()
    }
    pub fn set_switch_node(&self, n: Option<NodeRef>) {
        self.anim.node.replace(n);
    }
    pub fn set_window_move_node(&self, n: Option<NodeRef>) {
        self.anim.move_node.replace(n);
    }
    /// Preserve the original injected test/host callback. Native capture
    /// gets the existing tree explicitly so direct-scanout uploads may be
    /// prepared without borrowing the hierarchy a second time.
    pub fn set_screenshotter(&self, s: Option<Screenshotter>) {
        self.set_tree_screenshotter(s.map(|capture| {
            Rc::new(move |_: &mut Tree, paint: &mut dyn FnMut(&mut dyn Renderer)| capture(paint))
                as TreeScreenshotter
        }));
    }
    pub(crate) fn set_tree_screenshotter(&self, s: Option<TreeScreenshotter>) {
        self.anim.capture.replace(s);
    }
    fn screenshots(&self, tree: &mut Tree, paint: &mut dyn FnMut(&mut dyn Renderer)) -> DeskFrames {
        let cap = self.anim.capture.borrow().clone();
        cap.map(|c| c(tree, paint)).unwrap_or_default()
    }
    fn window_screenshots(&self, tree: &mut Tree, filter: impl Fn(&Window) -> bool) -> DeskFrames {
        let Some(m) = self.manager.upgrade() else {
            return Default::default();
        };
        let windows = m
            .windows()
            .into_iter()
            .filter(|w| w.is_visible() && filter(w))
            .collect::<Vec<_>>();
        self.screenshots(tree, &mut |r| {
            r.clear(Color {
                r: 0.,
                g: 0.,
                b: 0.,
                a: 0.,
            });
            for w in &windows {
                if let Some(n) = w.node() {
                    n.with(|n| n.render(r));
                }
            }
        })
    }
    pub(super) fn launch_activation(&self, t: &mut Tree, end: i32, src: DesksSwitchSource) {
        let active = self
            .manager
            .upgrade()
            .and_then(|m| m.activation().active_window());
        let update = src != DesksSwitchSource::WindowActivated
            && active.is_none_or(|w| self.desk_of(&w).is_some());
        DeskAnimation::start(
            self,
            t,
            Operation::Activate {
                start: self.active_desk_index(),
                source: src,
                update,
            },
            end,
        );
    }
    pub(super) fn launch_removal(&self, t: &mut Tree, index: i32) {
        DeskAnimation::start(
            self,
            t,
            Operation::Remove { index },
            if index > 0 { index - 1 } else { 1 },
        );
    }
    pub(super) fn replace_or_finish(
        &self,
        t: &mut Tree,
        left: bool,
        src: DesksSwitchSource,
    ) -> bool {
        if let Some(a) = self.animation() {
            if a.replace(t, left, src) {
                return true;
            }
            a.finish_now(t);
        }
        false
    }
    pub fn start_swipe_animation(&self, t: &mut Tree, left: bool) -> bool {
        if !self
            .manager
            .upgrade()
            .is_some_and(|m| m.allows_activation())
            || self.desks().len() < 2
        {
            return false;
        }
        let src = DesksSwitchSource::DeskSwitchTouchpad;
        if !self.replace_or_finish(t, left, src) {
            let target = if left {
                self.previous_desk()
            } else {
                self.next_desk()
            }
            .unwrap_or_else(|| self.active_desk());
            self.launch_activation(t, self.desk_index(&target), src);
        }
        true
    }
    pub fn update_swipe_animation(&self, t: &mut Tree, d: f64, time: f64) {
        if let Some(a) = self.animation() {
            a.update_swipe(t, d, time);
        }
    }
    pub fn end_swipe_animation(&self, t: &mut Tree, time: f64) {
        if let Some(a) = self.animation() {
            if a.end_swipe(t, time) {
                self.notify(|o| o.on_chosen_desk_changed());
            }
        }
    }
    pub fn perform_hit_the_wall_animation(&self, left: bool) {
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let weak = self.this.clone();
        manager.surface_dispatcher().mutate_when_idle(move |tree| {
            if let Some(this) = weak.upgrade() {
                this.perform_hit_the_wall_animation_in_tree(tree, left);
            }
        });
    }
    pub(crate) fn perform_hit_the_wall_animation_in_tree(&self, tree: &mut Tree, left: bool) {
        let (Some(m), Some(node)) = (self.manager.upgrade(), self.anim.node.borrow().clone())
        else {
            return;
        };
        node.with(|n| {
            let Some(s) = n.behavior::<DeskSwitchNode>().filter(|s| !s.is_active()) else {
                return;
            };
            let frames = self.screenshots(tree, &mut |r| s.paint_covered_content(n, r));
            if frames.is_empty() {
                return;
            }
            n.set_geometry(m.output_bounds());
            let owner = self.this.clone();
            s.set_finished_callback(Some(Rc::new(move || {
                let c = owner.clone();
                if let Some(m) = c.upgrade().and_then(|c| c.manager.upgrade()) {
                    m.run_later(
                        Duration::ZERO,
                        Box::new(move |_| {
                            if let Some(c) = c.upgrade().filter(|c| c.animation().is_none()) {
                                if let Some(node) = c.anim.node.borrow().clone() {
                                    node.with(|n| {
                                        if let Some(s) = n.behavior::<DeskSwitchNode>() {
                                            s.stop(n);
                                        }
                                    });
                                }
                            }
                        }),
                    );
                }
            })));
            s.hit_the_wall(n, left, frames, m.output_for_new_window().width());
        });
    }
    pub(super) fn perform_window_move(&self, tree: &mut Tree, w: &Window, left: bool) {
        let (Some(m), Some(overlay), Some(root)) = (
            self.manager.upgrade(),
            self.anim.move_node.borrow().clone(),
            self.transient_root(w),
        ) else {
            return;
        };
        if root.node().is_none() || !root.is_visible() {
            return;
        }
        let frames = self.window_screenshots(tree, |w| {
            self.transient_root(w).is_some_and(|p| p.id() == root.id())
        });
        overlay.with(|n| {
            n.set_geometry(m.output_bounds());
            SlideOutNode::slide_out(n, frames, root.bounds(), m.output_bounds_for(&root), left);
        });
    }
}
