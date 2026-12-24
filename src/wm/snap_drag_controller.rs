// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Modelled on the snap and maximize half of
// chromium/src/ash/wm/workspace/workspace_window_resizer.cc (revision
// 7acd40ddefff49c9d36144999aafdbb674dbd07a).
use super::{
    window::{Window, WindowHost},
    window_manager::WindowManager,
    window_snap::{SnapType, non_snap_area, snap_bounds, snap_type_at},
};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    scene::{node::NodeRef, snap_preview_node::SnapPreviewNode},
};
use lawn_toolkit::base::{geometry::PointF, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};
const DWELL: Duration = Duration::from_millis(200);
const RESET_THRESHOLD: f64 = 16.;
pub struct SnapDragController {
    manager: Weak<WindowManager>,
    dispatcher: SurfaceDispatcher,
    window: RefCell<Weak<Window>>,
    snap_type: Cell<SnapType>,
    can_maximize: Cell<bool>,
    dwell_location: Cell<Option<PointF>>,
    dwell_pending: Cell<bool>,
    timer: Rc<Timer>,
    generation: Cell<u64>,
    preview: RefCell<Option<NodeRef>>,
}
impl SnapDragController {
    pub fn new(manager: &Rc<WindowManager>) -> Rc<Self> {
        let timer = Timer::new(manager.event_loop());
        timer.set_single_shot(true);
        timer.set_interval(DWELL);
        let this = Rc::new(Self {
            manager: Rc::downgrade(manager),
            dispatcher: manager.surface_dispatcher(),
            window: RefCell::default(),
            snap_type: Cell::default(),
            can_maximize: Cell::new(false),
            dwell_location: Cell::new(None),
            dwell_pending: Cell::new(false),
            timer,
            generation: Cell::new(0),
            preview: RefCell::default(),
        });
        let weak = Rc::downgrade(&this);
        this.timer.on_timeout(move |_| {
            if let Some(this) = weak.upgrade() {
                let generation = this.generation.get();
                let weak = Rc::downgrade(&this);
                this.dispatcher.mutate_when_idle(move |t| {
                    if let Some(this) = weak.upgrade().filter(|x| x.generation.get() == generation)
                    {
                        this.fire_dwell(t);
                    }
                });
            }
        });
        this
    }
    fn window(&self) -> Option<Rc<Window>> {
        self.window.borrow().upgrade()
    }
    pub fn snap_type(&self) -> SnapType {
        self.snap_type.get()
    }
    pub fn preview(&self) -> Option<NodeRef> {
        self.preview.borrow().clone()
    }
    pub fn begin(&self, window: Option<&Window>, start: PointF) {
        self.window
            .replace(window.map(Window::reference).unwrap_or_default());
        self.snap_type.set(SnapType::None);
        self.can_maximize
            .set(window.is_some() && self.is_below_top_edge(start));
        self.dwell_location.set(None);
        self.stop_dwell();
    }
    fn is_below_top_edge(&self, location: PointF) -> bool {
        let Some((w, m)) = self.window().zip(self.manager.upgrade()) else {
            return false;
        };
        let area = non_snap_area(m.work_area_for(&w, None), m.output_bounds_for(&w));
        !area.is_empty() && location.y > f64::from(area.top())
    }
    fn start_dwell(&self, t: &mut SurfaceHierarchy) {
        self.dwell_pending.set(true);
        self.generation.set(self.generation.get().wrapping_add(1));
        if self.timer.start().is_err() {
            self.fire_dwell(t);
        }
    }
    fn stop_dwell(&self) {
        self.dwell_pending.set(false);
        self.timer.stop();
        self.generation.set(self.generation.get().wrapping_add(1));
    }
    fn fire_dwell(&self, t: &mut SurfaceHierarchy) {
        if !self.dwell_pending.get() {
            return;
        }
        self.stop_dwell();
        self.set_snap_type(t, self.constrained(SnapType::Maximize));
    }
    pub fn trigger_dwell_for_testing(&self, t: &mut SurfaceHierarchy) {
        self.fire_dwell(t);
    }
    fn constrained(&self, ty: SnapType) -> SnapType {
        let Some(w) = self.window() else {
            return SnapType::None;
        };
        match ty {
            SnapType::Primary | SnapType::Secondary if w.state().can_snap() => ty,
            SnapType::Maximize if w.is_resizable() => ty,
            _ => SnapType::None,
        }
    }
    pub fn update(&self, t: &mut SurfaceHierarchy, location: PointF) {
        let Some((w, m)) = self.window().zip(self.manager.upgrade()) else {
            return;
        };
        if !self.can_maximize.get() {
            self.can_maximize.set(self.is_below_top_edge(location));
        }
        let ty = self.constrained(snap_type_at(
            location,
            m.work_area_for(&w, None),
            m.output_bounds_for(&w),
        ));
        if ty == SnapType::Maximize {
            if self.can_maximize.get() {
                let moved = self
                    .dwell_location
                    .get()
                    .is_some_and(|start| (location - start).length() > RESET_THRESHOLD);
                if !self.dwell_pending.get() || moved {
                    self.start_dwell(t);
                    if moved {
                        self.set_snap_type(t, SnapType::None);
                    }
                }
            }
            self.dwell_location.set(Some(location));
            return;
        }
        self.stop_dwell();
        self.dwell_location.set(None);
        self.set_snap_type(t, ty);
    }
    pub fn end(&self, t: &mut SurfaceHierarchy) -> SnapType {
        let ty = self.snap_type.get();
        self.stop_dwell();
        self.dwell_location.set(None);
        self.clear_preview(t);
        self.window.replace(Weak::new());
        self.snap_type.set(SnapType::None);
        ty
    }
    fn set_snap_type(&self, t: &mut SurfaceHierarchy, ty: SnapType) {
        if self.snap_type.replace(ty) != ty {
            self.update_preview(t);
        }
    }
    fn update_preview(&self, t: &mut SurfaceHierarchy) {
        let Some((w, m)) = self
            .window()
            .zip(self.manager.upgrade())
            .filter(|_| self.snap_type.get() != SnapType::None)
        else {
            self.clear_preview(t);
            return;
        };
        let bounds = snap_bounds(self.snap_type.get(), m.work_area_for(&w, None));
        let Some(container) = t.surface_container().filter(|_| !bounds.is_empty()) else {
            return;
        };
        let preview = if let Some(preview) = self.preview() {
            preview
        } else {
            let Some(preview) = container
                .with(|n| n.add_child(SnapPreviewNode::create(None)))
                .and_then(Result::ok)
            else {
                return;
            };
            let style = m.visual_style();
            preview.with(|n| {
                SnapPreviewNode::set_colors(
                    n,
                    style.snap_preview_fill,
                    style.snap_preview_outline,
                    style.snap_preview_highlight,
                )
            });
            self.preview.replace(Some(preview.clone()));
            m.set_drag_overlay(t, Some(preview.clone()), Some(&w));
            preview
        };
        preview.with(|n| SnapPreviewNode::show(n, bounds));
        m.schedule_repaint();
    }
    fn clear_preview(&self, t: &mut SurfaceHierarchy) {
        let Some(preview) = self.preview.borrow_mut().take() else {
            return;
        };
        let manager = self.manager.upgrade();
        if let Some(m) = &manager {
            m.set_drag_overlay(t, None, None);
        }
        if let Some(parent) = preview.with(|n| n.parent()).flatten() {
            parent.with(|n| n.remove_child(&preview));
        }
        if let Some(m) = manager {
            m.schedule_repaint();
        }
    }
}
impl Drop for SnapDragController {
    fn drop(&mut self) {
        self.timer.stop();
        if let Some(preview) = self.preview.get_mut().take() {
            let manager = self.manager.clone();
            self.dispatcher.mutate_when_idle(move |t| {
                if let Some(m) = manager.upgrade() {
                    m.set_drag_overlay(t, None, None);
                }
                if let Some(parent) = preview.with(|n| n.parent()).flatten() {
                    parent.with(|n| n.remove_child(&preview));
                }
            });
        }
    }
}
