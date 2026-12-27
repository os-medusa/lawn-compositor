// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/display/extended_mouse_warp_controller.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    evdev_codes as ev,
    event_sink::EventSink,
    gesture_filter::GestureFilter,
    pointer_gesture_delegate::{GestureType, GestureUpdate},
    relative_pointer_delegate::RelativeMotion,
    seat::Seat,
    seat_observer::{SeatObserver, SeatObserverId},
    types::{KeyboardModifierLayout, ShortcutConvention, Timestamp},
};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
    },
    render::output_scheduler::monotonic_now,
    scene::node::NodeRef,
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::{Point, PointF, Rect, Size},
    signal::{Signal, Subscription},
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    rc::{Rc, Weak},
};
/// Source DisplayManager's input-facing contract. The logical topology
/// fallback is used without a manager; the real display host is a separate port.
pub trait DisplayInput {
    fn is_publishing(&self) -> bool;
    fn desktop_bounds(&self) -> Rect;
    fn normalized_to_global(&self, position: PointF) -> PointF;
    fn touchscreen_to_global(&self, position: PointF) -> Option<PointF>;
}
/// Source input::PhysicalKeySink observes evdev before the per-device Alt/Meta swap.
pub trait PhysicalKeySink {
    fn on_physical_key(&self, physical: u32, pressed: bool);
}
type TreeMotion = dyn Fn(&mut SurfaceHierarchy, PointF);
type VtSwitch = Rc<dyn Fn(i32)>;
pub struct InputManager {
    this: Weak<Self>,
    seat: Rc<Seat>,
    dispatcher: SurfaceDispatcher,
    event_loop: Rc<EventLoop>,
    observer: Cell<Option<SeatObserverId>>,
    display: RefCell<Option<Weak<dyn DisplayInput>>>,
    physical_key_sink: RefCell<Option<Weak<dyn PhysicalKeySink>>>,
    event_sink: RefCell<Option<Weak<dyn EventSink>>>,
    gesture_filter: RefCell<Option<Weak<dyn GestureFilter>>>,
    gesture_claimed: Cell<bool>,
    secure_keys: RefCell<BTreeSet<u32>>,
    positional_keys: RefCell<BTreeMap<u32, u32>>,
    vt_switch: RefCell<Option<VtSwitch>>,
    vt_keys: RefCell<BTreeSet<u32>>,
    motion_consumed: Cell<bool>,
    held_buttons: RefCell<BTreeSet<u32>>,
    synthesize_pending: Cell<bool>,
    bounds: Cell<Size>,
    topology: RefCell<Vec<Rect>>,
    device_bounds: Cell<Size>,
    device_scale: Cell<f64>,
    pointer_position: Cell<PointF>,
    pointer_placed: Cell<bool>,
    pointer_layout: RefCell<Vec<Rect>>,
    absolute_position: Cell<Option<PointF>>,
    touch_locations: RefCell<BTreeMap<i32, PointF>>,
    consumed_touches: RefCell<BTreeSet<i32>>,
    secure_touch: Cell<Option<i32>>,
    fallback_cursor: RefCell<Option<NodeRef>>,
    fallback_hotspot: Cell<Point>,
    pub user_activity: Signal<()>,
    pub pointer_moved: Signal<PointF>,
    tree_motion: RefCell<Vec<Weak<TreeMotion>>>,
}
impl InputManager {
    pub fn new(
        seat: Rc<Seat>,
        dispatcher: SurfaceDispatcher,
        event_loop: Rc<EventLoop>,
    ) -> Rc<Self> {
        let this = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            seat,
            dispatcher,
            event_loop,
            observer: Cell::new(None),
            display: RefCell::default(),
            physical_key_sink: RefCell::default(),
            event_sink: RefCell::default(),
            gesture_filter: RefCell::default(),
            gesture_claimed: Cell::new(false),
            secure_keys: RefCell::default(),
            positional_keys: RefCell::default(),
            vt_switch: RefCell::default(),
            vt_keys: RefCell::default(),
            motion_consumed: Cell::new(false),
            held_buttons: RefCell::default(),
            synthesize_pending: Cell::new(false),
            bounds: Cell::default(),
            topology: RefCell::default(),
            device_bounds: Cell::default(),
            device_scale: Cell::new(1.),
            pointer_position: Cell::default(),
            pointer_placed: Cell::new(false),
            pointer_layout: RefCell::default(),
            absolute_position: Cell::new(None),
            touch_locations: RefCell::default(),
            consumed_touches: RefCell::default(),
            secure_touch: Cell::new(None),
            fallback_cursor: RefCell::default(),
            fallback_hotspot: Cell::default(),
            user_activity: Signal::default(),
            tree_motion: RefCell::default(),
            pointer_moved: Signal::default(),
        });
        let observer: Rc<dyn SeatObserver> = this.clone();
        this.observer.set(Some(this.seat.add_observer(&observer)));
        let weak = Rc::downgrade(&this);
        this.seat
            .pointer_constraints()
            .set_warp(Some(Rc::new(move |t, position| {
                if let Some(this) = weak.upgrade() {
                    this.pointer_position.set(this.clamp(position));
                    this.dispatch_motion(t, monotonic_now(), None);
                }
            })));
        this
    }
    pub(crate) fn surface_dispatcher(&self) -> &SurfaceDispatcher {
        &self.dispatcher
    }
    pub fn seat(&self) -> &Rc<Seat> {
        &self.seat
    }
    /// Source pointerMoved's synchronous scene-mutating observers. Emitted at
    /// the same post-clamp point as pointer_moved, before normal sink dispatch;
    /// subscribers receive the already borrowed tree, never a deferred reacquisition.
    pub fn observe_pointer_in_tree(
        self: &Rc<Self>,
        handler: impl Fn(&mut SurfaceHierarchy, PointF) + 'static,
    ) -> Subscription {
        let handler: Rc<TreeMotion> = Rc::new(handler);
        let w = Rc::downgrade(&handler);
        self.tree_motion.borrow_mut().push(w.clone());
        let owner = Rc::downgrade(self);
        Subscription::new(move || {
            if let Some(owner) = owner.upgrade() {
                owner
                    .tree_motion
                    .borrow_mut()
                    .retain(|other| !other.ptr_eq(&w));
            }
            drop(handler);
        })
    }
    pub fn set_display_manager(&self, display: Option<&Rc<dyn DisplayInput>>) {
        self.display.replace(display.map(Rc::downgrade));
    }
    fn display_manager(&self) -> Option<Rc<dyn DisplayInput>> {
        self.display.borrow().as_ref().and_then(Weak::upgrade)
    }
    pub fn set_physical_key_sink(&self, sink: Option<&Rc<dyn PhysicalKeySink>>) {
        self.physical_key_sink.replace(sink.map(Rc::downgrade));
    }
    fn notify_physical_key(&self, code: u32, pressed: bool) {
        let sink = self
            .physical_key_sink
            .borrow()
            .as_ref()
            .and_then(Weak::upgrade);
        if let Some(s) = sink {
            s.on_physical_key(code, pressed);
        }
    }
    pub fn set_event_sink(&self, sink: Option<&Rc<dyn EventSink>>) {
        self.event_sink.replace(sink.map(Rc::downgrade));
    }
    pub fn event_sink(&self) -> Option<Rc<dyn EventSink>> {
        self.event_sink.borrow().as_ref().and_then(Weak::upgrade)
    }
    pub fn set_gesture_filter(&self, filter: Option<&Rc<dyn GestureFilter>>) {
        self.gesture_filter.replace(filter.map(Rc::downgrade));
    }
    fn gesture_filter(&self) -> Option<Rc<dyn GestureFilter>> {
        self.gesture_filter
            .borrow()
            .as_ref()
            .and_then(Weak::upgrade)
    }
    pub fn set_vt_switch_handler(&self, handler: Option<VtSwitch>) {
        self.vt_switch.replace(handler);
    }
    pub fn set_bounds(&self, t: &mut SurfaceHierarchy, bounds: Size) {
        self.topology.borrow_mut().clear();
        self.bounds.set(bounds);
        self.warp_pointer(t, self.pointer_position());
    }
    pub fn set_topology(&self, t: &mut SurfaceHierarchy, displays: &[Rect], primary: Rect) {
        let topology: Vec<_> = displays.iter().copied().filter(|r| !r.is_empty()).collect();
        let union = topology
            .iter()
            .copied()
            .fold(Rect::default(), |a, b| a.united(b));
        self.bounds.set(union.size());
        self.topology.replace(topology.clone());
        if topology.is_empty() {
            self.warp_pointer(t, self.pointer_position());
            return;
        }
        let previous = self.pointer_layout.replace(topology.clone());
        if !self.pointer_placed.replace(true) {
            let start = if primary.is_empty() {
                topology[0]
            } else {
                primary
            };
            self.warp_pointer(
                t,
                PointF::new(
                    f64::from(start.x()) + f64::from(start.width()) / 2.,
                    f64::from(start.y()) + f64::from(start.height()) / 2.,
                ),
            );
            return;
        }
        if previous.len() == topology.len() {
            let p = self.pointer_position();
            for (from, to) in previous.iter().zip(&topology) {
                if !contains(*from, p) {
                    continue;
                }
                let to = PointF::new(
                    f64::from(to.x())
                        + (p.x - f64::from(from.x())) * f64::from(to.width())
                            / f64::from(from.width()),
                    f64::from(to.y())
                        + (p.y - f64::from(from.y())) * f64::from(to.height())
                            / f64::from(from.height()),
                );
                self.warp_pointer(t, to);
                return;
            }
        }
        self.warp_pointer(t, self.pointer_position());
    }
    pub fn topology(&self) -> Vec<Rect> {
        self.topology.borrow().clone()
    }
    pub fn bounds(&self) -> Size {
        self.bounds.get()
    }
    pub fn set_device_scale(&self, scale: f64) {
        if scale.is_finite() && scale > 0. {
            self.device_scale.set(scale);
        }
    }
    pub fn set_device_bounds(&self, bounds: Size) {
        self.device_bounds.set(bounds);
    }
    pub fn device_bounds(&self) -> Size {
        if self.device_bounds.get().is_empty() {
            self.bounds()
        } else {
            self.device_bounds.get()
        }
    }
    pub fn pointer_position(&self) -> PointF {
        self.pointer_position.get()
    }
    pub fn is_pointer_button_held(&self) -> bool {
        !self.held_buttons.borrow().is_empty()
    }
    fn clamp(&self, position: PointF) -> PointF {
        let topology = self.topology.borrow();
        if !topology.is_empty() {
            if topology.iter().any(|r| contains(*r, position)) {
                return position;
            }
            let mut nearest = PointF::default();
            let mut nearest_distance = f64::MAX;
            for r in topology.iter() {
                let candidate = PointF::new(
                    position.x.clamp(f64::from(r.x()), f64::from(r.right() - 1)),
                    position
                        .y
                        .clamp(f64::from(r.y()), f64::from(r.bottom() - 1)),
                );
                let delta = position - candidate;
                let distance = delta.x * delta.x + delta.y * delta.y;
                if distance < nearest_distance {
                    nearest = candidate;
                    nearest_distance = distance;
                }
            }
            return nearest;
        }
        if self.bounds().is_empty() {
            return position;
        }
        let physical = self.device_bounds.get();
        if !physical.is_empty() {
            let scale = self.device_scale.get();
            return PointF::new(
                position.x.clamp(0., f64::from(physical.width - 1) / scale),
                position.y.clamp(0., f64::from(physical.height - 1) / scale),
            );
        }
        PointF::new(
            position.x.clamp(0., f64::from(self.bounds().width - 1)),
            position.y.clamp(0., f64::from(self.bounds().height - 1)),
        )
    }
    pub fn warp_pointer(&self, t: &mut SurfaceHierarchy, position: PointF) {
        self.pointer_position.set(self.clamp(position));
        self.seat.update_cursor_position(t, self.pointer_position());
        self.update_fallback_cursor();
    }
    pub fn synthesize_motion(&self) {
        if self.synthesize_pending.replace(true) {
            return;
        }
        let weak = self.this.clone();
        self.event_loop.post(move |_| {
            if let Some(this) = weak.upgrade() {
                let weak = Rc::downgrade(&this);
                this.dispatcher.mutate_when_idle(move |t| {
                    if let Some(this) = weak.upgrade() {
                        this.synthesize_pending_motion(t);
                    }
                });
            }
        });
    }
    fn synthesize_pending_motion(&self, t: &mut SurfaceHierarchy) {
        self.seat.drag().flush_pending(t);
        self.synthesize_pending.set(false);
        if self.seat.was_shutdown()
            || self.seat.pressed_buttons() != 0
            || self.seat.drag().grabs_input()
            || self.seat.cursor_hidden_by_touch()
        {
            return;
        }
        if self
            .seat
            .session_gate()
            .is_some_and(|gate| gate.restricts_input())
        {
            return;
        }
        self.dispatch_motion(t, monotonic_now(), None);
    }
    pub fn set_fallback_cursor(&self, node: Option<NodeRef>, hotspot: Point) {
        self.fallback_cursor.replace(node);
        self.fallback_hotspot.set(hotspot);
        self.update_fallback_cursor();
    }
    fn update_fallback_cursor(&self) {
        let node = self.fallback_cursor.borrow().clone();
        if let Some(node) = node {
            let position = self.pointer_position().to_point() - self.fallback_hotspot.get();
            let visible =
                !self.seat.has_client_cursor_request() && !self.seat.cursor_hidden_by_touch();
            node.with(|n| {
                n.set_position(position);
                n.set_visible(visible);
            });
        }
    }
    fn dispatch_motion(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        relative: Option<&RelativeMotion>,
    ) {
        self.seat.drag().flush_pending(t);
        self.seat.set_cursor_hidden_by_touch(t, false);
        self.seat.update_cursor_position(t, self.pointer_position());
        if let Some(gate) = self.seat.session_gate().filter(|g| g.restricts_input()) {
            if let Some(sink) = gate.secure_input() {
                sink.pointer_motion_in_tree(t, timestamp, self.pointer_position());
            }
            self.update_fallback_cursor();
            return;
        }
        self.pointer_moved.emit(self.pointer_position());
        let snapshot = self.tree_motion.borrow().clone();
        for weak in snapshot {
            if let Some(observer) = weak.upgrade() {
                observer(t, self.pointer_position());
            }
        }
        self.seat.begin_pointer_motion();
        let consumed = !self.seat.drag().grabs_input()
            && self.event_sink().is_some_and(|sink| {
                sink.pointer_motion_in_tree(t, timestamp, self.pointer_position())
            });
        if !consumed {
            self.seat
                .on_pointer_motion(t, timestamp, self.pointer_position(), relative);
        }
        self.seat.end_pointer_motion();
        self.update_fallback_cursor();
        self.motion_consumed.set(consumed);
    }
    fn move_pointer(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        mut target: PointF,
        relative: RelativeMotion,
    ) {
        let constraints = self.seat.pointer_constraints();
        if constraints.is_locked() {
            target = self.pointer_position();
        } else {
            target = constraints.confine(t, self.pointer_position(), target);
        }
        self.pointer_position.set(self.clamp(target));
        self.dispatch_motion(t, timestamp, Some(&relative));
    }
    pub fn on_pointer_motion(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        delta: PointF,
        unaccelerated: PointF,
    ) {
        self.user_activity.emit(());
        let logical = if self.topology.borrow().is_empty() {
            delta / self.device_scale.get()
        } else {
            delta
        };
        self.move_pointer(
            t,
            timestamp,
            self.pointer_position() + logical,
            RelativeMotion {
                delta: logical,
                unaccelerated,
            },
        );
    }
    fn move_absolute(&self, t: &mut SurfaceHierarchy, timestamp: Timestamp, target: PointF) {
        let delta = self
            .absolute_position
            .replace(Some(target))
            .map(|old| target - old)
            .unwrap_or_default();
        self.move_pointer(
            t,
            timestamp,
            target,
            RelativeMotion {
                delta,
                unaccelerated: delta,
            },
        );
    }
    pub fn on_pointer_motion_absolute(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        position: PointF,
    ) {
        self.user_activity.emit(());
        self.move_absolute(t, timestamp, position / self.device_scale.get());
    }
    pub fn on_pointer_motion_logical(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        position: PointF,
    ) {
        self.user_activity.emit(());
        let delta = position - self.pointer_position();
        self.move_pointer(
            t,
            timestamp,
            position,
            RelativeMotion {
                delta,
                unaccelerated: delta,
            },
        );
    }
    fn desktop_bounds(&self) -> Rect {
        let topology = self.topology.borrow();
        if topology.is_empty() {
            Rect::from(self.bounds())
        } else {
            topology
                .iter()
                .copied()
                .fold(Rect::default(), |a, b| a.united(b))
        }
    }
    fn normalized_in(rect: Rect, position: PointF) -> PointF {
        PointF::new(
            f64::from(rect.x()) + position.x * f64::from(rect.width()),
            f64::from(rect.y()) + position.y * f64::from(rect.height()),
        )
    }
    pub fn on_pointer_motion_normalized(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        position: PointF,
    ) {
        self.user_activity.emit(());
        if let Some(display) = self.display_manager() {
            if display.is_publishing() || display.desktop_bounds().is_empty() {
                return;
            }
            self.move_absolute(t, timestamp, display.normalized_to_global(position));
            return;
        }
        let desktop = self.desktop_bounds();
        if !desktop.is_empty() {
            self.move_absolute(t, timestamp, Self::normalized_in(desktop, position));
        }
    }
    pub fn on_pointer_button(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        button: u32,
        pressed: bool,
    ) {
        self.seat.drag().flush_pending(t);
        self.user_activity.emit(());
        if pressed {
            self.held_buttons.borrow_mut().insert(button);
        } else {
            self.held_buttons.borrow_mut().remove(&button);
        }
        if let Some(gate) = self.seat.session_gate().filter(|g| g.restricts_input()) {
            if let Some(sink) = gate.secure_input() {
                sink.pointer_button_in_tree(t, timestamp, self.pointer_position(), button, pressed);
            }
            if !pressed {
                let translated = self.seat.key_translator().translate_button(button, false);
                self.seat.update_pointer_button_state(translated, false);
                self.seat.end_pointer_grab_if_released(t);
            }
            return;
        }
        if pressed
            && self
                .display_manager()
                .is_some_and(|d| d.desktop_bounds().is_empty())
        {
            return;
        }
        let button = self.seat.key_translator().translate_button(button, pressed);
        if pressed {
            self.seat.set_cursor_hidden_by_touch(t, false);
            self.update_fallback_cursor();
        }
        self.seat.update_cursor_position(t, self.pointer_position());
        if !pressed {
            self.seat.update_pointer_button_state(button, false);
        }
        let consumed = !self.seat.drag().grabs_input()
            && self.event_sink().is_some_and(|sink| {
                sink.pointer_button_in_tree(t, timestamp, self.pointer_position(), button, pressed)
            });
        if !consumed {
            self.seat
                .on_pointer_button(t, timestamp, self.pointer_position(), button, pressed);
        } else if !pressed {
            self.seat.release_pointer_button(t, timestamp, button);
        }
        self.update_fallback_cursor();
    }
    fn touch_location(&self, normalized: PointF) -> Option<PointF> {
        if let Some(display) = self.display_manager() {
            return if display.is_publishing() {
                None
            } else {
                display.touchscreen_to_global(normalized)
            };
        }
        let desktop = self.desktop_bounds();
        (!desktop.is_empty()).then(|| Self::normalized_in(desktop, normalized))
    }
    pub fn on_touch_down(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        id: i32,
        normalized: PointF,
    ) {
        self.seat.drag().flush_pending(t);
        self.user_activity.emit(());
        let Some(location) = self.touch_location(normalized) else {
            return;
        };
        self.touch_locations.borrow_mut().insert(id, location);
        if self.seat.pressed_buttons() == 0 && !self.seat.drag().grabs_input() {
            self.seat.set_cursor_hidden_by_touch(t, true);
        }
        if let Some(gate) = self.seat.session_gate().filter(|g| g.restricts_input()) {
            self.seat.on_touch_cancel(t);
            let Some(sink) = gate
                .secure_input()
                .filter(|_| self.secure_touch.get().is_none())
            else {
                return;
            };
            self.secure_touch.set(Some(id));
            sink.pointer_motion_in_tree(t, timestamp, location);
            sink.pointer_button_in_tree(t, timestamp, location, ev::BTN_LEFT, true);
            return;
        }
        if !self.seat.drag().grabs_input()
            && self
                .event_sink()
                .is_some_and(|sink| sink.touch_down_in_tree(t, timestamp, id, location))
        {
            self.consumed_touches.borrow_mut().insert(id);
            return;
        }
        self.seat.on_touch_down(t, timestamp, id, location);
    }
    pub fn on_touch_motion(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        id: i32,
        normalized: PointF,
    ) {
        self.seat.drag().flush_pending(t);
        let Some(location) = self
            .touch_location(normalized)
            .filter(|_| self.touch_locations.borrow().contains_key(&id))
        else {
            return;
        };
        self.user_activity.emit(());
        self.touch_locations.borrow_mut().insert(id, location);
        if let Some(gate) = self.seat.session_gate().filter(|g| g.restricts_input()) {
            self.seat.on_touch_cancel(t);
            if let Some(sink) = gate
                .secure_input()
                .filter(|_| self.secure_touch.get() == Some(id))
            {
                sink.pointer_motion_in_tree(t, timestamp, location);
            }
            return;
        }
        let consumed = self.consumed_touches.borrow().contains(&id);
        if consumed {
            if let Some(sink) = self.event_sink() {
                sink.touch_motion_in_tree(t, timestamp, id, location);
            }
            return;
        }
        if self
            .event_sink()
            .is_some_and(|sink| sink.touch_motion_in_tree(t, timestamp, id, location))
        {
            self.consumed_touches.borrow_mut().insert(id);
            return;
        }
        self.seat.on_touch_motion(t, timestamp, id, location);
    }
    pub fn on_touch_up(&self, t: &mut SurfaceHierarchy, timestamp: Timestamp, id: i32) {
        self.seat.drag().flush_pending(t);
        let Some(location) = self.touch_locations.borrow_mut().remove(&id) else {
            return;
        };
        self.user_activity.emit(());
        if self.secure_touch.get() == Some(id) {
            self.secure_touch.set(None);
            if let Some(sink) = self.seat.session_gate().and_then(|g| g.secure_input()) {
                sink.pointer_button_in_tree(t, timestamp, location, ev::BTN_LEFT, false);
            }
            return;
        }
        let consumed = self.consumed_touches.borrow_mut().remove(&id);
        if consumed {
            if let Some(sink) = self.event_sink() {
                sink.touch_up_in_tree(t, timestamp, id);
            }
            return;
        }
        if self
            .event_sink()
            .is_some_and(|sink| sink.touch_up_in_tree(t, timestamp, id))
        {
            return;
        }
        self.seat.on_touch_up(t, timestamp, id);
    }
    pub fn on_touch_cancel(&self, t: &mut SurfaceHierarchy, timestamp: Timestamp) {
        self.seat.drag().flush_pending(t);
        if let Some(id) = self.secure_touch.take() {
            let location = self
                .touch_locations
                .borrow()
                .get(&id)
                .copied()
                .unwrap_or_default();
            if let Some(sink) = self.seat.session_gate().and_then(|g| g.secure_input()) {
                sink.pointer_button_in_tree(t, timestamp, location, ev::BTN_LEFT, false);
            }
        }
        if let Some(sink) = self.event_sink() {
            sink.touch_cancel_in_tree(t, timestamp);
        }
        self.consumed_touches.borrow_mut().clear();
        self.touch_locations.borrow_mut().clear();
        self.seat.on_touch_cancel(t);
    }
    pub fn on_touch_frame(&self, _: Timestamp) {
        self.seat.on_touch_frame();
    }
    pub fn on_pointer_axis(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        offset: PointF,
        discrete: bool,
    ) {
        self.seat.drag().flush_pending(t);
        self.user_activity.emit(());
        if let Some(gate) = self.seat.session_gate().filter(|g| g.restricts_input()) {
            if let Some(sink) = gate.secure_input() {
                sink.pointer_axis_in_tree(t, timestamp, self.pointer_position(), offset, discrete);
            }
            return;
        }
        if self.seat.drag().grabs_input() {
            return;
        }
        self.seat.set_cursor_hidden_by_touch(t, false);
        self.update_fallback_cursor();
        if !self.event_sink().is_some_and(|sink| {
            sink.pointer_axis_in_tree(t, timestamp, self.pointer_position(), offset, discrete)
        }) {
            self.seat
                .on_pointer_axis(t, timestamp, self.pointer_position(), offset, discrete);
        }
    }
    pub fn on_pointer_axis_stop(&self, t: &mut SurfaceHierarchy, timestamp: Timestamp) {
        self.seat.drag().flush_pending(t);
        self.user_activity.emit(());
        if let Some(gate) = self.seat.session_gate().filter(|g| g.restricts_input()) {
            if let Some(sink) = gate.secure_input() {
                sink.pointer_axis_stop_in_tree(t, timestamp, self.pointer_position());
            }
            return;
        }
        if self.seat.drag().grabs_input() {
            return;
        }
        if !self.event_sink().is_some_and(|sink| {
            sink.pointer_axis_stop_in_tree(t, timestamp, self.pointer_position())
        }) {
            self.seat
                .on_pointer_axis_stop(t, timestamp, self.pointer_position());
        }
    }
    pub fn on_pointer_gesture_begin(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        kind: GestureType,
        fingers: u32,
    ) {
        self.seat.drag().flush_pending(t);
        self.user_activity.emit(());
        if self
            .seat
            .session_gate()
            .is_some_and(|g| g.restricts_input())
        {
            return;
        }
        let claimed = self
            .gesture_filter()
            .is_some_and(|filter| filter.claim_gesture(timestamp, kind, fingers));
        self.gesture_claimed.set(claimed);
        if !claimed {
            self.seat.on_pointer_gesture_begin(
                t,
                timestamp,
                self.pointer_position(),
                kind,
                fingers,
            );
        }
    }
    pub fn on_pointer_gesture_update(
        &self,
        timestamp: Timestamp,
        kind: GestureType,
        delta: PointF,
        unaccelerated: PointF,
        scale: f64,
        rotation: f64,
    ) {
        self.user_activity.emit(());
        let delta = if self.topology.borrow().is_empty() {
            delta / self.device_scale.get()
        } else {
            delta
        };
        let update = GestureUpdate {
            delta,
            unaccelerated_delta: unaccelerated,
            scale,
            rotation,
        };
        if self.gesture_claimed.get() {
            if let Some(filter) = self.gesture_filter() {
                filter.on_gesture_update(timestamp, &update);
            }
            return;
        }
        self.seat
            .on_pointer_gesture_update(timestamp, kind, &update);
    }
    pub fn on_pointer_gesture_end(&self, timestamp: Timestamp, kind: GestureType, cancelled: bool) {
        self.user_activity.emit(());
        if self.gesture_claimed.replace(false) {
            if let Some(filter) = self.gesture_filter() {
                filter.on_gesture_end(timestamp, cancelled);
            }
            return;
        }
        self.seat.on_pointer_gesture_end(timestamp, kind, cancelled);
    }
    fn positional_key(&self, code: u32, layout: KeyboardModifierLayout) -> u32 {
        if self.seat.shortcut_convention() != ShortcutConvention::Command
            || layout == KeyboardModifierLayout::Apple
        {
            return code;
        }
        match code {
            ev::KEY_LEFTALT => ev::KEY_LEFTMETA,
            ev::KEY_LEFTMETA => ev::KEY_LEFTALT,
            ev::KEY_RIGHTALT | ev::KEY_RIGHTMETA => {
                if self.seat.xkb_tracker().base_keysym(ev::KEY_RIGHTALT)
                    == xkbcommon::xkb::keysyms::KEY_ISO_Level3_Shift
                {
                    return code;
                }
                if code == ev::KEY_RIGHTALT {
                    ev::KEY_RIGHTMETA
                } else {
                    ev::KEY_RIGHTALT
                }
            }
            _ => code,
        }
    }
    fn vt_for_key(&self, code: u32) -> i32 {
        let keys = self.positional_keys.borrow();
        if !(keys.contains_key(&ev::KEY_LEFTCTRL) || keys.contains_key(&ev::KEY_RIGHTCTRL))
            || !(keys.contains_key(&ev::KEY_LEFTALT) || keys.contains_key(&ev::KEY_RIGHTALT))
        {
            return 0;
        }
        match code {
            ev::KEY_F1..=ev::KEY_F10 => (code - ev::KEY_F1 + 1) as i32,
            ev::KEY_F11 => 11,
            ev::KEY_F12 => 12,
            _ => 0,
        }
    }
    pub fn on_key(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        physical: u32,
        pressed: bool,
        layout: KeyboardModifierLayout,
    ) {
        self.seat.drag().flush_pending(t);
        self.user_activity.emit(());
        let vt_switch = self.vt_switch.borrow().clone();
        if pressed {
            if let Some(handler) = vt_switch {
                let vt = self.vt_for_key(physical);
                if vt != 0 {
                    self.vt_keys.borrow_mut().insert(physical);
                    handler(vt);
                    return;
                }
            }
        } else if self.vt_keys.borrow_mut().remove(&physical) {
            return;
        }
        let code = if pressed {
            let mapped = self.positional_key(physical, layout);
            *self
                .positional_keys
                .borrow_mut()
                .entry(physical)
                .or_insert(mapped)
        } else {
            self.positional_keys
                .borrow_mut()
                .remove(&physical)
                .unwrap_or(physical)
        };
        let suppressed = self.seat.key_suppressed(code);
        if !self.seat.update_key_state(code, pressed) {
            return;
        }
        if !pressed {
            self.notify_physical_key(physical, false);
        }
        if let Some(gate) = self.seat.session_gate().filter(|g| g.restricts_input()) {
            let secure = self.secure_keys.borrow().contains(&code);
            if (!suppressed || secure)
                && !self.event_sink().is_some_and(|sink| {
                    if pressed {
                        self.notify_physical_key(physical, true);
                    }
                    sink.secure_key_in_tree(t, timestamp, code, pressed)
                })
            {
                if let Some(sink) = gate.secure_input() {
                    sink.key_in_tree(t, timestamp, code, pressed);
                }
            }
            if pressed {
                self.secure_keys.borrow_mut().insert(code);
                self.seat.suppress_key(code);
            } else {
                self.secure_keys.borrow_mut().remove(&code);
                if !suppressed {
                    self.seat.dispatch_key(timestamp, code, false);
                }
            }
            self.seat.sync_keyboard_locks();
            return;
        }
        self.secure_keys.borrow_mut().remove(&code);
        if self.seat.drag().key(code, pressed) {
            if pressed {
                self.seat.suppress_key(code);
            } else if !suppressed {
                // Finish an earlier delivered press before changing focus.
                self.seat.dispatch_key(timestamp, code, false);
            }
            if let Some(sink) = self.event_sink() {
                sink.drag_key_in_tree(t, timestamp, code, pressed);
            }
            self.seat.sync_keyboard_locks();
            self.seat.drag().flush_pending(t);
            return;
        }
        if self.event_sink().is_some_and(|sink| {
            if pressed {
                self.notify_physical_key(physical, true);
            }
            sink.key_in_tree(t, timestamp, code, pressed)
        }) {
            if pressed {
                self.seat.suppress_key(code);
            } else if !suppressed {
                self.seat.dispatch_key(timestamp, code, false);
            }
            self.seat.sync_keyboard_locks();
            return;
        }
        if !suppressed {
            self.seat.dispatch_key(timestamp, code, pressed);
        }
    }
}
fn contains(rect: Rect, p: PointF) -> bool {
    p.x >= f64::from(rect.x())
        && p.y >= f64::from(rect.y())
        && p.x < f64::from(rect.right())
        && p.y < f64::from(rect.bottom())
}
impl SeatObserver for InputManager {
    fn on_surface_focused(
        &self,
        _: &Seat,
        _: &mut SurfaceHierarchy,
        _: Option<SurfaceId>,
        _: Option<SurfaceId>,
    ) {
    }
    fn on_cursor_changed(&self, _: &Seat) {
        self.update_fallback_cursor();
    }
}
impl Drop for InputManager {
    fn drop(&mut self) {
        self.seat.pointer_constraints().set_warp(None);
        if let Some(id) = self.observer.take() {
            self.seat.remove_observer(id);
        }
    }
}
