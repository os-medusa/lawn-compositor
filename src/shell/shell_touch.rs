// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source ShellInput::TouchDelegate. One real Seat Touch; contacts remain
//! bound to their original local surface, never replayed as synthetic mouse
//! events. The actual embedded platform consumes the typed contact callbacks.
use super::shell_window_surface::ShellWindowSurface;
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
    },
    input::{
        seat::Seat,
        seat_observer::{SeatObserver, SeatObserverId},
        session_gate::SessionGate,
        touch::Touch,
        touch_delegate::TouchDelegate,
        types::Timestamp,
    },
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
};
use lawn_toolkit::{base::geometry::PointF, ui::embedded_window::EmbeddedWindow};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    rc::{Rc, Weak},
};

/// Existing source window and actual native platform touch callbacks.
/// Callbacks run inside Seat/hierarchy dispatch; do not mutate/reborrow those
/// owners or deliver another native event synchronously. IDs are the source
/// libinput contact slots; the GPUI host must assign a fresh TouchId per Down
/// and preserve it through Up/Cancel. Timestamp is the real monotonic sample
/// in nanoseconds, before source UI milliseconds conversion.
pub trait ShellTouchWindow {
    fn surface(&self) -> SurfaceId;
    fn embedded_window(&self) -> &Rc<RefCell<EmbeddedWindow>>;
    /// Weak upgrade of the exact existing native window. No callbacks.
    fn native_window(&self) -> Option<Rc<RefCell<ShellWindowSurface>>>;
    fn touch_down(&self, timestamp: Timestamp, id: i32, location: PointF);
    fn touch_motion(&self, timestamp: Timestamp, id: i32, location: PointF);
    fn touch_up(&self, timestamp: Timestamp, id: i32);
    /// All outstanding contacts for this host, exactly once. The source
    /// cancel contains no new hardware position/time; retire each real ID.
    fn touch_cancel(&self);
}
type HostWindow = dyn ShellTouchWindow;
thread_local! {
    static SHELL_SEATS: RefCell<Vec<Weak<Seat>>> = const { RefCell::new(Vec::new()) };
}
struct SeatClaim(Weak<Seat>);
impl SeatClaim {
    fn new(seat: &Rc<Seat>) -> io::Result<Self> {
        let weak = Rc::downgrade(seat);
        SHELL_SEATS.with(|seats| {
            let mut seats = seats.borrow_mut();
            seats.retain(|seat| seat.strong_count() > 0);
            if seats.iter().any(|seat| seat.ptr_eq(&weak)) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            seats.push(weak.clone());
            Ok(Self(weak))
        })
    }
}
impl Drop for SeatClaim {
    fn drop(&mut self) {
        SHELL_SEATS.with(|seats| seats.borrow_mut().retain(|seat| !seat.ptr_eq(&self.0)));
    }
}
struct Registration {
    window: Weak<HostWindow>,
    native: Weak<RefCell<ShellWindowSurface>>,
}
struct Contact {
    surface: SurfaceId,
    window: Weak<HostWindow>,
}
pub struct ShellTouch {
    this: Weak<Self>,
    dispatcher: SurfaceDispatcher,
    seat: Rc<Seat>,
    session: Rc<SessionController>,
    claim: RefCell<Option<SeatClaim>>,
    touch: RefCell<Option<Rc<Touch>>>,
    seat_observer: Cell<Option<SeatObserverId>>,
    session_observer: Cell<Option<SessionObserverId>>,
    windows: RefCell<BTreeMap<SurfaceId, Registration>>,
    contacts: RefCell<BTreeMap<i32, Contact>>,
    cancel_pending: Cell<bool>,
    stopped: Cell<bool>,
}
impl ShellTouch {
    pub fn new(
        tree: &mut SurfaceHierarchy,
        dispatcher: &SurfaceDispatcher,
        seat: &Rc<Seat>,
        session: &Rc<SessionController>,
    ) -> io::Result<Rc<Self>> {
        if seat.was_shutdown() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let gate: Rc<dyn SessionGate> = session.clone();
        if !dispatcher.owns_hierarchy(tree)
            || !seat
                .session_gate()
                .is_some_and(|actual| Rc::ptr_eq(&actual, &gate))
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let claim = SeatClaim::new(seat)?;
        let owner = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            dispatcher: dispatcher.clone(),
            seat: seat.clone(),
            session: session.clone(),
            claim: RefCell::new(Some(claim)),
            touch: RefCell::default(),
            seat_observer: Cell::new(None),
            session_observer: Cell::new(None),
            windows: RefCell::default(),
            contacts: RefCell::default(),
            cancel_pending: Cell::new(false),
            stopped: Cell::new(false),
        });
        owner.touch.replace(Some(Touch::new_for_seat(
            seat,
            Rc::new(Delegate(Rc::downgrade(&owner))),
        )));
        let seat_observer: Rc<dyn SeatObserver> = owner.clone();
        owner
            .seat_observer
            .set(Some(seat.add_observer(&seat_observer)));
        let session_observer: Rc<dyn SessionObserver> = owner.clone();
        owner
            .session_observer
            .set(Some(session.add_observer(&session_observer)));
        Ok(owner)
    }
    fn authority(&self) -> bool {
        let gate: Rc<dyn SessionGate> = self.session.clone();
        !self.stopped.get()
            && !self.seat.was_shutdown()
            && self.seat.has_touch()
            && self.session.allows_supervised_shell()
            && self
                .seat
                .session_gate()
                .is_some_and(|actual| Rc::ptr_eq(&actual, &gate))
    }
    pub fn register(
        &self,
        tree: &mut SurfaceHierarchy,
        native: &ShellWindowSurface,
        window: &Rc<HostWindow>,
    ) -> io::Result<()> {
        if self.stopped.get() || self.seat.was_shutdown() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let id = native.surface();
        let Some(native_owner) = window.native_window() else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        if !self.dispatcher.owns_hierarchy(tree)
            || !self.dispatcher.same_instance(native.dispatcher())
            || !native.belongs_to_seat(&self.seat)
            || id != window.surface()
            || !Rc::ptr_eq(native.embedded_window(), window.embedded_window())
            || !native_owner
                .try_borrow()
                .is_ok_and(|actual| std::ptr::eq(&*actual, native))
            || tree.surface(id).is_none()
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if let Some(existing) = self.lookup(id) {
            return if Rc::ptr_eq(&existing, window) {
                Ok(())
            } else {
                Err(io::ErrorKind::AlreadyExists.into())
            };
        }
        // Retirement does not transfer any old slots into the replacement.
        // If a participant disappeared, source Touch cancels the entire
        // shell contact stream (as it does on native surface destruction).
        if self.invalid_contacts() {
            self.cancel_in_tree(tree);
        }
        // A native shell surface may be mapped before the actual host.
        // A hit with no Touch recipient cannot become a later drag grant.
        self.seat.retire_unclaimed_touch_points_on(id);
        self.windows.borrow_mut().insert(
            id,
            Registration {
                window: Rc::downgrade(window),
                native: Rc::downgrade(&native_owner),
            },
        );
        Ok(())
    }
    pub fn unregister(&self, tree: &mut SurfaceHierarchy, window: &Rc<HostWindow>) {
        if !self.dispatcher.owns_hierarchy(tree) {
            return;
        }
        let id = window.surface();
        let registered = self
            .windows
            .borrow()
            .get(&id)
            .is_some_and(|registered| registered.window.ptr_eq(&Rc::downgrade(window)));
        if !registered {
            return;
        }
        self.windows.borrow_mut().remove(&id);
        if self.invalid_contacts() {
            self.cancel_in_tree(tree);
        }
    }
    fn lookup(&self, id: SurfaceId) -> Option<Rc<HostWindow>> {
        let (window, native) = {
            let windows = self.windows.borrow();
            let registration = windows.get(&id)?;
            (
                registration.window.upgrade()?,
                registration.native.upgrade()?,
            )
        };
        window
            .native_window()
            .filter(|actual| Rc::ptr_eq(actual, &native))
            .map(|_| window)
    }
    fn target(&self, id: SurfaceId) -> Option<Rc<HostWindow>> {
        if self.authority() && self.seat.allows_focus(Some(id)) {
            self.lookup(id)
        } else {
            None
        }
    }
    fn contact_window(&self, id: i32) -> Option<Rc<HostWindow>> {
        let (surface, window) = {
            let contacts = self.contacts.borrow();
            let contact = contacts.get(&id)?;
            (contact.surface, contact.window.upgrade()?)
        };
        self.target(surface)
            .filter(|actual| Rc::ptr_eq(actual, &window))
    }
    fn invalid_contacts(&self) -> bool {
        let ids = self.contacts.borrow().keys().copied().collect::<Vec<_>>();
        ids.into_iter().any(|id| self.contact_window(id).is_none())
    }
    fn reconcile(&self) -> bool {
        if self.invalid_contacts() {
            self.request_cancel();
        }
        !self.cancel_pending.get() && self.authority()
    }
    fn can_accept(&self, surface: SurfaceId) -> bool {
        let accepted = self.reconcile() && self.target(surface).is_some();
        if !accepted && self.windows.borrow().contains_key(&surface) {
            let seat = self.seat.clone();
            // Seat has recorded the hit, but this delegate has refused it.
            // Another real Touch resource may accept later in this turn.
            // Purge only unclaimed grants after every delegate has returned.
            self.dispatcher
                .mutate_when_idle(move |_| seat.retire_unclaimed_touch_points_on(surface));
        }
        accepted
    }
    fn down(&self, surface: SurfaceId, timestamp: Timestamp, id: i32, location: PointF) {
        if !self.reconcile() {
            return;
        }
        let Some(window) = self.target(surface) else {
            return;
        };
        if self.contacts.borrow().contains_key(&id) {
            return;
        }
        self.contacts.borrow_mut().insert(
            id,
            Contact {
                surface,
                window: Rc::downgrade(&window),
            },
        );
        window.touch_down(timestamp, id, location);
    }
    fn motion(&self, timestamp: Timestamp, id: i32, location: PointF) {
        if self.reconcile() {
            if let Some(window) = self.contact_window(id) {
                window.touch_motion(timestamp, id, location);
            }
        }
    }
    fn up(&self, timestamp: Timestamp, id: i32) {
        if !self.reconcile() {
            return;
        }
        let window = self.contact_window(id);
        self.contacts.borrow_mut().remove(&id);
        if let Some(window) = window {
            window.touch_up(timestamp, id);
        }
    }
    fn cancel_contacts(&self) {
        let contacts = self.contacts.take();
        if contacts.is_empty() {
            return;
        }
        // Remove only this source Touch's exact retired grants from Seat at
        // the safe hierarchy boundary. Other clients' streams stay live.
        let ids = contacts
            .iter()
            .map(|(&id, contact)| (id, contact.surface))
            .collect::<Vec<_>>();
        let touch = self.touch.borrow().clone();
        if let Some(touch) = touch {
            let seat = self.seat.clone();
            // If inside a Seat down callback, another resource may still
            // accept that slot. The dispatcher drains this before any posted
            // ShellDrag start can revalidate an old contact, without revoking
            // a later legitimate owner.
            self.dispatcher
                .mutate_when_idle(move |_| seat.retire_touch_points_for(&touch, &ids));
        }
        let mut windows: Vec<Rc<HostWindow>> = Vec::new();
        for contact in contacts.into_values() {
            if let Some(window) = contact.window.upgrade() {
                if !windows.iter().any(|actual| Rc::ptr_eq(actual, &window)) {
                    windows.push(window);
                }
            }
        }
        for window in windows {
            window.touch_cancel();
        }
    }
    fn request_cancel(&self) {
        if self.contacts.borrow().is_empty() || self.cancel_pending.replace(true) {
            return;
        }
        self.cancel_contacts();
        // Motion uses the source's read-only hierarchy; request mutation only
        // at the dispatcher's safe boundary, not via a nested Seat borrow.
        let weak = self.this.clone();
        self.dispatcher.mutate_when_idle(move |tree| {
            if let Some(owner) = weak.upgrade() {
                if owner.cancel_pending.replace(false) {
                    owner.cancel_in_tree(tree);
                }
            }
        });
    }
    fn cancel_in_tree(&self, tree: &mut SurfaceHierarchy) {
        self.cancel_pending.set(true);
        self.cancel_contacts();
        let touch = self.touch.borrow().clone();
        if let Some(touch) = touch {
            touch.on_touch_cancel(tree);
        }
        self.cancel_pending.set(false);
    }
    /// Actual source owner retirement, before Seat/native surface shutdown.
    pub fn shutdown(&self, tree: &mut SurfaceHierarchy) {
        if !self.dispatcher.owns_hierarchy(tree) || self.stopped.replace(true) {
            return;
        }
        self.cancel_in_tree(tree);
        self.windows.borrow_mut().clear();
        if let Some(touch) = self.touch.take() {
            touch.shutdown(tree);
        }
        self.remove_observers();
        self.claim.take();
    }
    fn remove_observers(&self) {
        if let Some(observer) = self.seat_observer.take() {
            self.seat.remove_observer(observer);
        }
        if let Some(observer) = self.session_observer.take() {
            self.session.remove_observer(observer);
        }
    }
}
impl Drop for ShellTouch {
    fn drop(&mut self) {
        self.stopped.set(true);
        self.remove_observers();
        self.cancel_contacts();
        if let Some(touch) = self.touch.take() {
            self.dispatcher
                .mutate_when_idle(move |tree| touch.shutdown(tree));
        }
    }
}
struct Delegate(Weak<ShellTouch>);
impl TouchDelegate for Delegate {
    fn on_touch_destroying(&self, _: &Touch) {
        if let Some(owner) = self.0.upgrade() {
            owner.cancel_contacts();
        }
    }
    fn can_accept_touch_events_for_surface(&self, surface: SurfaceId) -> bool {
        self.0
            .upgrade()
            .is_some_and(|owner| owner.can_accept(surface))
    }
    fn on_touch_down(&self, surface: SurfaceId, timestamp: Timestamp, id: i32, location: PointF) {
        if let Some(owner) = self.0.upgrade() {
            owner.down(surface, timestamp, id, location);
        }
    }
    fn on_touch_up(&self, timestamp: Timestamp, id: i32) {
        if let Some(owner) = self.0.upgrade() {
            owner.up(timestamp, id);
        }
    }
    fn on_touch_motion(&self, timestamp: Timestamp, id: i32, location: PointF) {
        if let Some(owner) = self.0.upgrade() {
            owner.motion(timestamp, id, location);
        }
    }
    fn on_touch_frame(&self) {
        if let Some(owner) = self.0.upgrade() {
            owner.reconcile();
        }
    }
    fn on_touch_cancel(&self) {
        if let Some(owner) = self.0.upgrade() {
            owner.cancel_contacts();
        }
    }
}
impl SeatObserver for ShellTouch {
    fn on_surface_focused(
        &self,
        _: &Seat,
        _: &mut SurfaceHierarchy,
        _: Option<SurfaceId>,
        _: Option<SurfaceId>,
    ) {
        // Ordinary keyboard/pointer focus does not move an existing contact;
        // only a revoked source authority may cancel it.
        self.reconcile();
    }
    fn on_capabilities_changed(&self, _: &Seat) {
        self.reconcile();
    }
}
impl SessionObserver for ShellTouch {
    fn on_session_state_changed(&self, _: SessionState) {
        self.reconcile();
    }
    fn on_session_sleeping_changed(&self, _: bool) {
        self.reconcile();
    }
    fn on_session_seat_active_changed(&self, _: bool) {
        self.reconcile();
    }
}
