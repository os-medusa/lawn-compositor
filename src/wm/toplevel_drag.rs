// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    toplevel_event_handler::DragResult,
    window::{Window, WindowHost},
    window_manager::{ManagerObserverId, WindowManager},
    window_manager_observer::WindowManagerObserver,
};
use crate::{
    clipboard::selection::DataSource,
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    input::{
        drag_controller::{DragStartObserver, DragStartObserverId, DragWindowDelegate},
        hit_test::find_target_surface,
    },
    scene::window_animation::{AnimationStyle, WindowAnimation},
};
use lawn_toolkit::base::geometry::{Point, PointF};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};
pub const PREVIEW_OPACITY: f32 = 1.0;
pub const PREVIEW_WIDTH: f64 = 320.0;
pub const PREVIEW_MAX_SCALE: f64 = 0.5;
pub const ICON_DISTANCE: f64 = 40.0;
pub const ICON_FADE_DISTANCE: f64 = 60.0;
pub const SETTLE_DELAY: Duration = Duration::from_millis(500);
fn grab_point(manager: &WindowManager, w: &Window) -> PointF {
    manager
        .seat()
        .map(|seat| seat.pointer_location() - PointF::from(w.bounds().top_left()))
        .unwrap_or_default()
}
fn preview_scale(w: &Window) -> f64 {
    PREVIEW_MAX_SCALE.min(PREVIEW_WIDTH / f64::from(w.bounds().width().max(1)))
}
fn settle_preview(manager: &WindowManager, w: &Window) {
    w.set_drag_preview(false);
    w.set_opacity(1.);
    w.set_presentation_scale(1., grab_point(manager, w), true);
}
fn animation_style(w: &Window) -> Option<AnimationStyle> {
    w.node()?
        .with(|n| n.behavior::<WindowAnimation>().map(|a| a.style()))
        .flatten()
}
fn set_animation_style(w: &Window, style: AnimationStyle) {
    if let Some(node) = w.node() {
        node.with(|n| WindowAnimation::set_style(n, style));
    }
}
fn block_target(w: &Window, blocked: bool) {
    if let Some(node) = w.node() {
        node.with(|n| n.set_event_targeting_blocked(blocked));
    }
}
pub struct ToplevelDrag {
    this: Weak<Self>,
    manager: Weak<WindowManager>,
    dispatcher: SurfaceDispatcher,
    source: Rc<DataSource>,
    start_observer: Cell<Option<DragStartObserverId>>,
    manager_observer: Cell<Option<ManagerObserverId>>,
    attached: Cell<Option<(SurfaceId, ObserverId)>>,
    offset: Cell<Point>,
    dragging: Cell<bool>,
    retired: Cell<bool>,
    drag_start: Cell<PointF>,
    pointer: Cell<PointF>,
    preview_hidden: Cell<bool>,
    moving: RefCell<Weak<Window>>,
    drop_window: Cell<Option<u64>>,
    preview: Cell<Option<u64>>,
    preview_width: Cell<i32>,
    docked: Cell<Option<u64>>,
    dock_target: Cell<Option<(SurfaceId, ObserverId)>>,
    animation_style: Cell<Option<AnimationStyle>>,
    // A feedback signal can arrive while the hierarchy is borrowed. A later
    // synchronous target change invalidates the queued old feedback.
    target_revision: Cell<u64>,
}
impl ToplevelDrag {
    pub fn new(manager: &Rc<WindowManager>, source: Rc<DataSource>) -> Rc<Self> {
        let this = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            manager: Rc::downgrade(manager),
            dispatcher: manager.surface_dispatcher(),
            source,
            start_observer: Cell::new(None),
            manager_observer: Cell::new(None),
            attached: Cell::new(None),
            offset: Cell::default(),
            dragging: Cell::new(false),
            retired: Cell::new(false),
            drag_start: Cell::default(),
            pointer: Cell::default(),
            preview_hidden: Cell::new(false),
            moving: RefCell::default(),
            drop_window: Cell::new(None),
            preview: Cell::new(None),
            preview_width: Cell::new(0),
            docked: Cell::new(None),
            dock_target: Cell::new(None),
            animation_style: Cell::new(None),
            target_revision: Cell::new(0),
        });
        if let Some(seat) = manager.seat() {
            let observer: Rc<dyn DragStartObserver> = this.clone();
            this.start_observer
                .set(Some(seat.drag().add_start_observer(&observer)));
        }
        let observer: Rc<dyn WindowManagerObserver> = this.clone();
        this.manager_observer
            .set(Some(manager.add_observer(&observer)));
        this
    }
    pub fn has_toplevel(&self) -> bool {
        self.attached.get().is_some()
    }
    pub fn is_dragging(&self) -> bool {
        self.dragging.get()
    }
    pub fn attached_surface(&self) -> Option<SurfaceId> {
        self.attached.get().map(|(id, _)| id)
    }
    pub fn attach(&self, t: &mut SurfaceHierarchy, surface: SurfaceId, offset: Point) {
        if self.retired.get() {
            return;
        }
        self.detach(t);
        let Some(this) = self.this.upgrade() else {
            return;
        };
        let observer: Rc<dyn SurfaceObserver> = this;
        let Some(id) = t.add_surface_observer(surface, &observer) else {
            return;
        };
        self.attached.set(Some((surface, id)));
        self.offset.set(offset);
        if let Some(w) = self.window_for_surface().filter(|_| self.is_dragging()) {
            self.start_move(t, &w);
        }
    }
    fn manager(&self) -> Option<Rc<WindowManager>> {
        self.manager.upgrade()
    }
    fn window_for_surface(&self) -> Option<Rc<Window>> {
        self.manager()?
            .window_for_root_surface(self.attached_surface()?)
    }
    fn moving_window(&self) -> Option<Rc<Window>> {
        self.moving.borrow().upgrade()
    }
    fn preview_window(&self) -> Option<Rc<Window>> {
        self.manager()?.window_by_id(self.preview.get()?)
    }
    fn start_move(&self, t: &mut SurfaceHierarchy, w: &Window) {
        let Some(manager) = self.manager() else {
            return;
        };
        let Some(seat) = manager.seat() else {
            return;
        };
        if self.moving_window().is_some_and(|m| m.id() == w.id()) {
            return;
        }
        self.stop_move(t);
        if manager
            .event_handler()
            .begin_move(t, w, seat.pointer_location(), None)
        {
            self.moving.replace(w.reference());
            block_target(w, true);
        }
    }
    fn stop_move(&self, t: &mut SurfaceHierarchy) {
        let Some(w) = self.moving.replace(Weak::new()).upgrade() else {
            return;
        };
        block_target(&w, false);
        if let Some(manager) = self.manager() {
            let handler = manager.event_handler();
            if handler.dragged_window().is_some_and(|m| m.id() == w.id()) {
                handler.complete_drag(t, DragResult::Revert);
            }
        }
    }
    fn update_crossfade(&self, t: &mut SurfaceHierarchy) {
        let seat = self.manager().and_then(|m| m.seat());
        let icon = seat.as_ref().is_some_and(|s| s.drag().has_icon());
        let delta = self.pointer.get() - self.drag_start.get();
        let travel = delta.x.hypot(delta.y);
        let shown = if icon {
            ((travel - ICON_DISTANCE) / ICON_FADE_DISTANCE).clamp(0., 1.) as f32
        } else {
            1.
        };
        let hidden = self.preview_hidden.get();
        if let Some(seat) = seat.filter(|_| icon) {
            seat.drag()
                .set_icon_opacity(t, if hidden { 0. } else { 1. - shown });
        }
        if let Some(preview) = self.preview_window() {
            preview.set_opacity(if hidden { 0. } else { PREVIEW_OPACITY * shown });
        }
    }
    fn move_drag(&self, t: &mut SurfaceHierarchy, location: PointF) {
        if self.retired.get() || !self.is_dragging() {
            return;
        }
        self.pointer.set(location);
        if !self.preview_hidden.get() {
            self.update_crossfade(t);
        }
        if let Some((manager, window)) = self.manager().zip(self.moving_window()) {
            let handler = manager.event_handler();
            if handler
                .dragged_window()
                .is_some_and(|w| w.id() == window.id())
            {
                handler.on_pointer_motion(t, location);
            }
        }
    }
    fn unwatch_dock_target(&self, t: &mut SurfaceHierarchy) {
        if let Some((surface, observer)) = self.dock_target.take() {
            if self.attached_surface() != Some(surface) {
                t.remove_surface_observer(surface, observer);
            }
        }
    }
    fn next_target_revision(&self) -> u64 {
        let n = self.target_revision.get().wrapping_add(1);
        self.target_revision.set(n);
        n
    }
    fn apply_target(&self, t: &mut SurfaceHierarchy, target: Option<SurfaceId>, accepted: bool) {
        if self.retired.get() || !self.is_dragging() {
            return;
        }
        let Some(manager) = self.manager() else {
            return;
        };
        let below = target
            .filter(|_| accepted)
            .and_then(|id| manager.window_for_surface(t, id));
        let preview = self.preview_window();
        let docked = preview
            .as_ref()
            .zip(below.as_ref())
            .is_some_and(|(preview, below)| {
                below.process_id() > 0 && below.process_id() == preview.process_id()
            });
        if !docked {
            self.unwatch_dock_target(t);
            self.docked.set(None);
            self.preview_hidden.set(false);
            self.update_crossfade(t);
            return;
        }
        let below = below.unwrap();
        if self.docked.get() == Some(below.id()) {
            return;
        }
        self.unwatch_dock_target(t);
        self.docked.set(Some(below.id()));
        if let Some((surface, this)) = below.root_surface().zip(self.this.upgrade()) {
            let observer: Rc<dyn SurfaceObserver> = this;
            if let Some(id) = t.add_surface_observer(surface, &observer) {
                self.dock_target.set(Some((surface, id)));
            }
        }
    }
    fn end_drag(&self, t: &mut SurfaceHierarchy, released: bool) {
        if self.retired.get() {
            return;
        }
        self.dragging.set(false);
        self.next_target_revision();
        self.unwatch_dock_target(t);
        let Some(manager) = self.manager() else {
            return;
        };
        let docked = self.docked.take().is_some();
        if let Some(preview) = self.preview.take().and_then(|id| manager.window_by_id(id)) {
            if released && !docked {
                settle_preview(&manager, &preview);
                preview.activate(t);
            } else {
                preview.set_opacity(0.);
                let id = preview.id();
                let weak = Rc::downgrade(&manager);
                manager.run_later(
                    SETTLE_DELAY,
                    Box::new(move |_| {
                        if let Some(manager) = weak.upgrade() {
                            if let Some(kept) = manager.window_by_id(id) {
                                settle_preview(&manager, &kept);
                            }
                        }
                    }),
                );
            }
        }
        if let Some(window) = self.moving.replace(Weak::new()).upgrade() {
            // Source hit test must still exclude the dragged node.
            if released {
                if let Some(seat) = manager.seat() {
                    let below = find_target_surface(t, seat.pointer_location())
                        .and_then(|hit| manager.window_for_surface(t, hit.surface));
                    if let Some(below) = below.filter(|w| {
                        w.id() != window.id()
                            && w.process_id() > 0
                            && w.process_id() == window.process_id()
                    }) {
                        self.drop_window.set(Some(below.id()));
                    }
                }
            }
            block_target(&window, false);
            let handler = manager.event_handler();
            if handler
                .dragged_window()
                .is_some_and(|w| w.id() == window.id())
            {
                handler.complete_drag(
                    t,
                    if released {
                        DragResult::Success
                    } else {
                        DragResult::Revert
                    },
                );
            }
        }
        if let Some((attached, style)) = self.window_for_surface().zip(self.animation_style.take())
        {
            set_animation_style(&attached, style);
        }
    }
    fn detach(&self, t: &mut SurfaceHierarchy) {
        let Some((surface, observer)) = self.attached.get() else {
            return;
        };
        if let Some(w) = self.window_for_surface() {
            if self.moving_window().is_some_and(|m| m.id() == w.id()) {
                self.stop_move(t);
            }
            if let Some(style) = self.animation_style.get() {
                set_animation_style(&w, style);
            }
        }
        self.animation_style.set(None);
        if self.dock_target.get().is_some_and(|(s, _)| s == surface) {
            self.dock_target.set(None);
        }
        t.remove_surface_observer(surface, observer);
        self.attached.set(None);
    }
    pub fn shutdown(&self, t: &mut SurfaceHierarchy) {
        if self.retired.replace(true) {
            return;
        }
        self.next_target_revision();
        if let Some(manager) = self.manager() {
            if let Some(seat) = manager.seat() {
                if let Some((current, this)) =
                    seat.drag().window_delegate().zip(self.this.upgrade())
                {
                    let this: Rc<dyn DragWindowDelegate> = this;
                    if Rc::ptr_eq(&current, &this) {
                        seat.drag().set_window_delegate(None);
                    }
                }
                if let Some(id) = self.start_observer.take() {
                    seat.drag().remove_start_observer(id);
                }
            }
            if let Some(id) = self.manager_observer.take() {
                manager.remove_observer(id);
            }
        }
        self.unwatch_dock_target(t);
        self.stop_move(t);
        self.detach(t);
        self.dragging.set(false);
    }
}
impl DragStartObserver for ToplevelDrag {
    fn on_drag_started(&self, t: &mut SurfaceHierarchy) {
        if self.is_dragging() || self.retired.get() {
            return;
        }
        let Some(manager) = self.manager() else {
            return;
        };
        let Some(seat) = manager.seat() else {
            return;
        };
        if seat
            .drag()
            .source()
            .is_none_or(|source| !Rc::ptr_eq(&source, &self.source))
        {
            return;
        }
        self.dragging.set(true);
        self.drag_start.set(seat.pointer_location());
        self.pointer.set(seat.pointer_location());
        self.preview_hidden.set(false);
        if let Some(this) = self.this.upgrade() {
            let this: Rc<dyn DragWindowDelegate> = this;
            seat.drag().set_window_delegate(Some(&this));
        }
        if let Some(w) = self.window_for_surface() {
            self.start_move(t, &w);
        }
    }
}
impl WindowManagerObserver for ToplevelDrag {
    fn on_window_added(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if self.retired.get()
            || self.attached_surface().is_none()
            || self.attached_surface() != w.root_surface()
        {
            return;
        }
        let Some(manager) = self.manager() else {
            return;
        };
        if let Some(style) = animation_style(w) {
            self.animation_style.set(Some(style));
            set_animation_style(w, AnimationStyle::None);
        }
        if let Some(seat) = manager.seat() {
            let origin = seat.pointer_location().to_point() - self.offset.get();
            let delta = origin - w.content_bounds().top_left();
            w.set_bounds(t, w.bounds().translated(delta.x, delta.y));
        }
        if self.is_dragging() {
            w.set_drag_preview(true);
            w.set_presentation_scale(preview_scale(w), grab_point(&manager, w), false);
            self.preview.set(Some(w.id()));
            self.preview_width.set(w.bounds().width());
            self.update_crossfade(t);
            self.start_move(t, w);
        }
    }
    fn on_window_removed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if self.moving_window().is_some_and(|m| m.id() == w.id()) {
            self.moving.replace(Weak::new());
        }
        if self.attached_surface().is_none() || self.attached_surface() != w.root_surface() {
            return;
        }
        self.detach(t);
        if let Some(target) = self
            .drop_window
            .take()
            .and_then(|id| self.manager()?.window_by_id(id))
        {
            target.activate(t);
        }
    }
}
impl SurfaceObserver for ToplevelDrag {
    fn on_surface_destroying(&self, t: &mut SurfaceHierarchy, surface: SurfaceId) {
        if self.dock_target.get().is_some_and(|(s, _)| s == surface) {
            self.dock_target.set(None);
        }
        if self.attached_surface() == Some(surface) {
            self.detach(t);
        }
    }
    fn on_surface_commit(&self, t: &mut SurfaceHierarchy, surface: SurfaceId) {
        if let Some((manager, preview)) = self.manager().zip(self.preview_window()) {
            if self.attached_surface() == Some(surface)
                && self.is_dragging()
                && preview.bounds().width() != self.preview_width.get()
            {
                self.preview_width.set(preview.bounds().width());
                preview.set_presentation_scale(
                    preview_scale(&preview),
                    grab_point(&manager, &preview),
                    false,
                );
            }
        }
        if self.dock_target.get().is_some_and(|(s, _)| s == surface) {
            self.unwatch_dock_target(t);
            self.preview_hidden.set(true);
            self.update_crossfade(t);
        }
    }
}
impl DragWindowDelegate for ToplevelDrag {
    fn drag_moved(&self, location: PointF) {
        let weak = self.this.clone();
        self.dispatcher.mutate_when_idle(move |t| {
            if let Some(s) = weak.upgrade() {
                s.move_drag(t, location);
            }
        });
    }
    fn drag_moved_in_tree(&self, t: &mut SurfaceHierarchy, location: PointF) {
        self.move_drag(t, location);
    }
    fn drag_target_changed(&self, target: Option<SurfaceId>, accepted: bool) {
        let revision = self.next_target_revision();
        let weak = self.this.clone();
        self.dispatcher.mutate_when_idle(move |t| {
            if let Some(s) = weak
                .upgrade()
                .filter(|s| s.target_revision.get() == revision)
            {
                s.apply_target(t, target, accepted);
            }
        });
    }
    fn drag_target_changed_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        target: Option<SurfaceId>,
        accepted: bool,
    ) {
        self.next_target_revision();
        self.apply_target(t, target, accepted);
    }
    fn drag_ended(&self, released: bool) {
        let weak = self.this.clone();
        self.dispatcher.mutate_when_idle(move |t| {
            if let Some(s) = weak.upgrade() {
                s.end_drag(t, released);
            }
        });
    }
    fn drag_ended_in_tree(&self, t: &mut SurfaceHierarchy, released: bool) {
        self.end_drag(t, released);
    }
}
impl Drop for ToplevelDrag {
    fn drop(&mut self) {
        // Native binding normally invokes shutdown with the live hierarchy.
        // Fallback for a host retiring the binding directly.
        if self.retired.get() {
            return;
        }
        let manager = self.manager.clone();
        let attached = self.attached.take();
        let dock = self.dock_target.take();
        let moving = self.moving.get_mut().clone();
        let style = self.animation_style.take();
        let start = self.start_observer.take();
        let observer = self.manager_observer.take();
        let dragging = self.dragging.get();
        self.dispatcher.mutate_when_idle(move |t| {
            if let Some(manager) = manager.upgrade() {
                if let Some(seat) = manager.seat() {
                    if dragging && seat.drag().window_delegate().is_none() {
                        seat.drag().set_window_delegate(None);
                    }
                    if let Some(id) = start {
                        seat.drag().remove_start_observer(id);
                    }
                }
                if let Some(id) = observer {
                    manager.remove_observer(id);
                }
                if let Some(w) = moving.upgrade() {
                    block_target(&w, false);
                    if manager
                        .event_handler()
                        .dragged_window()
                        .is_some_and(|m| m.id() == w.id())
                    {
                        manager.event_handler().complete_drag(t, DragResult::Revert);
                    }
                }
                if let Some((surface, _)) = attached {
                    if let Some((w, style)) = manager.window_for_root_surface(surface).zip(style) {
                        set_animation_style(&w, style);
                    }
                }
            }
            if let Some((id, o)) = dock.filter(|(id, _)| attached.is_none_or(|(s, _)| s != *id)) {
                t.remove_surface_observer(id, o);
            }
            if let Some((id, o)) = attached {
                t.remove_surface_observer(id, o);
            }
        });
    }
}
