// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Modelled on chromium/src/ash/wm/window_state.{h,cc}, base_state.* and
// default_state.* (revision 7acd40ddefff49c9d36144999aafdbb674dbd07a).
use super::{
    placement::adjust_bounds_to_ensure_minimum_visibility,
    types::{WindowStateType as StateType, center_pixel},
    window::Window,
    window_snap::{SnapType, can_snap_size, snap_bounds},
    wm_event::WmEvent,
};
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    scene::{
        animation_types::MinimizeEffect,
        window_animation::{AnimationType, WindowAnimation},
    },
};
use lawn_toolkit::{base::geometry::Rect, ui::bitmap::Bitmap};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};

fn restore_layer(t: StateType) -> u8 {
    match t {
        StateType::Normal => 0,
        StateType::PrimarySnapped | StateType::SecondarySnapped => 1,
        StateType::Maximized => 2,
        StateType::Fullscreen => 3,
        StateType::Minimized => 4,
    }
}
fn can_restore(current: StateType, previous: StateType) -> bool {
    restore_layer(current) > restore_layer(previous)
}
fn drawn_panel(panel: &Window, output: Rect) -> Rect {
    let mut bounds = panel.bounds();
    let reach = panel.edge_reach();
    if reach > 0 {
        if bounds.width() >= bounds.height() {
            if bounds.top() - output.top() < output.bottom() - bounds.bottom() {
                bounds.set_bottom(bounds.bottom().min(bounds.top() + reach));
            } else {
                bounds.set_top(bounds.top().max(bounds.bottom() - reach));
            }
        } else if bounds.left() - output.left() < output.right() - bounds.right() {
            bounds.set_right(bounds.right().min(bounds.left() + reach));
        } else {
            bounds.set_left(bounds.left().max(bounds.right() - reach));
        }
    }
    let o = panel.presentation_offset_target();
    bounds.translated(o.x, o.y)
}
pub struct WindowState {
    window: Weak<Window>,
    kind: Cell<StateType>,
    restore_bounds: Cell<Option<Rect>>,
    restore_history: RefCell<Vec<StateType>>,
}
impl WindowState {
    pub(super) fn new(window: Weak<Window>) -> Self {
        Self {
            window,
            kind: Cell::new(StateType::Normal),
            restore_bounds: Cell::new(None),
            restore_history: RefCell::default(),
        }
    }
    pub fn window(&self) -> Option<Rc<Window>> {
        self.window.upgrade()
    }
    pub fn state_type(&self) -> StateType {
        self.kind.get()
    }
    pub fn is_normal(&self) -> bool {
        self.state_type() == StateType::Normal
    }
    pub fn is_maximized(&self) -> bool {
        self.state_type() == StateType::Maximized
    }
    pub fn is_fullscreen(&self) -> bool {
        self.state_type() == StateType::Fullscreen
    }
    pub fn is_minimized(&self) -> bool {
        self.state_type() == StateType::Minimized
    }
    pub fn is_snapped(&self) -> bool {
        self.state_type().is_snapped()
    }
    pub fn has_restore_bounds(&self) -> bool {
        self.restore_bounds.get().is_some()
    }
    pub fn restore_bounds(&self) -> Rect {
        self.restore_bounds.get().unwrap_or_default()
    }
    pub fn set_restore_bounds(&self, bounds: Rect) {
        self.restore_bounds.set(Some(bounds));
    }
    pub fn clear_restore_bounds(&self) {
        self.restore_bounds.set(None);
    }
    pub fn save_current_bounds_for_restore(&self) {
        if let Some(w) = self.window.upgrade() {
            self.set_restore_bounds(w.bounds());
        }
    }
    pub fn can_snap(&self) -> bool {
        self.window.upgrade().is_some_and(|w| {
            w.is_resizable()
                && w.host().is_some_and(|h| {
                    can_snap_size(w.minimum_outer_size(), h.work_area_for(&w, None))
                })
        })
    }
    fn can_enter_state(&self, next: StateType) -> bool {
        if next == StateType::Maximized {
            return self.window.upgrade().is_some_and(|w| w.is_resizable());
        }
        !next.is_snapped() || self.can_snap()
    }
    pub fn restore_state_type(&self) -> StateType {
        let history = self.restore_history.borrow().clone();
        history
            .iter()
            .rev()
            .copied()
            .find(|t| self.can_enter_state(*t))
            .unwrap_or(StateType::Normal)
    }
    pub fn on_event(&self, tree: &mut SurfaceHierarchy, event: WmEvent) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        if w.is_popup() || w.is_retired() || w.role() == super::types::WindowRole::Layer {
            return;
        }
        let next = match event {
            WmEvent::Normal => StateType::Normal,
            WmEvent::Maximize => StateType::Maximized,
            WmEvent::Minimize => StateType::Minimized,
            WmEvent::Fullscreen => StateType::Fullscreen,
            WmEvent::SnapPrimary => StateType::PrimarySnapped,
            WmEvent::SnapSecondary => StateType::SecondarySnapped,
            WmEvent::Restore => self.restore_state_type(),
            WmEvent::ToggleMaximize => {
                if self.is_maximized() {
                    self.restore_state_type()
                } else {
                    StateType::Maximized
                }
            }
            WmEvent::ToggleFullscreen => {
                if self.is_fullscreen() {
                    self.restore_state_type()
                } else if w.is_resizable() {
                    StateType::Fullscreen
                } else {
                    return;
                }
            }
            WmEvent::SetBounds(mut bounds) => {
                if self.is_normal() {
                    if let Some(h) = w.host() {
                        let work = h.work_area_for(&w, Some(bounds));
                        adjust_bounds_to_ensure_minimum_visibility(
                            h.visible_area_for(&w, bounds),
                            &mut bounds,
                            work,
                            w.is_resizable(),
                        );
                    }
                    self.set_bounds_direct(tree, &w, bounds);
                } else if self.is_minimized() {
                    self.set_restore_bounds(bounds);
                }
                return;
            }
            WmEvent::WorkAreaChanged => {
                if w.host().is_some_and(|h| !h.output_bounds().is_empty()) {
                    self.update_bounds_from_state(tree, &w, self.state_type());
                }
                return;
            }
        };
        self.enter_state(tree, &w, next);
    }
    fn enter_state(&self, tree: &mut SurfaceHierarchy, w: &Window, next: StateType) {
        if next == self.state_type() || !self.can_enter_state(next) {
            return;
        }
        let previous = self.state_type();
        let previous_bounds = w.bounds();
        if previous == StateType::Normal {
            self.set_restore_bounds(previous_bounds);
        }
        self.kind.set(next);
        self.update_restore_history(previous);
        self.update_bounds_from_state(tree, w, previous);
        self.update_visibility(tree, w, previous);
        self.animate(tree, w, previous, previous_bounds, next);
        if self.restore_history.borrow().is_empty() {
            self.clear_restore_bounds();
        }
        w.notify(tree, |o, t| o.on_window_state_type_changed(t, w, previous));
    }
    fn update_restore_history(&self, previous: StateType) {
        let mut history = self.restore_history.borrow_mut();
        while history
            .last()
            .is_some_and(|p| !can_restore(self.state_type(), *p))
        {
            history.pop();
        }
        if can_restore(self.state_type(), previous) {
            history.push(previous);
        }
    }
    fn update_bounds_from_state(
        &self,
        tree: &mut SurfaceHierarchy,
        w: &Window,
        previous: StateType,
    ) {
        let Some(host) = w.host() else {
            return;
        };
        let work = host.work_area_for(w, None);
        match self.state_type() {
            StateType::Normal => {
                let mut bounds = w.bounds();
                let mut normal_work = work;
                if self.has_restore_bounds() {
                    bounds = self.restore_bounds();
                    normal_work = host.work_area_for(w, Some(bounds));
                    if previous == StateType::Maximized
                        && !normal_work.is_empty()
                        && bounds.width() >= normal_work.width()
                        && bounds.height() >= normal_work.height()
                    {
                        bounds = normal_work.adjusted(10, 10, -10, -10);
                    }
                }
                adjust_bounds_to_ensure_minimum_visibility(
                    host.visible_area_for(w, bounds),
                    &mut bounds,
                    normal_work,
                    w.is_resizable(),
                );
                self.set_bounds_direct(tree, w, bounds);
            }
            StateType::PrimarySnapped => {
                self.set_bounds_direct(tree, w, snap_bounds(SnapType::Primary, work))
            }
            StateType::SecondarySnapped => {
                self.set_bounds_direct(tree, w, snap_bounds(SnapType::Secondary, work))
            }
            StateType::Maximized => self.set_bounds_direct(tree, w, work),
            StateType::Fullscreen => self.set_bounds_direct(tree, w, host.output_bounds_for(w)),
            StateType::Minimized => {}
        }
    }
    fn update_visibility(&self, tree: &mut SurfaceHierarchy, w: &Window, previous: StateType) {
        if self.is_minimized() {
            w.set_visible(tree, false);
        } else if previous == StateType::Minimized {
            w.set_minimized_snapshot(tree, Bitmap::default());
            w.set_visible(tree, !w.is_hidden());
            if let Some(host) = w.host() {
                host.restack_scene(tree);
            }
        }
    }
    fn set_bounds_direct(&self, tree: &mut SurfaceHierarchy, w: &Window, mut bounds: Rect) {
        if self.is_normal() {
            let minimum = w.minimum_outer_size();
            bounds.set_width(bounds.width().max(minimum.width));
            bounds.set_height(bounds.height().max(minimum.height));
        }
        w.set_bounds(tree, bounds);
    }
    fn animate(
        &self,
        tree: &mut SurfaceHierarchy,
        w: &Window,
        previous: StateType,
        previous_bounds: Rect,
        next: StateType,
    ) {
        let node = w.node();
        let host = w.host();
        let dock = next == StateType::Minimized || previous == StateType::Minimized;
        if let Some(node) = node
            .as_ref()
            .filter(|_| !w.is_hidden() && !w.is_desk_hidden())
        {
            let mut target = w.minimized_geometry();
            let output = host
                .as_ref()
                .map(|h| h.output_bounds_for(w))
                .unwrap_or_default();
            if target.is_empty() {
                target = Rect::new(center_pixel(output).x, output.bottom() - 1, 1, 1);
            }
            let weak_host = host.as_ref().map(Rc::downgrade);
            let id = w.id();
            node.with(|node| {
                let Some(animation) = node.behavior::<WindowAnimation>() else {
                    return;
                };
                animation.set_hold_at_end(next == StateType::Minimized);
                if dock {
                    let weak = weak_host.clone();
                    animation.set_above_panels_changed(Some(Rc::new(move || {
                        if let Some(host) = weak.as_ref().and_then(Weak::upgrade) {
                            let weak = Rc::downgrade(&host);
                            host.run_later(
                                Duration::ZERO,
                                Box::new(move |t| {
                                    if let Some(host) = weak.upgrade() {
                                        host.restack_scene(t);
                                    }
                                }),
                            );
                        }
                    })));
                    if let Some(host) = &host {
                        animation.set_genie(
                            host.minimize_effect() == MinimizeEffect::Genie,
                            f64::from(host.genie_duration_ms()),
                            f64::from(host.genie_grid_resolution()),
                            output,
                            w.minimized_panel()
                                .map(|p| drawn_panel(&p, output))
                                .unwrap_or_default(),
                        );
                    }
                }
                if next == StateType::Minimized || dock {
                    let weak = weak_host.clone();
                    animation.set_finished_callback(Some(Rc::new(move || {
                        if let Some(host) = weak.as_ref().and_then(Weak::upgrade) {
                            let weak = Rc::downgrade(&host);
                            host.run_later(
                                Duration::ZERO,
                                Box::new(move |t| {
                                    if let Some(host) = weak.upgrade() {
                                        if next == StateType::Minimized {
                                            if let Some(window) = host.window_by_id(id) {
                                                window.begin_minimize_handoff(t);
                                            }
                                        } else {
                                            host.restack_scene(t);
                                            if let Some(window) = host.window_by_id(id) {
                                                window.notify_restore_finished(t);
                                            }
                                        }
                                    }
                                }),
                            );
                        }
                    })));
                } else {
                    animation.set_finished_callback(None);
                }
                if next == StateType::Minimized {
                    WindowAnimation::start(
                        node,
                        AnimationType::Minimize,
                        previous_bounds,
                        target,
                        true,
                    );
                    let weak = weak_host.clone();
                    WindowAnimation::request_snapshot_with_receipt(
                        node,
                        Rc::new(move |bitmap, receipt| {
                            if let Some(host) = weak.as_ref().and_then(Weak::upgrade) {
                                let copy: Bitmap<'static> = Bitmap::copy_of(
                                    bitmap.bits(),
                                    bitmap.width(),
                                    bitmap.height(),
                                    bitmap.stride(),
                                    bitmap.format(),
                                );
                                let weak = Rc::downgrade(&host);
                                host.run_later(
                                    Duration::ZERO,
                                    Box::new(move |t| {
                                        if !receipt.is_current() {
                                            return;
                                        }
                                        if let Some(window) = weak
                                            .upgrade()
                                            .and_then(|h| h.window_by_id(id))
                                            .filter(|w| w.state().is_minimized())
                                        {
                                            window.set_snapshot_with_provenance(
                                                t,
                                                copy,
                                                receipt.preview_epoch,
                                            );
                                        }
                                    }),
                                );
                            }
                        }),
                        384,
                    );
                } else if previous == StateType::Minimized {
                    WindowAnimation::start(node, AnimationType::Restore, target, w.bounds(), true);
                } else if previous_bounds != w.bounds() {
                    WindowAnimation::start(
                        node,
                        AnimationType::Bounds,
                        previous_bounds,
                        w.bounds(),
                        true,
                    );
                }
            });
            if dock {
                if let Some(host) = host {
                    host.restack_scene(tree);
                }
            }
        } else if previous == StateType::Minimized {
            if let Some(node) = node {
                node.with(|node| {
                    if let Some(animation) = node.behavior::<WindowAnimation>() {
                        animation.set_hold_at_end(false);
                        animation.set_finished_callback(None);
                        WindowAnimation::skip(node, AnimationType::Restore);
                    }
                });
            }
            w.notify_restore_finished(tree);
        }
    }
    pub fn update_minimize_target(&self, _tree: &mut SurfaceHierarchy) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        let target = w.minimized_geometry();
        if let Some(node) = w.node() {
            node.with(|node| {
                let Some(a) = node.behavior::<WindowAnimation>() else {
                    return;
                };
                let restoring = a.is_running() && a.animation_type() == AnimationType::Restore;
                if (self.is_minimized() || restoring) && !target.is_empty() {
                    WindowAnimation::set_minimize_target(node, target);
                }
                if a.is_running() && (self.is_minimized() || restoring) {
                    if let Some((panel, host)) = w.minimized_panel().zip(w.host()) {
                        WindowAnimation::set_genie_dock(
                            node,
                            drawn_panel(&panel, host.output_bounds_for(&w)),
                        );
                    }
                }
            });
        }
    }
}
