// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    activation::{ActivationObserver, ActivationObserverId},
    types::{WindowRole, center_pixel},
    window::{Window, WindowHost, WindowObserverId},
    window_manager::WindowManager,
    window_observer::WindowObserver,
};
use crate::compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy};
use lawn_toolkit::base::geometry::{Point, PointF, Rect};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
pub const SLIDE_DURATION_MS: f64 = 250.;
pub const SLIVER_WIDTH: i32 = 12;
struct Entry {
    id: u64,
    window: Weak<Window>,
    observer: WindowObserverId,
}
pub struct ShowDesktopController {
    this: Weak<Self>,
    manager: Weak<WindowManager>,
    dispatcher: SurfaceDispatcher,
    activation_observer: Cell<Option<ActivationObserverId>>,
    active: Cell<bool>,
    windows: RefCell<Vec<Entry>>,
    progress: Cell<f64>,
    slide_from: Cell<f64>,
    slide_to: Cell<f64>,
    slide_started: Cell<Option<f64>>,
    sliding: Cell<bool>,
}
impl ShowDesktopController {
    pub(crate) fn new(manager: &Rc<WindowManager>) -> Rc<Self> {
        let this = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            manager: Rc::downgrade(manager),
            dispatcher: manager.surface_dispatcher(),
            activation_observer: Cell::new(None),
            active: Cell::new(false),
            windows: RefCell::default(),
            progress: Cell::new(0.),
            slide_from: Cell::new(0.),
            slide_to: Cell::new(0.),
            slide_started: Cell::new(None),
            sliding: Cell::new(false),
        });
        let observer: Rc<dyn ActivationObserver> = this.clone();
        this.activation_observer
            .set(Some(manager.activation().add_observer(&observer)));
        this
    }
    pub fn is_active(&self) -> bool {
        self.active.get()
    }
    pub fn is_moved_aside(&self, w: &Window) -> bool {
        self.windows.borrow().iter().any(|e| e.id == w.id())
    }
    pub fn progress(&self) -> f64 {
        self.progress.get()
    }
    /// Overview is a separate source controller; pass its actual active
    /// state at the source action entry point instead of guessing it here.
    pub fn toggle(&self, t: &mut SurfaceHierarchy, overview_active: bool) {
        if self.is_active() {
            self.exit(t, None);
        } else {
            self.enter(t, overview_active);
        }
    }
    pub fn enter(&self, t: &mut SurfaceHierarchy, overview_active: bool) {
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        if self.is_active() || !manager.allows_activation() || overview_active {
            return;
        }
        for w in manager.windows() {
            if w.is_visible()
                && !w.is_popup()
                && (!w.is_shell_window() || w.role() == WindowRole::Sheet)
                && !self.is_moved_aside(&w)
            {
                if let Some(this) = self.this.upgrade() {
                    let observer: Rc<dyn WindowObserver> = this;
                    self.windows.borrow_mut().push(Entry {
                        id: w.id(),
                        window: w.reference(),
                        observer: w.add_observer(&observer),
                    });
                }
            }
        }
        if self.windows.borrow().is_empty() {
            return;
        }
        if let Some(desktop) = manager
            .windows()
            .into_iter()
            .find(|w| w.role() == WindowRole::Desktop && w.is_visible())
        {
            manager.activation().activate(t, Some(&desktop));
        }
        self.active.set(true);
        self.slide_to(t, 1.);
    }
    pub fn exit(&self, t: &mut SurfaceHierarchy, activate: Option<&Window>) {
        if !self.active.replace(false) {
            return;
        }
        self.slide_to(t, 0.);
        if let (Some(manager), Some(w)) = (self.manager.upgrade(), activate) {
            manager.activation().activate(t, Some(w));
        }
    }
    pub fn exit_immediately(&self, t: &mut SurfaceHierarchy) {
        self.active.set(false);
        self.sliding.set(false);
        self.progress.set(0.);
        self.release_all(t);
    }
    pub fn advance(&self, t: &mut SurfaceHierarchy, frame_time_ms: f64) {
        if !self.sliding.get() {
            return;
        }
        let start = self.slide_started.get().unwrap_or_else(|| {
            self.slide_started.set(Some(frame_time_ms));
            frame_time_ms
        });
        let ratio = (frame_time_ms - start) / SLIDE_DURATION_MS;
        let ease = 1. - (1. - ratio.clamp(0., 1.)).powi(3);
        self.progress
            .set(self.slide_from.get() + (self.slide_to.get() - self.slide_from.get()) * ease);
        if ratio >= 1. {
            self.progress.set(self.slide_to.get());
            self.sliding.set(false);
        }
        self.present(t);
        if self.sliding.get() {
            self.request_frame();
        } else if self.progress.get() == 0. {
            self.release_all(t);
        }
    }
    pub fn on_desk_activation_changed(&self, t: &mut SurfaceHierarchy) {
        self.exit_immediately(t);
    }
    pub fn on_desk_switch_animation_launching(&self, t: &mut SurfaceHierarchy) {
        self.exit_immediately(t);
    }
    fn away_offset(&self, w: &Window) -> Point {
        let Some(manager) = self.manager.upgrade() else {
            return Point::default();
        };
        let Some(mut root) = w.reference().upgrade() else {
            return Point::default();
        };
        while let Some(parent) = root.transient_parent() {
            root = parent;
        }
        let output = manager.output_bounds_for(&root);
        let bounds = root.bounds();
        let continues = |x: i32| {
            manager.output_areas().iter().any(|area| {
                area.bounds != output && area.bounds.contains(Point::new(x, center_pixel(output).y))
            })
        };
        let mut left = center_pixel(bounds).x < center_pixel(output).x;
        if left && continues(output.left().saturating_sub(1)) && !continues(output.right()) {
            left = false;
        } else if !left && continues(output.right()) && !continues(output.left().saturating_sub(1))
        {
            left = true;
        }
        let dx = if left {
            0.min(output.left() + SLIVER_WIDTH - bounds.right())
        } else {
            0.max(output.right() - SLIVER_WIDTH - bounds.left())
        };
        Point::new(dx, 0)
    }
    fn slide_to(&self, t: &mut SurfaceHierarchy, target: f64) {
        self.slide_from.set(self.progress.get());
        self.slide_to.set(target);
        self.slide_started.set(None);
        self.sliding.set(self.progress.get() != target);
        if self.sliding.get() {
            self.request_frame();
        } else if target == 0. {
            self.release_all(t);
        }
    }
    fn present(&self, t: &mut SurfaceHierarchy) {
        let windows: Vec<_> = self
            .windows
            .borrow()
            .iter()
            .filter_map(|e| e.window.upgrade())
            .collect();
        for w in windows {
            if self.is_moved_aside(&w) {
                let offset = self.away_offset(&w);
                w.set_presentation_offset(
                    t,
                    PointF::new(
                        f64::from(offset.x) * self.progress.get(),
                        f64::from(offset.y) * self.progress.get(),
                    )
                    .to_point(),
                );
            }
        }
    }
    fn release(&self, t: &mut SurfaceHierarchy, w: &Window) {
        let index = self.windows.borrow().iter().position(|e| e.id == w.id());
        if let Some(i) = index {
            let entry = self.windows.borrow_mut().remove(i);
            w.remove_observer(entry.observer);
            w.set_presentation_offset(t, Point::default());
        }
    }
    fn release_all(&self, t: &mut SurfaceHierarchy) {
        loop {
            let Some(entry) = self.windows.borrow_mut().pop() else {
                break;
            };
            if let Some(w) = entry.window.upgrade() {
                w.remove_observer(entry.observer);
                w.set_presentation_offset(t, Point::default());
            }
        }
    }
    fn request_frame(&self) {
        if let Some(manager) = self.manager.upgrade() {
            manager.schedule_repaint();
        }
    }
}
impl ActivationObserver for ShowDesktopController {
    fn on_window_activated(
        &self,
        t: &mut SurfaceHierarchy,
        gained: Option<&Window>,
        _: Option<&Window>,
    ) {
        if self.is_active() && gained.is_some_and(|w| !w.is_shell_window()) {
            self.exit(t, None);
        }
    }
}
impl WindowObserver for ShowDesktopController {
    fn on_window_bounds_changed(&self, t: &mut SurfaceHierarchy, _: &Window, _: Rect) {
        self.present(t);
    }
    fn on_window_visibility_changed(&self, t: &mut SurfaceHierarchy, w: &Window, visible: bool) {
        if !visible {
            self.release(t, w);
        }
    }
    fn on_window_destroying(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.release(t, w);
    }
}
impl Drop for ShowDesktopController {
    fn drop(&mut self) {
        if let (Some(m), Some(id)) = (self.manager.upgrade(), self.activation_observer.take()) {
            m.activation().remove_observer(id);
        }
        let entries = std::mem::take(self.windows.get_mut());
        if !entries.is_empty() {
            self.dispatcher.mutate_when_idle(move |t| {
                for e in entries.into_iter().rev() {
                    if let Some(w) = e.window.upgrade() {
                        w.remove_observer(e.observer);
                        w.set_presentation_offset(t, Point::default());
                    }
                }
            });
        }
    }
}
