// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/{drag_drop_operation,data_device}.cc
//           chromium/src/ash/drag_drop/drag_drop_controller.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Source DragController's grab and actual SurfaceHierarchy lifecycle.
//! All scene mutation goes through the same mutable hierarchy as Seat.
//! Callback-only cancellation marks the drag ineligible synchronously and
//! is completed with that hierarchy before the next delivery.
use super::{
    cursor_shape::CursorShape,
    drag::{DragOffer, DragOfferState},
    evdev_codes::KEY_ESC,
    hit_test::find_target_surface,
    seat::Seat,
    types::{ButtonFlags, ShortcutConvention, Timestamp, button_flag_from_evdev, fuzzy_equal},
};
use crate::{
    clipboard::selection::DataSource,
    compositor::{
        sub_surface::{AuxiliaryRoleKind, SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    scene::{
        motion::{ACCEL_20_DECEL_100, cubic_bezier},
        node::{Node, NodeRef, NodeView},
        surface_node::SurfaceNode,
    },
};
use lawn_toolkit::base::{
    geometry::{Point, PointF, Rect, RectF, SizeF, round_to_int},
    signal::{Signal, Subscription},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};
use xkbcommon::xkb;

pub trait DragWindowDelegate {
    fn drag_moved(&self, location: PointF);
    fn drag_target_changed(&self, target: Option<SurfaceId>, accepted: bool);
    fn drag_ended(&self, released: bool);
    /// Source window integration must be synchronous before hit testing or
    /// release; lightweight signal-only consumers retain their original hooks.
    fn drag_moved_in_tree(&self, _: &mut SurfaceHierarchy, location: PointF) {
        self.drag_moved(location);
    }
    fn drag_target_changed_in_tree(
        &self,
        _: &mut SurfaceHierarchy,
        target: Option<SurfaceId>,
        accepted: bool,
    ) {
        self.drag_target_changed(target, accepted);
    }
    fn drag_ended_in_tree(&self, _: &mut SurfaceHierarchy, released: bool) {
        self.drag_ended(released);
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DragStartObserverId(u64);
pub trait DragStartObserver {
    fn on_drag_started(&self, tree: &mut SurfaceHierarchy);
}

struct OfferEntry {
    offer: Weak<DragOffer>,
    _feedback: Subscription,
}

// Per-icon, not per-head: a new animation needs its first sample even if an
// earlier animation already consumed that timestamp.
#[derive(Clone, Default)]
struct IconClock {
    samples: Option<(f64, f64)>, // first and latest monotonic milliseconds
}
impl IconClock {
    fn progress(&mut self, now: f64, duration: f64) -> Option<f64> {
        if !now.is_finite() {
            return None;
        }
        let first = match self.samples {
            Some((_, last)) if now <= last => return None,
            Some((first, _)) => first,
            None => now,
        };
        self.samples = Some((first, now));
        Some(((now - first) / duration).clamp(0., 1.))
    }
}

#[derive(Clone)]
struct ReturnIcon {
    node: NodeRef,
    from: Point,
    to: Point,
    opacity: f32,
    clock: IconClock,
}
#[derive(Clone)]
struct VanishIcon {
    node: NodeRef,
    from: RectF,
    opacity: f32,
    clock: IconClock,
}
const RETURN_DURATION_MS: f64 = 250.0;
const VANISH_DURATION_MS: f64 = 200.0;

pub struct DragController {
    this: Weak<Self>,
    seat: Weak<Seat>,
    origin: Cell<Option<SurfaceId>>,
    icon: Cell<Option<SurfaceId>>,
    target: Cell<Option<SurfaceId>>,
    location: Cell<PointF>,
    source: RefCell<Option<Rc<DataSource>>>,
    offers: RefCell<Vec<OfferEntry>>,
    selected: RefCell<Weak<DragOffer>>,
    actions: Cell<u32>,
    icon_opacity: Cell<f32>,
    plain_idle_cursor: Cell<bool>,
    returns_home: Cell<bool>,
    home: Cell<PointF>,
    returning: Cell<bool>,
    return_icon: RefCell<Option<ReturnIcon>>,
    vanishes_on_drop: Cell<bool>,
    vanish_icon: RefCell<Option<VanishIcon>>,
    button: Cell<ButtonFlags>,
    touch_id: Cell<Option<i32>>,
    window: RefCell<Option<Weak<dyn DragWindowDelegate>>>,
    finishing: Cell<bool>,
    external: Cell<bool>,
    generation: Cell<u64>,
    // Pending hierarchy teardown, never a usable active drag.
    cancel_requested: Cell<bool>,
    source_connection: RefCell<Subscription>,
    observers: RefCell<BTreeMap<SurfaceId, ObserverId>>,
    start_observers: RefCell<Vec<(DragStartObserverId, Weak<dyn DragStartObserver>)>>,
    next_start_observer: Cell<u64>,
    pub started: Signal<()>,
    pub entered: Signal<(SurfaceId, PointF)>,
    pub moved: Signal<(Timestamp, PointF)>,
    pub location_changed: Signal<PointF>,
    pub left: Signal<()>,
    pub released: Signal<()>,
    pub returned: Signal<()>,
    /// Top-level compositor frame scheduler subscribes to this, and calls
    /// advance_frame with its real frameStarted timestamp.
    pub repaint_requested: Signal<()>,
    pub dropped: Signal<Rc<DragOffer>>,
    pub ended: Signal<()>,
}
impl DragController {
    pub(super) fn new(seat: Weak<Seat>) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            seat,
            origin: Cell::new(None),
            icon: Cell::new(None),
            target: Cell::new(None),
            location: Cell::new(PointF::default()),
            source: RefCell::default(),
            offers: RefCell::default(),
            selected: RefCell::default(),
            actions: Cell::new(0),
            icon_opacity: Cell::new(1.0),
            plain_idle_cursor: Cell::new(false),
            returns_home: Cell::new(false),
            home: Cell::new(PointF::default()),
            returning: Cell::new(false),
            return_icon: RefCell::default(),
            vanishes_on_drop: Cell::new(false),
            vanish_icon: RefCell::default(),
            button: Cell::new(0),
            touch_id: Cell::new(None),
            window: RefCell::default(),
            finishing: Cell::new(false),
            external: Cell::new(false),
            generation: Cell::new(0),
            cancel_requested: Cell::new(false),
            source_connection: RefCell::default(),
            observers: RefCell::default(),
            start_observers: RefCell::default(),
            next_start_observer: Cell::new(0),
            started: Signal::default(),
            entered: Signal::default(),
            moved: Signal::default(),
            location_changed: Signal::default(),
            left: Signal::default(),
            released: Signal::default(),
            returned: Signal::default(),
            repaint_requested: Signal::default(),
            dropped: Signal::default(),
            ended: Signal::default(),
        })
    }
    pub fn active(&self) -> bool {
        self.origin.get().is_some() && !self.cancel_requested.get()
    }
    pub fn busy(&self) -> bool {
        self.origin.get().is_some() || self.finishing.get()
    }
    pub fn is_external(&self) -> bool {
        self.external.get()
    }
    pub fn grabs_input(&self) -> bool {
        self.active() && !self.is_external()
    }
    pub fn origin(&self) -> Option<SurfaceId> {
        self.active().then(|| self.origin.get()).flatten()
    }
    pub fn target(&self) -> Option<SurfaceId> {
        self.active().then(|| self.target.get()).flatten()
    }
    pub fn location(&self) -> PointF {
        self.location.get()
    }
    pub fn source(&self) -> Option<Rc<DataSource>> {
        self.source.borrow().clone()
    }
    pub fn has_source(&self) -> bool {
        self.source.borrow().is_some()
    }
    pub fn touch_id(&self) -> Option<i32> {
        self.touch_id.get()
    }
    pub fn has_icon(&self) -> bool {
        self.icon.get().is_some()
    }
    pub fn icon_opacity(&self) -> f32 {
        self.icon_opacity.get()
    }
    pub fn target_accepts_drop(&self) -> bool {
        self.target().is_some() && self.selected_offer().is_some_and(|o| o.can_drop())
    }
    fn selected_offer(&self) -> Option<Rc<DragOffer>> {
        self.selected.borrow().upgrade()
    }
    fn current(&self, generation: u64) -> bool {
        self.active() && self.generation.get() == generation
    }
    fn advance(&self) -> u64 {
        let n = self.generation.get().wrapping_add(1);
        self.generation.set(n);
        n
    }
    fn observe(&self, tree: &mut SurfaceHierarchy, surface: SurfaceId) {
        if self.observers.borrow().contains_key(&surface) {
            return;
        }
        if let Some(this) = self.this.upgrade() {
            let erased: Rc<dyn SurfaceObserver> = this;
            if let Some(id) = tree.add_surface_observer(surface, &erased) {
                self.observers.borrow_mut().insert(surface, id);
            }
        }
    }
    fn unobserve_unused(&self, tree: &mut SurfaceHierarchy, surface: Option<SurfaceId>) {
        let Some(surface) = surface else {
            return;
        };
        if [self.origin.get(), self.icon.get(), self.target.get()].contains(&Some(surface)) {
            return;
        }
        let observer = self.observers.borrow_mut().remove(&surface);
        if let Some(observer) = observer {
            tree.remove_surface_observer(surface, observer);
        }
    }
    fn permitted(
        &self,
        seat: &Seat,
        tree: &SurfaceHierarchy,
        origin: SurfaceId,
        icon: Option<SurfaceId>,
        source: Option<&Rc<DataSource>>,
    ) -> bool {
        !self.busy()
            && !seat.was_shutdown()
            && tree.surface(origin).is_some()
            && !seat
                .session_gate()
                .is_some_and(|gate| gate.restricts_input())
            && icon.is_none_or(|id| {
                id != origin && tree.can_assign_auxiliary_role(id, AuxiliaryRoleKind::DragIcon)
            })
            && source.is_none_or(|s| s.alive() && !s.used())
    }
    fn begin(
        &self,
        seat: &Seat,
        tree: &mut SurfaceHierarchy,
        origin: SurfaceId,
        icon: Option<SurfaceId>,
        source: Option<Rc<DataSource>>,
        actions: u32,
        location: PointF,
        external: bool,
    ) -> bool {
        if !self.permitted(seat, tree, origin, icon, source.as_ref()) {
            return false;
        }
        if !external {
            self.release_return();
            self.finish_vanish();
            if !self.permitted(seat, tree, origin, icon, source.as_ref()) {
                return false;
            }
        }
        if icon.is_some_and(|id| !tree.assign_auxiliary_role(id, AuxiliaryRoleKind::DragIcon)) {
            return false;
        }
        self.advance();
        self.external.set(external);
        self.cancel_requested.set(false);
        if !external {
            seat.consume_drag_serials();
        }
        self.origin.set(Some(origin));
        self.icon.set(icon);
        self.actions.set(actions);
        self.location.set(location);
        self.home.set(location);
        *self.source.borrow_mut() = source.clone();
        self.observe(tree, origin);
        if let Some(source) = source {
            source.mark_used();
            let weak = self.this.clone();
            *self.source_connection.borrow_mut() = source.invalidated.connect(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.request_cancel();
                }
            });
        }
        if let Some(icon) = icon {
            self.observe(tree, icon);
            tree.reparent_surface_node(icon, seat.drag_icon_container().as_ref());
            self.update_icon(tree);
        }
        self.active()
    }
    /// The protocol adapter validates origin ownership and grab serial first.
    pub fn start(
        &self,
        tree: &mut SurfaceHierarchy,
        origin: SurfaceId,
        icon: Option<SurfaceId>,
        source: Option<Rc<DataSource>>,
        actions: u32,
        button: ButtonFlags,
    ) -> bool {
        self.flush_pending(tree);
        let Some(seat) = self.seat.upgrade() else {
            return false;
        };
        if !self.begin(
            &seat,
            tree,
            origin,
            icon,
            source,
            actions,
            seat.pointer_location(),
            false,
        ) {
            return false;
        }
        self.button.set(button);
        self.touch_id.set(None);
        let generation = self.generation.get();
        seat.clear_pointer_focus(tree);
        self.flush_pending(tree);
        if !self.current(generation) {
            return false;
        }
        self.started.emit(());
        self.flush_pending(tree);
        if !self.current(generation) {
            return false;
        }
        self.notify_start_observers(tree, generation);
        if !self.current(generation) {
            return false;
        }
        self.set_cursor(self.idle_cursor());
        self.flush_pending(tree);
        if !self.current(generation) {
            return false;
        }
        self.motion(tree, Timestamp::default(), self.location());
        self.current(generation)
    }
    pub fn start_touch(
        &self,
        tree: &mut SurfaceHierarchy,
        origin: SurfaceId,
        icon: Option<SurfaceId>,
        source: Option<Rc<DataSource>>,
        actions: u32,
        touch_id: i32,
        location: PointF,
    ) -> bool {
        self.flush_pending(tree);
        let Some(seat) = self.seat.upgrade() else {
            return false;
        };
        if !self.begin(&seat, tree, origin, icon, source, actions, location, false) {
            return false;
        }
        self.button.set(0);
        self.touch_id.set(Some(touch_id));
        let generation = self.generation.get();
        seat.take_touch_point(tree, touch_id);
        self.flush_pending(tree);
        if !self.current(generation) {
            return false;
        }
        self.started.emit(());
        self.flush_pending(tree);
        if !self.current(generation) {
            return false;
        }
        self.notify_start_observers(tree, generation);
        if !self.current(generation) {
            return false;
        }
        self.set_cursor(self.idle_cursor());
        self.flush_pending(tree);
        if !self.current(generation) {
            return false;
        }
        self.motion(tree, Timestamp::default(), self.location());
        self.current(generation)
    }
    pub fn start_external(
        &self,
        tree: &mut SurfaceHierarchy,
        origin: SurfaceId,
        source: Rc<DataSource>,
        actions: u32,
    ) -> bool {
        self.flush_pending(tree);
        let Some(seat) = self.seat.upgrade() else {
            return false;
        };
        self.begin(
            &seat,
            tree,
            origin,
            None,
            Some(source),
            actions,
            seat.pointer_location(),
            true,
        )
    }
    fn set_cursor(&self, shape: CursorShape) {
        if !self.is_external() {
            if let Some(seat) = self.seat.upgrade() {
                seat.set_cursor_override(Some(shape));
            }
        }
    }
    pub fn add_start_observer(&self, observer: &Rc<dyn DragStartObserver>) -> DragStartObserverId {
        let weak = Rc::downgrade(observer);
        let mut entries = self.start_observers.borrow_mut();
        entries.retain(|(_, o)| o.strong_count() != 0);
        if let Some((id, _)) = entries.iter().find(|(_, o)| o.ptr_eq(&weak)) {
            return *id;
        }
        let id = DragStartObserverId(
            self.next_start_observer
                .get()
                .checked_add(1)
                .expect("drag start observer identity exhausted"),
        );
        self.next_start_observer.set(id.0);
        entries.push((id, weak));
        id
    }
    pub fn remove_start_observer(&self, id: DragStartObserverId) {
        self.start_observers
            .borrow_mut()
            .retain(|(entry, _)| *entry != id);
    }
    fn notify_start_observers(&self, t: &mut SurfaceHierarchy, generation: u64) {
        let ids: Vec<_> = self
            .start_observers
            .borrow()
            .iter()
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            let observer = self
                .start_observers
                .borrow()
                .iter()
                .find(|(entry, _)| *entry == id)
                .and_then(|(_, o)| o.upgrade());
            if let Some(observer) = observer {
                observer.on_drag_started(t);
                self.flush_pending(t);
                if !self.current(generation) {
                    break;
                }
            }
        }
    }
    pub fn window_delegate(&self) -> Option<Rc<dyn DragWindowDelegate>> {
        self.window.borrow().as_ref().and_then(Weak::upgrade)
    }
    pub fn set_window_delegate(&self, delegate: Option<&Rc<dyn DragWindowDelegate>>) {
        if self.active() && !self.is_external() {
            *self.window.borrow_mut() = delegate.map(Rc::downgrade);
            if !self.target_accepts_drop() {
                self.set_cursor(self.idle_cursor());
            }
        }
    }
    pub fn set_plain_idle_cursor(&self, plain: bool) {
        if self.active() && !self.is_external() {
            self.plain_idle_cursor.set(plain);
            if !self.target_accepts_drop() {
                self.set_cursor(self.idle_cursor());
            }
        }
    }
    fn idle_cursor(&self) -> CursorShape {
        if self.window_delegate().is_some() {
            CursorShape::Grabbing
        } else if self.plain_idle_cursor.get() {
            CursorShape::Default
        } else {
            CursorShape::NoDrop
        }
    }
    fn notify_window_target(&self) {
        if let Some(window) = self.window_delegate() {
            window.drag_target_changed(self.target(), self.target_accepts_drop());
        }
    }
    fn notify_window_target_in_tree(&self, tree: &mut SurfaceHierarchy) {
        if let Some(window) = self.window_delegate() {
            window.drag_target_changed_in_tree(tree, self.target(), self.target_accepts_drop());
        }
    }
    fn offers(&self) -> Vec<Rc<DragOffer>> {
        self.offers
            .borrow()
            .iter()
            .filter_map(|entry| entry.offer.upgrade())
            .collect()
    }
    pub fn create_offer(&self, legacy: bool) -> Option<Rc<DragOffer>> {
        if !self.active() || self.target().is_none() {
            return None;
        }
        let offer = DragOffer::new(self.source(), self.actions.get(), legacy);
        let weak_this = self.this.clone();
        let weak_offer = Rc::downgrade(&offer);
        let feedback = offer.feedback_changed.connect(move |_| {
            if let (Some(this), Some(offer)) = (weak_this.upgrade(), weak_offer.upgrade()) {
                this.update_feedback(&offer);
            }
        });
        {
            let mut entries = self.offers.borrow_mut();
            entries.retain(|entry| entry.offer.strong_count() != 0);
            entries.push(OfferEntry {
                offer: Rc::downgrade(&offer),
                _feedback: feedback,
            });
        }
        offer.set_modifier_action(self.modifier_action());
        Some(offer)
    }
    fn update_feedback(&self, offer: &Rc<DragOffer>) {
        if !self.active() {
            return;
        }
        let selected = self.selected_offer();
        if offer.state() != DragOfferState::Hover {
            if !selected.as_ref().is_some_and(|s| Rc::ptr_eq(s, offer)) {
                return;
            }
            *self.selected.borrow_mut() = self
                .offers()
                .into_iter()
                .rev()
                .find(|o| o.can_drop())
                .as_ref()
                .map(Rc::downgrade)
                .unwrap_or_default();
        } else {
            if !offer.can_drop()
                && selected
                    .as_ref()
                    .is_some_and(|s| !Rc::ptr_eq(s, offer) && s.can_drop())
            {
                return;
            }
            *self.selected.borrow_mut() = Rc::downgrade(offer);
        }
        let selection = self.selected_offer();
        let action = selection
            .as_ref()
            .filter(|o| o.can_drop())
            .map(|o| o.action())
            .unwrap_or(0);
        let generation = self.generation.get();
        if let Some(source) = self.source() {
            let mime = selection
                .as_ref()
                .map(|o| o.accepted_mime())
                .unwrap_or_default();
            source.target((!mime.is_empty()).then_some(mime.as_slice()));
            if !self.current(generation) {
                return;
            }
            source.action(action);
        }
        if !self.current(generation) {
            return;
        }
        self.notify_window_target();
        if !self.current(generation) {
            return;
        }
        self.set_cursor(if !self.has_source() {
            CursorShape::Grabbing
        } else {
            match action {
                1 => CursorShape::Copy,
                2 => CursorShape::Move,
                4 => CursorShape::ContextMenu,
                _ => self.idle_cursor(),
            }
        });
    }
    fn take_offers(&self) -> Vec<Rc<DragOffer>> {
        let entries = std::mem::take(&mut *self.offers.borrow_mut());
        entries
            .into_iter()
            .filter_map(|e| e.offer.upgrade())
            .collect()
    }
    fn leave(&self, tree: &mut SurfaceHierarchy) {
        let target = self.target.take();
        *self.selected.borrow_mut() = Weak::new();
        let offers = self.take_offers();
        self.unobserve_unused(tree, target);
        for offer in offers {
            offer.invalidate();
        }
        let generation = self.generation.get();
        if target.is_some() {
            self.left.emit(());
        }
        if self.current(generation) {
            if let Some(source) = self.source().filter(|s| s.alive()) {
                source.target(None);
                if self.current(generation) && source.alive() {
                    source.action(0);
                }
            }
        }
        if self.current(generation) {
            self.notify_window_target_in_tree(tree);
            self.set_cursor(self.idle_cursor());
        }
    }
    pub fn motion(&self, tree: &mut SurfaceHierarchy, timestamp: Timestamp, location: PointF) {
        self.flush_pending(tree);
        if !self.active() {
            return;
        }
        let Some(seat) = self.seat.upgrade() else {
            return;
        };
        if seat
            .session_gate()
            .is_some_and(|gate| gate.restricts_input())
        {
            self.cancel(tree);
            return;
        }
        self.location.set(location);
        self.update_icon(tree);
        let generation = self.generation.get();
        self.location_changed.emit(location);
        self.flush_pending(tree);
        if !self.current(generation) {
            return;
        }
        if let Some(window) = self.window_delegate() {
            window.drag_moved_in_tree(tree, location);
            self.flush_pending(tree);
            if !self.current(generation) {
                return;
            }
        }
        let target = find_target_surface(tree, location);
        if target.map(|t| t.surface) != self.target() {
            self.leave(tree);
            self.flush_pending(tree);
            if !self.current(generation)
                || self.target().is_some()
                || !fuzzy_equal(self.location(), location)
            {
                return;
            }
            if let Some(target) = target.filter(|t| tree.surface(t.surface).is_some()) {
                self.target.set(Some(target.surface));
                self.observe(tree, target.surface);
                self.entered.emit((target.surface, target.location));
                self.flush_pending(tree);
            }
        }
        if let Some(target) = target.filter(|t| Some(t.surface) == self.target() && self.active()) {
            self.moved.emit((timestamp, target.location));
            self.flush_pending(tree);
        }
    }
    pub fn button(
        &self,
        tree: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        button: u32,
        pressed: bool,
    ) {
        self.flush_pending(tree);
        if !self.active() {
            return;
        }
        let Some(seat) = self.seat.upgrade() else {
            return;
        };
        seat.update_pointer_button_state(button, pressed);
        if pressed || button_flag_from_evdev(button) & self.button.get() == 0 {
            return;
        }
        self.perform_drop(tree);
        seat.release_pointer_button(tree, timestamp, button);
        seat.on_pointer_motion(tree, timestamp, self.location(), None);
    }
    pub fn perform_drop(&self, tree: &mut SurfaceHierarchy) {
        self.flush_pending(tree);
        if !self.active() {
            return;
        }
        let generation = self.generation.get();
        self.released.emit(());
        self.flush_pending(tree);
        if !self.current(generation) {
            return;
        }
        if self.vanishes_on_drop.get() {
            let icon = self.take_icon(tree, "drag-vanish");
            self.start_vanish(icon);
            self.flush_pending(tree);
            if !self.current(generation) {
                return;
            }
        }
        let selected = self.selected_offer().filter(|o| o.can_drop());
        if let Some(selected) = selected {
            let window = self.window.borrow_mut().take().and_then(|w| w.upgrade());
            self.finishing.set(true);
            let source = self.source.borrow_mut().take();
            let offers = self.take_offers();
            let target = self.target.take();
            *self.selected.borrow_mut() = Weak::new();
            self.unobserve_unused(tree, target);
            self.detach(tree);
            for offer in offers {
                if !Rc::ptr_eq(&offer, &selected) {
                    offer.invalidate();
                }
            }
            if !selected.perform_drop(|| self.dropped.emit(selected.clone())) {
                if let Some(source) = source {
                    source.cancel();
                }
            }
            if target.is_some() {
                self.left.emit(());
            }
            self.finishing.set(false);
            if let Some(window) = window {
                window.drag_ended_in_tree(tree, true);
            }
            self.ended.emit(());
        } else {
            let released = self.window_delegate().is_some();
            if released {
                if let Some(source) = self.source() {
                    source.drop_performed();
                    self.flush_pending(tree);
                    if !self.current(generation) {
                        return;
                    }
                }
            }
            self.end(tree, released);
        }
    }
    /// Callback-only invalidation makes delivery ineligible immediately. Call
    /// flush_pending with the actual tree before leaving a protocol request.
    pub fn request_cancel(&self) {
        if self.origin.get().is_some() && !self.cancel_requested.replace(true) {
            // Revocation is immediate even before mutable scene cleanup.
            for offer in self.offers() {
                offer.invalidate();
            }
        }
    }
    pub fn flush_pending(&self, tree: &mut SurfaceHierarchy) {
        if self.cancel_requested.get() {
            self.end(tree, false);
        }
    }
    pub fn cancel(&self, tree: &mut SurfaceHierarchy) {
        self.end(tree, false);
    }
    fn end(&self, tree: &mut SurfaceHierarchy, released: bool) {
        if self.origin.get().is_none() {
            return;
        }
        let returns =
            self.returns_home.get() && self.seat.upgrade().is_some_and(|seat| !seat.was_shutdown());
        let home = if returns {
            self.take_icon(tree, "drag-return")
        } else {
            None
        };
        let window = self.window.borrow_mut().take().and_then(|w| w.upgrade());
        self.finishing.set(true);
        let source = self.source.borrow_mut().take();
        let offers = self.take_offers();
        let target = self.target.take();
        *self.selected.borrow_mut() = Weak::new();
        self.unobserve_unused(tree, target);
        self.detach(tree);
        for offer in offers {
            offer.invalidate();
        }
        if target.is_some() {
            self.left.emit(());
        }
        if let Some(source) = source {
            source.cancel();
        }
        self.finishing.set(false);
        if let Some(window) = window {
            window.drag_ended_in_tree(tree, released);
        }
        if returns {
            self.start_return(home);
        }
        self.ended.emit(());
        if self.is_returning() && self.return_icon.borrow().is_none() {
            self.finish_return();
        }
    }
    fn detach(&self, tree: &mut SurfaceHierarchy) {
        self.advance();
        self.source_connection.borrow_mut().reset();
        let origin = self.origin.take();
        let icon = self.icon.take();
        self.touch_id.set(None);
        self.button.set(0);
        self.cancel_requested.set(false);
        self.unobserve_unused(tree, origin);
        self.icon_opacity.set(1.0);
        self.plain_idle_cursor.set(false);
        self.returns_home.set(false);
        self.vanishes_on_drop.set(false);
        if let Some(icon) = icon {
            if let Some(node) = tree.surface_node(icon) {
                Self::set_subtree_alpha(&node, 1.0);
            }
            self.unobserve_unused(tree, Some(icon));
            if tree.release_auxiliary_role(icon, AuxiliaryRoleKind::DragIcon) {
                tree.reparent_surface_node(icon, None);
            }
        }
        if !self.external.replace(false) {
            if let Some(seat) = self.seat.upgrade() {
                seat.set_cursor_override(None);
            }
        }
    }
    pub fn set_returns_home(&self, returns: bool) {
        if self.active() && !self.is_external() {
            self.returns_home.set(returns);
        }
    }
    pub fn set_home(&self, home: PointF) {
        if self.active() && !self.is_external() {
            self.home.set(home);
        }
    }
    pub fn is_returning(&self) -> bool {
        self.returning.get()
    }
    pub fn set_vanishes_on_drop(&self, vanishes: bool) {
        if self.active() && !self.is_external() {
            self.vanishes_on_drop.set(vanishes);
        }
    }
    pub fn is_vanishing(&self) -> bool {
        self.vanish_icon.borrow().is_some()
    }
    fn take_icon(&self, tree: &SurfaceHierarchy, name: &str) -> Option<Node> {
        let seat = self.seat.upgrade()?;
        seat.drag_icon_container()?;
        let icon = tree.surface_node(self.icon.get()?)?;
        icon.with(|icon| {
            let behavior = icon.behavior::<SurfaceNode>()?;
            behavior.texture()?;
            let node = SurfaceNode::create(name);
            node.set_geometry(icon.geometry());
            SurfaceNode::set_texture_mapping(&node, behavior.texture_mapping());
            SurfaceNode::set_alpha(&node, self.icon_opacity());
            SurfaceNode::set_texture(&node, SurfaceNode::take_texture(icon));
            Some(node)
        })
        .flatten()
    }
    fn insert_icon(&self, node: Node) -> Option<NodeRef> {
        self.seat
            .upgrade()?
            .drag_icon_container()?
            .with(|parent| parent.add_child(node))?
            .ok()
    }
    fn remove_icon(node: &NodeRef) {
        if let Some(parent) = node.with(NodeView::parent).flatten() {
            parent.with(|parent| parent.remove_child(node));
        }
    }
    fn start_return(&self, node: Option<Node>) {
        self.returning.set(true);
        let Some(node) = node else {
            return;
        };
        let from = node.position();
        let to = from + (self.home.get() - self.location()).to_point();
        let opacity = node.behavior::<SurfaceNode>().unwrap().alpha();
        let Some(node) = self.insert_icon(node) else {
            return;
        };
        *self.return_icon.borrow_mut() = Some(ReturnIcon {
            node,
            from,
            to,
            opacity,
            clock: IconClock::default(),
        });
        self.repaint_requested.emit(());
    }
    fn finish_return(&self) {
        if self.returning.replace(false) {
            self.returned.emit(());
        }
    }
    pub fn release_return(&self) {
        self.finish_return();
        let node = self.return_icon.borrow_mut().take();
        if let Some(icon) = node {
            Self::remove_icon(&icon.node);
        }
    }
    fn start_vanish(&self, node: Option<Node>) {
        self.finish_vanish();
        let Some(node) = node else {
            return;
        };
        let from = RectF::from(node.geometry());
        let opacity = node.behavior::<SurfaceNode>().unwrap().alpha();
        let Some(node) = self.insert_icon(node) else {
            return;
        };
        *self.vanish_icon.borrow_mut() = Some(VanishIcon {
            node,
            from,
            opacity,
            clock: IconClock::default(),
        });
        self.repaint_requested.emit(());
    }
    fn finish_vanish(&self) {
        let node = self.vanish_icon.borrow_mut().take();
        if let Some(icon) = node {
            Self::remove_icon(&icon.node);
        }
    }
    fn eased(t: f64) -> f64 {
        let c = ACCEL_20_DECEL_100;
        cubic_bezier(c.x1, c.y1, c.x2, c.y2, t)
    }
    /// Called from the compositor's frameStarted event. Exact original
    /// durations, first-frame start, easing, rounded logical geometry, opacity.
    pub fn advance_frame(&self, frame_time_ms: f64) {
        if self.is_returning() {
            let state = {
                let mut icon = self.return_icon.borrow_mut();
                icon.as_mut().and_then(|icon| {
                    let t = icon.clock.progress(frame_time_ms, RETURN_DURATION_MS)?;
                    Some((icon.clone(), t))
                })
            };
            if let Some((icon, t)) = state {
                let eased = Self::eased(t);
                let travel = icon.to - icon.from;
                icon.node.with(|node| {
                    node.set_position(
                        icon.from
                            + Point::new(
                                round_to_int(f64::from(travel.x) * eased),
                                round_to_int(f64::from(travel.y) * eased),
                            ),
                    );
                    SurfaceNode::set_alpha(
                        node,
                        icon.opacity + (1.0 - icon.opacity) * eased as f32,
                    );
                });
                if t >= 1.0 {
                    self.finish_return();
                } else {
                    self.repaint_requested.emit(());
                }
            }
        }
        let state = {
            let mut icon = self.vanish_icon.borrow_mut();
            icon.as_mut().and_then(|icon| {
                let t = icon.clock.progress(frame_time_ms, VANISH_DURATION_MS)?;
                Some((icon.clone(), t))
            })
        };
        if let Some((icon, t)) = state {
            let left = 1.0 - Self::eased(t);
            if t >= 1.0 || left <= 0.0 {
                self.finish_vanish();
            } else {
                let size = SizeF::new(icon.from.width() * left, icon.from.height() * left);
                let rect = RectF::from_origin_size(
                    icon.from.center() - PointF::new(size.width / 2., size.height / 2.),
                    size,
                );
                icon.node.with(|node| {
                    node.set_geometry(Rect::from_edges(
                        round_to_int(rect.x()),
                        round_to_int(rect.y()),
                        round_to_int(rect.right()),
                        round_to_int(rect.bottom()),
                    ));
                    SurfaceNode::set_alpha(node, icon.opacity * left as f32);
                });
                self.repaint_requested.emit(());
            }
        }
    }
    pub fn shutdown(&self, tree: &mut SurfaceHierarchy) {
        self.returns_home.set(false);
        self.vanishes_on_drop.set(false);
        self.cancel(tree);
        self.release_return();
        self.finish_vanish();
    }
    pub fn modifier_action(&self) -> u32 {
        let Some(seat) = self.seat.upgrade() else {
            return 0;
        };
        let command = seat.shortcut_convention() == ShortcutConvention::Command;
        let xkb = seat.xkb_tracker();
        if xkb.modifier_active(if command {
            xkb::MOD_NAME_ALT
        } else {
            xkb::MOD_NAME_CTRL
        }) {
            1
        } else if xkb.modifier_active(if command {
            xkb::MOD_NAME_LOGO
        } else {
            xkb::MOD_NAME_SHIFT
        }) {
            2
        } else {
            0
        }
    }
    pub fn key(&self, code: u32, pressed: bool) -> bool {
        if !self.grabs_input() {
            return false;
        }
        if code == KEY_ESC && pressed {
            self.request_cancel();
        } else {
            for offer in self.offers() {
                offer.set_modifier_action(self.modifier_action());
                if !self.active() {
                    break;
                }
            }
        }
        true
    }
    pub fn set_icon_opacity(&self, tree: &mut SurfaceHierarchy, opacity: f32) {
        if self.active() {
            self.icon_opacity.set(opacity.clamp(0.0, 1.0));
            self.update_icon(tree);
        }
    }
    fn set_subtree_alpha(node: &NodeRef, alpha: f32) {
        if let Some(children) = node.with(|node| {
            SurfaceNode::set_alpha(node, alpha);
            node.children()
        }) {
            for child in children {
                Self::set_subtree_alpha(&child, alpha);
            }
        }
    }
    fn update_icon(&self, tree: &mut SurfaceHierarchy) {
        let Some(icon) = self.icon.get() else {
            return;
        };
        let Some(surface) = tree.surface(icon) else {
            return;
        };
        let position = self.location().to_point() + surface.offset();
        tree.set_surface_position(icon, position);
        if let Some(node) = tree.surface_node(icon) {
            Self::set_subtree_alpha(&node, self.icon_opacity());
        }
    }
}
impl SurfaceObserver for DragController {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, surface: SurfaceId) {
        self.observers.borrow_mut().remove(&surface);
        if self.icon.get() == Some(surface) {
            self.icon.set(None);
        }
        if self.origin.get() == Some(surface) {
            self.cancel(tree);
        } else if self.target.get() == Some(surface) {
            self.leave(tree);
            self.flush_pending(tree);
        }
    }
    fn on_surface_commit(&self, tree: &mut SurfaceHierarchy, surface: SurfaceId) {
        if self.icon.get() == Some(surface) {
            self.update_icon(tree);
        }
        if self.target.get() == Some(surface) && !tree.is_mapped(surface) {
            self.leave(tree);
        }
        self.flush_pending(tree);
    }
}
impl Drop for DragController {
    fn drop(&mut self) {
        // The actual Seat shutdown owns scene cleanup. If an owner is
        // dropped without it, still invalidate all data transfers.
        self.source_connection.get_mut().reset();
        if let Some(icon) = self.return_icon.get_mut().take() {
            Self::remove_icon(&icon.node);
        }
        if let Some(icon) = self.vanish_icon.get_mut().take() {
            Self::remove_icon(&icon.node);
        }
        for entry in self.offers.get_mut().drain(..) {
            if let Some(offer) = entry.offer.upgrade() {
                offer.invalidate();
            }
        }
        if let Some(source) = self.source.get_mut().take() {
            source.cancel();
        }
    }
}
