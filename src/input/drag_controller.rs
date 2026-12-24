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
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    scene::{node::NodeRef, surface_node::SurfaceNode},
};
use lawn_toolkit::base::{
    geometry::PointF,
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
}

struct OfferEntry {
    offer: Weak<DragOffer>,
    _feedback: Subscription,
}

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
    pub started: Signal<()>,
    pub entered: Signal<(SurfaceId, PointF)>,
    pub moved: Signal<(Timestamp, PointF)>,
    pub location_changed: Signal<PointF>,
    pub left: Signal<()>,
    pub released: Signal<()>,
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
            button: Cell::new(0),
            touch_id: Cell::new(None),
            window: RefCell::default(),
            finishing: Cell::new(false),
            external: Cell::new(false),
            generation: Cell::new(0),
            cancel_requested: Cell::new(false),
            source_connection: RefCell::default(),
            observers: RefCell::default(),
            started: Signal::default(),
            entered: Signal::default(),
            moved: Signal::default(),
            location_changed: Signal::default(),
            left: Signal::default(),
            released: Signal::default(),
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
            && icon
                .is_none_or(|id| id != origin && tree.surface(id).is_some() && !tree.has_role(id))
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
            tree.set_has_other_role(icon, true);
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
    fn window_delegate(&self) -> Option<Rc<dyn DragWindowDelegate>> {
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
            self.notify_window_target();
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
            window.drag_moved(location);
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
                window.drag_ended(true);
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
            window.drag_ended(released);
        }
        self.ended.emit(());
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
        if let Some(icon) = icon {
            if let Some(node) = tree.surface_node(icon) {
                Self::set_subtree_alpha(&node, 1.0);
            }
            self.unobserve_unused(tree, Some(icon));
            tree.set_has_other_role(icon, false);
            tree.reparent_surface_node(icon, None);
        }
        if !self.external.replace(false) {
            if let Some(seat) = self.seat.upgrade() {
                seat.set_cursor_override(None);
            }
        }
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
