// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source session teardown, sharing the existing Seat, WindowManager and
// hierarchy. Weak owners avoid a cycle with the controller installed as gate.
use super::session_controller::SessionDelegate;
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    input::{
        cursor_shape::CursorShape, event_sink::EventSink, input_manager::InputManager, seat::Seat,
    },
    render::output_scheduler::monotonic_now,
    wm::{
        types::WindowRole, window_cycle_controller::WindowCycleController,
        window_manager::WindowManager,
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
type Callback = Rc<dyn Fn()>;
pub struct SessionTeardown {
    this: Weak<Self>,
    dispatcher: SurfaceDispatcher,
    seat: Weak<Seat>,
    manager: Weak<WindowManager>,
    input: Option<Weak<InputManager>>,
    cycle: RefCell<Option<Weak<WindowCycleController>>>,
    cursor_reset: RefCell<Option<Callback>>,
    capture_abort: RefCell<Option<Callback>>,
    active_before_block: Cell<u64>,
}
impl SessionTeardown {
    pub fn new(
        dispatcher: SurfaceDispatcher,
        seat: &Rc<Seat>,
        manager: &Rc<WindowManager>,
        input: Option<&Rc<InputManager>>,
    ) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            dispatcher,
            seat: Rc::downgrade(seat),
            manager: Rc::downgrade(manager),
            input: input.map(Rc::downgrade),
            cycle: RefCell::default(),
            cursor_reset: RefCell::default(),
            capture_abort: RefCell::default(),
            active_before_block: Cell::new(0),
        })
    }
    pub fn set_cursor_reset(&self, reset: Option<Callback>) {
        self.cursor_reset.replace(reset);
    }
    pub fn capture_abort(&self) -> Option<Rc<dyn Fn()>> {
        self.capture_abort.borrow().clone()
    }
    pub fn set_capture_abort(&self, abort: Option<Callback>) {
        self.capture_abort.replace(abort);
    }
    pub fn set_window_cycle(&self, cycle: Option<&Rc<WindowCycleController>>) {
        self.cycle.replace(cycle.map(Rc::downgrade));
    }
    fn clear_cursor(&self, t: &mut SurfaceHierarchy, seat: &Seat) {
        seat.clear_pointer_focus(t);
        seat.set_cursor_override(None);
        seat.set_compositor_cursor_shape(CursorShape::Default);
        seat.notify_cursor_changed();
        let reset = self.cursor_reset.borrow().clone();
        if let Some(reset) = reset {
            reset();
        }
    }
    fn blocked(&self, t: &mut SurfaceHierarchy) {
        let (Some(seat), Some(manager)) = (self.seat.upgrade(), self.manager.upgrade()) else {
            return;
        };
        if let Some(input) = self.input.as_ref().and_then(Weak::upgrade) {
            input.on_touch_cancel(t, monotonic_now());
        } else {
            manager.touch_cancel_in_tree(t, monotonic_now());
            seat.on_touch_cancel(t);
        }
        manager.dismiss_popup_grabs(t);
        manager.cancel_interactions(t);
        let cycle = self.cycle.borrow().as_ref().and_then(Weak::upgrade);
        if let Some(cycle) = cycle {
            cycle.cancel_cycling(t);
        }
        seat.drag().cancel(t);
        seat.set_focused_surface(t, None, false);
        self.active_before_block
            .set(manager.activation().active_window().map_or(0, |w| w.id()));
        manager.activation().activate(t, None);
        self.clear_cursor(t, &seat);
        seat.selection().set_isolated(true);
        seat.primary_selection().set_isolated(true);
        let abort = self.capture_abort.borrow().clone();
        if let Some(abort) = abort {
            abort();
        }
    }
    fn unblocked(&self, t: &mut SurfaceHierarchy) {
        let (Some(seat), Some(manager)) = (self.seat.upgrade(), self.manager.upgrade()) else {
            return;
        };
        if let Some(input) = self.input.as_ref().and_then(Weak::upgrade) {
            input.on_touch_cancel(t, monotonic_now());
        }
        seat.selection().set_isolated(false);
        seat.primary_selection().set_isolated(false);
        self.clear_cursor(t, &seat);
        if let Some(grab) = manager.keyboard_grab() {
            manager.set_keyboard_grab(t, &grab);
        }
        let id = self.active_before_block.replace(0);
        if id == 0 {
            return;
        }
        let activation = manager.activation();
        let window = manager
            .window_by_id(id)
            .filter(|w| activation.can_activate(Some(w)))
            .or_else(|| {
                manager.windows().into_iter().rev().find(|w| {
                    w.role() == WindowRole::Normal
                        && w.is_visible()
                        && activation.can_activate(Some(w))
                })
            });
        if let Some(window) = window {
            activation.activate(t, Some(&window));
        }
    }
    fn dispatch(&self, blocked: bool) {
        // The direct API is for owners outside an active hierarchy operation.
        // The source synchronous tree-aware hooks below handle input callbacks.
        // If an older direct caller is nested, preserve cleanup on the same
        // dispatcher before any later protocol dispatch, never discard it.
        let weak = self.this.clone();
        self.dispatcher.mutate_when_idle(move |tree| {
            if let Some(this) = weak.upgrade() {
                if blocked {
                    this.blocked(tree);
                } else {
                    this.unblocked(tree);
                }
            }
        });
    }
}
impl SessionDelegate for SessionTeardown {
    fn on_session_blocked(&self) {
        self.dispatch(true);
    }
    fn on_session_unblocked(&self) {
        self.dispatch(false);
    }
    fn on_session_blocked_in_tree(&self, t: &mut SurfaceHierarchy) {
        self.blocked(t);
    }
    fn on_session_unblocked_in_tree(&self, t: &mut SurfaceHierarchy) {
        self.unblocked(t);
    }
}
