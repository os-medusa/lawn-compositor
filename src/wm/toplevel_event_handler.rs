// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Modelled on chromium/src/ash/wm/toplevel_window_event_handler.* and the
// drag-lifecycle half of ash/wm/workspace/workspace_window_resizer.*
// (revision 7acd40ddefff49c9d36144999aafdbb674dbd07a).
use super::{
    resize_cursor::resize_cursor,
    snap_drag_controller::SnapDragController,
    types::{ResizeEdge, WindowStateType},
    window::{Window, WindowHost},
    window_manager::WindowManager,
    window_resizer::WindowResizer,
    window_snap::{SnapType, are_bounds_valid_snapped_bounds},
    wm_event::WmEvent,
};
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    input::cursor_shape::CursorShape,
    scene::window_animation::{AnimationType, WindowAnimation},
};
use lawn_toolkit::base::geometry::{PointF, Rect};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};
const HELD_RESIZE_TIMEOUT: Duration = Duration::from_millis(50);
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DragResult {
    Success,
    Revert,
    WindowDestroyed,
}
pub struct ToplevelEventHandler {
    this: Weak<Self>,
    manager: Weak<WindowManager>,
    holding_resize: Cell<bool>,
    held_resize: Cell<Option<PointF>>,
    hold_generation: Cell<u64>,
    resizer: RefCell<Option<Rc<WindowResizer>>>,
    touch_id: Cell<Option<i32>>,
    snap_controller: Rc<SnapDragController>,
    initial_restore_bounds: Cell<Rect>,
    initial_state: Cell<WindowStateType>,
}
fn cross_fade(w: &Window, from: Rect, kind: AnimationType) {
    if from != w.bounds() {
        if let Some(n) = w.node() {
            n.with(|n| WindowAnimation::start(n, kind, from, w.bounds(), true));
        }
    }
}
impl ToplevelEventHandler {
    pub fn new(manager: &Rc<WindowManager>) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            manager: Rc::downgrade(manager),
            holding_resize: Cell::new(false),
            held_resize: Cell::new(None),
            hold_generation: Cell::new(0),
            resizer: RefCell::default(),
            touch_id: Cell::new(None),
            snap_controller: SnapDragController::new(manager),
            initial_restore_bounds: Cell::default(),
            initial_state: Cell::default(),
        })
    }
    fn resizer(&self) -> Option<Rc<WindowResizer>> {
        self.resizer.borrow().clone()
    }
    fn same_drag(&self, r: &Rc<WindowResizer>) -> bool {
        self.resizer()
            .is_some_and(|current| Rc::ptr_eq(&current, r))
    }
    pub fn is_dragging(&self) -> bool {
        self.resizer.borrow().is_some()
    }
    pub fn is_touch_drag(&self) -> bool {
        self.is_dragging() && self.touch_id.get().is_some()
    }
    pub fn dragged_window(&self) -> Option<Rc<Window>> {
        self.resizer()?.window()
    }
    pub fn dragged_edge(&self) -> ResizeEdge {
        self.resizer().map(|r| r.edge()).unwrap_or_default()
    }
    pub fn snap_controller(&self) -> &Rc<SnapDragController> {
        &self.snap_controller
    }
    pub fn begin_move(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        point: PointF,
        touch: Option<i32>,
    ) -> bool {
        self.begin_drag(t, w, ResizeEdge::None, point, touch)
    }
    pub fn begin_resize(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        edge: ResizeEdge,
        point: PointF,
        touch: Option<i32>,
    ) -> bool {
        if edge == ResizeEdge::None || !w.is_resizable() {
            return false;
        }
        self.begin_drag(t, w, edge, point, touch)
    }
    fn begin_drag(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        edge: ResizeEdge,
        point: PointF,
        touch: Option<i32>,
    ) -> bool {
        if w.is_popup()
            || w.is_retired()
            || self.is_dragging()
            || w.state().is_minimized()
            || w.state().is_fullscreen()
        {
            return false;
        }
        let Some(m) = self.manager.upgrade() else {
            return false;
        };
        let restore = if edge == ResizeEdge::None && !w.state().is_normal() {
            w.state().restore_bounds()
        } else {
            Rect::default()
        };
        self.initial_state.set(w.state_type());
        self.initial_restore_bounds.set(w.state().restore_bounds());
        let resizer = Rc::new(WindowResizer::new(
            Some(w),
            point,
            edge,
            m.work_area_for(w, None),
            restore,
            m.visible_area_for(w, w.bounds()),
        ));
        self.resizer.replace(Some(resizer.clone()));
        self.touch_id.set(touch);
        w.set_dragged_internal(t, true);
        if !self.same_drag(&resizer) {
            return true;
        }
        w.set_resizing_internal(t, edge != ResizeEdge::None);
        if !self.same_drag(&resizer) {
            return true;
        }
        if edge == ResizeEdge::None {
            self.snap_controller.begin(Some(w), point);
        }
        if let Some(seat) = m.seat() {
            if let Some(id) = touch {
                seat.take_touch_point(t, id);
            } else {
                seat.set_cursor_override(Some(if edge == ResizeEdge::None {
                    CursorShape::Grabbing
                } else {
                    resize_cursor(edge)
                }));
                seat.clear_pointer_focus(t);
            }
        }
        true
    }
    pub fn on_pointer_motion(&self, t: &mut SurfaceHierarchy, location: PointF) -> bool {
        if !self.is_dragging() {
            return false;
        }
        if self.touch_id.get().is_none() {
            self.drag(t, location);
        }
        true
    }
    pub fn on_touch_motion(&self, t: &mut SurfaceHierarchy, id: i32, location: PointF) -> bool {
        if !self.is_dragging() || self.touch_id.get() != Some(id) {
            return false;
        }
        self.drag(t, location);
        true
    }
    pub fn on_pointer_button_released(&self, t: &mut SurfaceHierarchy) -> bool {
        if !self.is_dragging() {
            return false;
        }
        if self.touch_id.get().is_none() {
            self.complete_drag(t, DragResult::Success);
        }
        true
    }
    pub fn on_touch_up(&self, t: &mut SurfaceHierarchy, id: i32) -> bool {
        if !self.is_dragging() || self.touch_id.get() != Some(id) {
            return false;
        }
        self.complete_drag(t, DragResult::Success);
        true
    }
    pub fn on_touch_cancel(&self, t: &mut SurfaceHierarchy) {
        if self.is_touch_drag() {
            self.complete_drag(t, DragResult::Success);
        }
    }
    pub fn on_key_pressed(&self, t: &mut SurfaceHierarchy, code: u32) -> bool {
        if !self.is_dragging() || code != 1 {
            return false;
        }
        self.complete_drag(t, DragResult::Revert);
        true
    }
    fn drag(&self, t: &mut SurfaceHierarchy, location: PointF) {
        let Some(r) = self.resizer() else {
            return;
        };
        // A scene-backed manager has the source frame throttling boundary.
        // The compositor frame-start hook can release it; native 50 ms Timer
        // fallback releases it without a frame.
        if !r.is_resize() || t.surface_container().is_none() {
            self.apply_motion(t, location);
            return;
        }
        if self.holding_resize.get() {
            self.held_resize.set(Some(location));
            return;
        }
        self.hold_resize();
        self.apply_motion(t, location);
    }
    fn hold_resize(&self) {
        self.holding_resize.set(true);
        let generation = self.hold_generation.get().wrapping_add(1);
        self.hold_generation.set(generation);
        if let Some(m) = self.manager.upgrade() {
            let weak = self.this.clone();
            m.run_later(
                HELD_RESIZE_TIMEOUT,
                Box::new(move |t| {
                    if let Some(this) = weak
                        .upgrade()
                        .filter(|s| s.hold_generation.get() == generation)
                    {
                        this.release_held_resize(t);
                    }
                }),
            );
        }
    }
    pub fn on_frame_started(&self, t: &mut SurfaceHierarchy) {
        self.release_held_resize(t);
    }
    fn release_held_resize(&self, t: &mut SurfaceHierarchy) {
        self.holding_resize.set(false);
        self.hold_generation
            .set(self.hold_generation.get().wrapping_add(1));
        let Some(location) = self.held_resize.take() else {
            return;
        };
        if !self.is_dragging() {
            return;
        }
        self.hold_resize();
        self.apply_motion(t, location);
    }
    fn apply_motion(&self, t: &mut SurfaceHierarchy, location: PointF) {
        let Some(r) = self.resizer() else {
            return;
        };
        let Some((w, m)) = r.window().zip(self.manager.upgrade()) else {
            return;
        };
        let had_moved = r.has_moved_or_resized();
        let previous = w.bounds();
        if !r.is_resize() {
            let pointer = Rect::new(location.x.floor() as i32, location.y.floor() as i32, 1, 1);
            r.set_areas(
                m.work_area_for(&w, Some(pointer)),
                m.visible_area_for(&w, pointer),
            );
        }
        r.drag(t, location);
        if !self.same_drag(&r) {
            return;
        }
        if !had_moved && r.has_moved_or_resized() && !r.restore_bounds().is_empty() {
            w.state().clear_restore_bounds();
            cross_fade(&w, previous, AnimationType::DragBounds);
            w.set_restoring_from_drag_internal(t, true);
            if !self.same_drag(&r) {
                return;
            }
        } else if let Some(n) = w.node() {
            n.with(|n| WindowAnimation::set_drag_target(n, w.bounds()));
        }
        if !had_moved && r.has_moved_or_resized() && r.is_resize() && w.state().is_maximized() {
            w.state().clear_restore_bounds();
            w.set_restoring_from_drag_internal(t, true);
            if !self.same_drag(&r) {
                return;
            }
        }
        if !r.is_resize() && r.has_moved_or_resized() {
            self.snap_controller.update(t, location);
        }
    }
    fn settle_drag(
        &self,
        t: &mut SurfaceHierarchy,
        r: &WindowResizer,
        snapped: SnapType,
        initial_restore: Rect,
        initial_state: WindowStateType,
    ) {
        if !r.has_moved_or_resized() {
            return;
        }
        let Some((w, m)) = r.window().zip(self.manager.upgrade()) else {
            return;
        };
        let state = w.state();
        if state.state_type() != initial_state {
            return;
        }
        if snapped != SnapType::None {
            if !state.has_restore_bounds() {
                state.set_restore_bounds(if initial_restore.is_empty() {
                    r.initial_bounds()
                } else {
                    initial_restore
                });
            }
            match snapped {
                SnapType::Primary => w.snap_primary(t),
                SnapType::Secondary => w.snap_secondary(t),
                SnapType::Maximize => w.maximize(t),
                SnapType::None => {}
            }
            if state.state_type() == snapped.state_type() {
                let dragged = w.bounds();
                state.on_event(t, WmEvent::WorkAreaChanged);
                cross_fade(&w, dragged, AnimationType::Bounds);
            }
            return;
        }
        if state.is_normal() {
            state.clear_restore_bounds();
            return;
        }
        if state.is_snapped()
            && r.is_resize()
            && are_bounds_valid_snapped_bounds(
                state.state_type(),
                w.bounds(),
                m.work_area_for(&w, None),
            )
        {
            return;
        }
        state.save_current_bounds_for_restore();
        state.on_event(t, WmEvent::Normal);
    }
    pub fn complete_drag(&self, t: &mut SurfaceHierarchy, result: DragResult) {
        if result == DragResult::Success {
            self.release_held_resize(t);
        }
        self.held_resize.set(None);
        self.holding_resize.set(false);
        self.hold_generation
            .set(self.hold_generation.get().wrapping_add(1));
        let Some(r) = self.resizer.borrow_mut().take() else {
            return;
        };
        self.touch_id.set(None);
        let initial_restore = self.initial_restore_bounds.replace(Rect::default());
        let initial_state = self.initial_state.get();
        let snapped = self.snap_controller.end(t);
        if result != DragResult::WindowDestroyed {
            if let Some(w) = r.window() {
                if result == DragResult::Revert {
                    r.revert_drag(t);
                    if let Some(n) = w.node() {
                        n.with(|n| WindowAnimation::set_drag_target(n, w.bounds()));
                    }
                    if !initial_restore.is_empty() {
                        w.state().set_restore_bounds(initial_restore);
                    }
                } else {
                    r.complete_drag();
                    self.settle_drag(t, &r, snapped, initial_restore, initial_state);
                }
                if !w.is_retired() {
                    w.set_restoring_from_drag_internal(t, false);
                    w.set_resizing_internal(t, false);
                    w.set_dragged_internal(t, false);
                }
            }
        }
        if !self.is_dragging() {
            if let Some(seat) = self.manager.upgrade().and_then(|m| m.seat()) {
                seat.set_cursor_override(None);
            }
        }
    }
    pub fn on_window_removing(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if self
            .dragged_window()
            .is_some_and(|window| window.id() == w.id())
        {
            self.complete_drag(t, DragResult::WindowDestroyed);
        }
    }
}
