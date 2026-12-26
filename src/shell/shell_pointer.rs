// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source ShellInput::PointerDelegate. One real Seat pointer for native
//! embedded windows; hit testing, grabs, relative motion and constraints
//! remain owned by the existing Seat/InputManager.
use super::shell_window_surface::ShellWindowSurface;
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
    },
    input::{
        pointer::Pointer,
        pointer_delegate::PointerDelegate,
        seat::Seat,
        session_gate::SessionGate,
        types::{AXIS_UNITS_PER_CLICK, ButtonFlag, ButtonFlags, Timestamp},
    },
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
};
use lawn_toolkit::{
    base::{event_loop::EventLoop, geometry::PointF},
    ui::{
        embedded_window::EmbeddedWindow,
        event::{
            ALT_MODIFIER, CONTROL_MODIFIER, MouseButton, SHIFT_MODIFIER, SUPER_MODIFIER,
            ScrollEvent,
        },
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    rc::{Rc, Weak},
};

/// The actual GPUI host's source window. Native input callbacks run while
/// Seat owns the scene tree; do not synchronously mutate it, reborrow the
/// translator, or dispatch another native input event. Queue those actions.
/// The host owns click counts (as source EmbeddedWindow did), editor and
/// mouse capture lifecycle; no old press is replayed at an enter.
pub trait ShellPointerWindow {
    fn surface(&self) -> SurfaceId;
    fn embedded_window(&self) -> &Rc<RefCell<EmbeddedWindow>>;
    /// Upgrade the exact existing native wrapper for cursor application.
    /// The host should retain only a weak native reference; return None once
    /// the source owner retires it. This lookup must not invoke callbacks.
    fn native_window(&self) -> Option<Rc<RefCell<ShellWindowSurface>>>;
    fn pointer_enter(&self, location: PointF, pressed_buttons: ButtonFlags);
    /// Leave also interrupts that host's previously delivered buttons.
    fn pointer_leave(&self);
    fn pointer_move(
        &self,
        timestamp: Timestamp,
        location: PointF,
        buttons: ButtonFlags,
        modifiers: u32,
    );
    fn pointer_button(
        &self,
        timestamp: Timestamp,
        location: PointF,
        button: MouseButton,
        pressed: bool,
        modifiers: u32,
    );
    fn scroll(&self, event: ScrollEvent);
}
type HostWindow = dyn ShellPointerWindow;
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
struct Focus {
    surface: SurfaceId,
    window: Weak<HostWindow>,
    location: PointF,
    delivered: ButtonFlags,
}
pub struct ShellPointer {
    this: Weak<Self>,
    dispatcher: SurfaceDispatcher,
    ev: Rc<EventLoop>,
    seat: Rc<Seat>,
    session: Rc<SessionController>,
    claim: RefCell<Option<SeatClaim>>,
    pointer: RefCell<Option<Rc<Pointer>>>,
    observer: Cell<Option<SessionObserverId>>,
    windows: RefCell<BTreeMap<SurfaceId, Registration>>,
    focus: RefCell<Option<Focus>>,
    cursor_dirty: Cell<bool>,
    cursor_posted: Cell<bool>,
    stopped: Cell<bool>,
}
impl ShellPointer {
    pub fn new(
        tree: &mut SurfaceHierarchy,
        dispatcher: &SurfaceDispatcher,
        ev: &Rc<EventLoop>,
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
            ev: ev.clone(),
            seat: seat.clone(),
            session: session.clone(),
            claim: RefCell::new(Some(claim)),
            pointer: RefCell::default(),
            observer: Cell::new(None),
            windows: RefCell::default(),
            focus: RefCell::default(),
            cursor_dirty: Cell::new(false),
            cursor_posted: Cell::new(false),
            stopped: Cell::new(false),
        });
        owner.pointer.replace(Some(Pointer::new(
            seat,
            Rc::new(Delegate(Rc::downgrade(&owner))),
        )));
        let observer: Rc<dyn SessionObserver> = owner.clone();
        owner.observer.set(Some(session.add_observer(&observer)));
        Ok(owner)
    }
    fn authority(&self) -> bool {
        let gate: Rc<dyn SessionGate> = self.session.clone();
        !self.stopped.get()
            && !self.seat.was_shutdown()
            && self.session.allows_supervised_shell()
            && self
                .seat
                .session_gate()
                .is_some_and(|actual| Rc::ptr_eq(&actual, &gate))
    }
    fn owns(&self, native: &ShellWindowSurface, window: &HostWindow) -> bool {
        self.dispatcher.same_instance(native.dispatcher())
            && native.belongs_to_seat(&self.seat)
            && native.surface() == window.surface()
            && Rc::ptr_eq(native.embedded_window(), window.embedded_window())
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
            || !self.owns(native, window.as_ref())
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
        // A dead weak mount may leave the native Pointer's numeric focus.
        // Clear it before registering a replacement. The next actual input
        // re-enters through hit-testing; no synthetic motion or press replay.
        self.clear_native_focus(tree, Some(id));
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
        if registered {
            self.clear_native_focus(tree, Some(id));
            self.windows.borrow_mut().remove(&id);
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
    fn current(&self) -> Option<(Rc<HostWindow>, PointF, ButtonFlags)> {
        let focus = self.focus.borrow();
        let f = focus.as_ref()?;
        let window = f.window.upgrade()?;
        self.target(f.surface)
            .filter(|actual| Rc::ptr_eq(actual, &window))
            .map(|window| (window, f.location, f.delivered))
    }
    fn retire_focus(&self, surface: Option<SurfaceId>) {
        let old = {
            let mut focus = self.focus.borrow_mut();
            if surface.is_some() && focus.as_ref().map(|f| f.surface) != surface {
                return;
            }
            focus.take()
        };
        self.cursor_dirty.set(false);
        if let Some(window) = old.and_then(|f| f.window.upgrade()) {
            window.pointer_leave();
        }
    }
    fn clear_native_focus(&self, tree: &mut SurfaceHierarchy, surface: Option<SurfaceId>) {
        self.retire_focus(surface);
        let pointer = self.pointer.borrow().clone();
        if let Some(pointer) = pointer {
            if pointer.focused_surface().is_some()
                && (surface.is_none() || pointer.focused_surface() == surface)
            {
                pointer.clear_focus(tree);
            }
        }
    }
    fn authority_changed(&self) {
        if self.authority() {
            return;
        }
        // Revoke the local callback authority immediately. Clear its native
        // cursor and focus at the next safe tree boundary even when called
        // from an already borrowed session transition.
        self.retire_focus(None);
        let weak = self.this.clone();
        self.dispatcher.mutate_when_idle(move |tree| {
            if let Some(owner) = weak.upgrade() {
                if owner.current().is_none() {
                    owner.clear_native_focus(tree, None);
                }
            }
        });
    }
    fn enter(&self, id: SurfaceId, location: PointF, buttons: ButtonFlags) {
        self.retire_focus(None);
        let Some(window) = self.target(id) else {
            return;
        };
        self.focus.replace(Some(Focus {
            surface: id,
            window: Rc::downgrade(&window),
            location,
            delivered: 0,
        }));
        window.pointer_enter(location, buttons);
        // As in source: Pointer assigns focus after the delegate returns.
        self.queue_cursor();
    }
    fn motion(&self, timestamp: Timestamp, location: PointF) {
        let Some((window, _, buttons)) = self.current() else {
            return;
        };
        if let Some(focus) = self.focus.borrow_mut().as_mut() {
            focus.location = location;
        }
        window.pointer_move(timestamp, location, buttons, self.modifiers());
        if self.cursor_dirty.get() {
            self.queue_cursor();
        }
    }
    fn button(&self, timestamp: Timestamp, changed: ButtonFlags, pressed: bool) {
        let modifiers = self.modifiers();
        for (flag, button) in [
            (ButtonFlag::LeftButton, MouseButton::Left),
            (ButtonFlag::RightButton, MouseButton::Right),
            (ButtonFlag::MiddleButton, MouseButton::Middle),
        ] {
            let flag = flag as ButtonFlags;
            if changed & flag == 0 {
                continue;
            }
            // Host callbacks may retire a mount. Revalidate each button.
            let Some((window, location, delivered)) = self.current() else {
                break;
            };
            if !pressed && delivered & flag == 0 {
                continue; // no orphan release to a newly mounted window
            }
            if let Some(focus) = self.focus.borrow_mut().as_mut() {
                focus.delivered = if pressed {
                    delivered | flag
                } else {
                    delivered & !flag
                };
            }
            window.pointer_button(timestamp, location, button, pressed, modifiers);
        }
    }
    fn modifiers(&self) -> u32 {
        let xkb = self.seat.client_xkb_tracker();
        [
            ("Shift", SHIFT_MODIFIER),
            ("Control", CONTROL_MODIFIER),
            ("Mod1", ALT_MODIFIER),
            ("Mod4", SUPER_MODIFIER),
        ]
        .into_iter()
        .fold(0, |flags, (name, flag)| {
            flags | if xkb.modifier_active(name) { flag } else { 0 }
        })
    }
    fn scroll(&self, timestamp: Timestamp, offset: PointF, discrete: bool, stop: bool) {
        let Some((window, _, _)) = self.current() else {
            return;
        };
        let value120 = |value: f64| {
            if discrete {
                (value / AXIS_UNITS_PER_CLICK * 120.).round() as i32
            } else {
                0
            }
        };
        window.scroll(ScrollEvent {
            delta_x: offset.x,
            delta_y: offset.y,
            value120_x: value120(offset.x),
            value120_y: value120(offset.y),
            precise: !discrete,
            stop,
            modifiers: self.modifiers(),
            time: (timestamp / 1_000_000) as u32,
        });
    }
    /// Native Toolkit cursor-shape callback. A stale or unfocused window
    /// may not change another window/client's cursor. Queue only a current
    /// state read, never a captured old shape.
    pub fn post_cursor_changed(&self, window: &Rc<HostWindow>) {
        if self
            .current()
            .is_some_and(|(actual, _, _)| Rc::ptr_eq(&actual, window))
        {
            self.queue_cursor();
        }
    }
    fn queue_cursor(&self) {
        self.cursor_dirty.set(true);
        if self.cursor_posted.replace(true) {
            return;
        }
        let weak = self.this.clone();
        self.ev.post(move |_| {
            let Some(owner) = weak.upgrade() else {
                return;
            };
            owner.cursor_posted.set(false);
            let dispatcher = owner.dispatcher.clone();
            dispatcher.mutate_when_idle(move |tree| owner.apply_cursor(tree));
        });
    }
    fn apply_cursor(&self, tree: &mut SurfaceHierarchy) {
        if !self.cursor_dirty.get() {
            return;
        }
        let Some((window, _, _)) = self.current() else {
            self.clear_native_focus(tree, None);
            return;
        };
        let pointer = self.pointer.borrow().clone();
        let Some(pointer) = pointer else {
            return;
        };
        if pointer.focused_surface() != Some(window.surface()) {
            return;
        }
        let Some(native_owner) = window.native_window() else {
            self.clear_native_focus(tree, None);
            return;
        };
        let Ok(native) = native_owner.try_borrow() else {
            return; // still borrowed; next motion/shape notification retries
        };
        if !self.owns(&native, window.as_ref()) {
            self.clear_native_focus(tree, None);
            return;
        }
        if native.embedded_window().try_borrow().is_err() {
            return;
        }
        self.cursor_dirty.set(false);
        native.apply_cursor(tree, &pointer);
    }
    pub fn shutdown(&self, tree: &mut SurfaceHierarchy) {
        if !self.dispatcher.owns_hierarchy(tree) || self.stopped.replace(true) {
            return;
        }
        self.retire_focus(None);
        self.windows.borrow_mut().clear();
        if let Some(pointer) = self.pointer.take() {
            pointer.shutdown(tree);
        }
        self.remove_observer();
        self.claim.take();
    }
    fn remove_observer(&self) {
        if let Some(observer) = self.observer.take() {
            self.session.remove_observer(observer);
        }
    }
}
impl Drop for ShellPointer {
    fn drop(&mut self) {
        self.stopped.set(true);
        self.remove_observer();
        self.retire_focus(None);
        if let Some(pointer) = self.pointer.take() {
            self.dispatcher
                .mutate_when_idle(move |tree| pointer.shutdown(tree));
        }
    }
}
struct Delegate(Weak<ShellPointer>);
impl PointerDelegate for Delegate {
    fn on_pointer_destroying(&self, _: &Pointer) {
        if let Some(owner) = self.0.upgrade() {
            owner.retire_focus(None);
        }
    }
    fn can_accept_pointer_events_for_surface(&self, surface: SurfaceId) -> bool {
        self.0
            .upgrade()
            .is_some_and(|owner| owner.target(surface).is_some())
    }
    fn on_pointer_enter(&self, surface: SurfaceId, location: PointF, buttons: ButtonFlags) {
        if let Some(owner) = self.0.upgrade() {
            owner.enter(surface, location, buttons);
        }
    }
    fn on_pointer_leave(&self, surface: SurfaceId) {
        if let Some(owner) = self.0.upgrade() {
            owner.retire_focus(Some(surface));
        }
    }
    fn on_pointer_motion(&self, timestamp: Timestamp, location: PointF) {
        if let Some(owner) = self.0.upgrade() {
            owner.motion(timestamp, location);
        }
    }
    fn on_pointer_button(&self, timestamp: Timestamp, changed: ButtonFlags, pressed: bool) {
        if let Some(owner) = self.0.upgrade() {
            owner.button(timestamp, changed, pressed);
        }
    }
    fn on_pointer_scroll(&self, timestamp: Timestamp, offset: PointF, discrete: bool) {
        if let Some(owner) = self.0.upgrade() {
            owner.scroll(timestamp, offset, discrete, false);
        }
    }
    fn on_finger_scroll_stop(&self, timestamp: Timestamp) {
        if let Some(owner) = self.0.upgrade() {
            owner.scroll(timestamp, PointF::default(), false, true);
        }
    }
    fn on_pointer_frame(&self) {}
}
impl SessionObserver for ShellPointer {
    fn on_session_state_changed(&self, _: SessionState) {
        self.authority_changed();
    }
    fn on_session_sleeping_changed(&self, _: bool) {
        self.authority_changed();
    }
    fn on_session_seat_active_changed(&self, _: bool) {
        self.authority_changed();
    }
}
