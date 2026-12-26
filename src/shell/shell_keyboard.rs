// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source shell_input.cpp KeyboardDelegate. One real Seat keyboard for the
//! compositor-owned shell, using the *delivered* client XKB state. The host
//! registers its existing native ShellWindowSurface, never another client.
use super::{
    shell_text_input::{ShellTextInput, ShellTextWindow},
    shell_window_surface::ShellWindowSurface,
};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
    },
    input::{
        keyboard::Keyboard,
        keyboard_delegate::{KeyboardDelegate, PressedKeys},
        seat::Seat,
        seat_observer::{SeatObserver, SeatObserverId},
        types::{KeyRepeatSettings, KeyboardModifiers, Timestamp},
        xkb_tracker::XkbTracker,
    },
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
    wayland::protocols::input_method_relay::InputMethodManager,
};
use lawn_toolkit::{
    base::{event_loop::EventLoop, timer::Timer},
    ui::{
        embedded_window::EmbeddedWindow,
        event::{
            ALT_MODIFIER, CONTROL_MODIFIER, KeyEvent, SHIFT_MODIFIER, SUPER_MODIFIER,
            TextInputState,
        },
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    rc::{Rc, Weak},
    time::Duration,
};

/// The real embedded host updates both Toolkit keyboard focus and the GPUI
/// window input lifecycle. These callbacks may run while the Seat owns the
/// surface tree or key translator. Callbacks must NOT mutate/reborrow either
/// owner or synchronously deliver another Seat key. Queue those operations
/// on the event loop after this turn; use post_text_input for IME state.
/// Do not replay pressed keys from an earlier focus.
pub trait ShellKeyboardWindow: ShellTextWindow {
    /// Exact Toolkit window owned by the registered ShellWindowSurface.
    fn embedded_window(&self) -> &Rc<RefCell<EmbeddedWindow>>;
    fn keyboard_focus_changed(&self, focused: bool);
    /// Actual delivered XKB modifiers, once on focus and on an effective
    /// change (including Caps Lock). Native GPUI consumes these separately
    /// from normal key events, while source non-GPUI hosts may ignore them.
    fn keyboard_modifiers_changed(&self, _modifiers: u32, _capslock: bool) {}
    fn key(&self, event: KeyEvent, pressed: bool);
}
type HostWindow = dyn ShellKeyboardWindow;

/// Source ShellInput::modifiers, also used by the exact native GPUI mapper
/// to reject a delayed event whose delivered XKB state has since changed.
pub(crate) fn shell_xkb_modifiers(xkb: &XkbTracker) -> u32 {
    [
        (xkbcommon::xkb::MOD_NAME_SHIFT, SHIFT_MODIFIER),
        (xkbcommon::xkb::MOD_NAME_CTRL, CONTROL_MODIFIER),
        (xkbcommon::xkb::MOD_NAME_ALT, ALT_MODIFIER),
        (xkbcommon::xkb::MOD_NAME_LOGO, SUPER_MODIFIER),
    ]
    .into_iter()
    .fold(0, |flags, (name, flag)| {
        flags | if xkb.modifier_active(name) { flag } else { 0 }
    })
}

// A Seat has exactly one compositor-owned shell keyboard and text ID. Weak
// identity is stable even if a later Seat allocation reuses its address.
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

pub struct ShellKeyboard {
    dispatcher: SurfaceDispatcher,
    ev: Rc<EventLoop>,
    claim: RefCell<Option<SeatClaim>>,
    seat: Rc<Seat>,
    session: Rc<SessionController>,
    relay: Weak<InputMethodManager>,
    text: Rc<ShellTextInput>,
    keyboard: RefCell<Option<Rc<Keyboard>>>,
    seat_observer: Cell<Option<SeatObserverId>>,
    session_observer: Cell<Option<SessionObserverId>>,
    windows: RefCell<BTreeMap<SurfaceId, Weak<HostWindow>>>,
    focused: RefCell<Option<Weak<HostWindow>>>,
    last_modifiers: Cell<Option<(u32, bool)>>,
    reconciling: Cell<bool>,
    focus_epoch: Cell<u64>,
    repeat_timer: Rc<Timer>,
    repeat_code: Cell<Option<u32>>,
    stopped: Cell<bool>,
}

impl ShellKeyboard {
    /// Install once for the shell content host, after the existing native
    /// Wayland input-method relay is constructed. No unregistered surface
    /// accepts any shell input.
    pub fn new(
        tree: &mut SurfaceHierarchy,
        dispatcher: &SurfaceDispatcher,
        ev: &Rc<EventLoop>,
        seat: &Rc<Seat>,
        session: &Rc<SessionController>,
        relay: &Rc<InputMethodManager>,
    ) -> io::Result<Rc<Self>> {
        if seat.was_shutdown() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if !dispatcher.owns_hierarchy(tree) || !relay.owns_shell_input(dispatcher, seat) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let claim = SeatClaim::new(seat)?;
        let repeat_timer = Timer::new(ev);
        repeat_timer.set_single_shot(true);
        let owner = Rc::new(Self {
            dispatcher: dispatcher.clone(),
            ev: ev.clone(),
            claim: RefCell::new(Some(claim)),
            seat: seat.clone(),
            session: session.clone(),
            relay: Rc::downgrade(relay),
            text: ShellTextInput::new(relay),
            keyboard: RefCell::default(),
            seat_observer: Cell::new(None),
            session_observer: Cell::new(None),
            windows: RefCell::default(),
            focused: RefCell::default(),
            last_modifiers: Cell::new(None),
            reconciling: false.into(),
            focus_epoch: Cell::new(0),
            repeat_timer: repeat_timer.clone(),
            repeat_code: Cell::new(None),
            stopped: false.into(),
        });
        let weak = Rc::downgrade(&owner);
        repeat_timer.on_timeout(move |_| {
            if let Some(owner) = weak.upgrade() {
                owner.repeat_timeout();
            }
        });
        let delegate: Rc<dyn KeyboardDelegate> = Rc::new(Delegate(Rc::downgrade(&owner)));
        owner
            .keyboard
            .replace(Some(Keyboard::new(tree, seat, delegate)));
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

    /// A late host mount reconciles the actual Seat focus immediately, but
    /// only for the exact compositor-owned surface and registered instance.
    pub fn register(
        &self,
        tree: &mut SurfaceHierarchy,
        native: &ShellWindowSurface,
        window: &Rc<HostWindow>,
    ) -> io::Result<()> {
        let id = window.surface();
        if self.stopped.get() || self.seat.was_shutdown() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        if !self.dispatcher.owns_hierarchy(tree)
            || !self.dispatcher.same_instance(native.dispatcher())
            || native.surface() != id
            || !Rc::ptr_eq(native.embedded_window(), window.embedded_window())
            || tree.surface(id).is_none()
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if let Some(existing) = self.lookup(id) {
            if !Rc::ptr_eq(&existing, window) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
        }
        self.windows.borrow_mut().insert(id, Rc::downgrade(window));
        self.refresh_keyboard(tree);
        self.reconcile_focus();
        Ok(())
    }

    /// Source windowDestroying is called before destroying its native surface.
    /// A stale host may not unregister a replacement with the same SurfaceId.
    pub fn unregister(&self, tree: &mut SurfaceHierarchy, window: &Rc<HostWindow>) {
        if !self.dispatcher.owns_hierarchy(tree) {
            return;
        }
        if self
            .lookup(window.surface())
            .is_some_and(|registered| Rc::ptr_eq(&registered, window))
        {
            self.windows.borrow_mut().remove(&window.surface());
            self.reconcile_focus();
            self.refresh_keyboard(tree);
        }
    }

    fn lookup(&self, id: SurfaceId) -> Option<Rc<HostWindow>> {
        self.windows.borrow().get(&id)?.upgrade()
    }
    fn refresh_keyboard(&self, tree: &mut SurfaceHierarchy) {
        let keyboard = self.keyboard.borrow().clone();
        if let Some(keyboard) = keyboard {
            keyboard.on_surface_focused(&self.seat, tree, self.seat.focused_surface(), None);
        }
    }
    fn target(&self) -> Option<Rc<HostWindow>> {
        if self.stopped.get() || self.seat.was_shutdown() || !self.session.allows_supervised_shell()
        {
            return None;
        }
        let id = self.seat.focused_surface()?;
        if !self.seat.allows_focus(Some(id)) {
            return None;
        }
        self.lookup(id)
    }
    fn focused(&self) -> Option<Rc<HostWindow>> {
        self.focused.borrow().as_ref()?.upgrade()
    }
    fn reconcile_focus(&self) {
        if self.reconciling.replace(true) {
            return;
        }
        struct Finish<'a>(&'a Cell<bool>);
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        let _finish = Finish(&self.reconciling);
        loop {
            let old = self.focused();
            let target = self.target();
            if old
                .as_ref()
                .zip(target.as_ref())
                .is_some_and(|(a, b)| Rc::ptr_eq(a, b))
            {
                break;
            }
            self.stop_repeat();
            let retired = self.focused.borrow_mut().take().is_some();
            if retired {
                self.last_modifiers.set(None);
                self.advance_focus_epoch();
                // Even after the weak host expires, this text ID may own
                // the active method and forwarded keys. Clear by owner ID,
                // not by upgrading the dead window. Revoke focus first so
                // any release callback cannot edit the retired/new host.
                self.text.reset_context();
                if let Some(old) = old {
                    old.keyboard_focus_changed(false);
                }
                continue;
            }
            if target.is_none() {
                break;
            }
            if let Some(target) = target {
                // An abandoned native surface may retain Toolkit's old
                // local focus/text latch even though its GPUI host and our
                // IME authority died. The replacement actual host, not a
                // synthetic backend, resets the old latch before attaching.
                let stale_focus = target
                    .embedded_window()
                    .try_borrow()
                    .is_ok_and(|window| window.has_keyboard_focus());
                self.advance_focus_epoch();
                self.focused.replace(Some(Rc::downgrade(&target)));
                if stale_focus {
                    target.keyboard_focus_changed(false);
                }
                if self
                    .target()
                    .is_some_and(|active| Rc::ptr_eq(&active, &target))
                {
                    target.keyboard_focus_changed(true);
                    self.publish_modifiers();
                }
            }
        }
    }

    fn publish_modifiers(&self) {
        let Some(window) = self.target().filter(|window| {
            self.focused()
                .is_some_and(|focused| Rc::ptr_eq(window, &focused))
        }) else {
            return;
        };
        // The native tracker borrow must end before entering a host callback.
        let current = {
            let tracker = self.seat.client_xkb_tracker();
            (
                shell_xkb_modifiers(&tracker),
                tracker.modifier_active(xkbcommon::xkb::MOD_NAME_CAPS),
            )
        };
        if self.last_modifiers.replace(Some(current)) != Some(current) {
            window.keyboard_modifiers_changed(current.0, current.1);
        }
    }

    fn advance_focus_epoch(&self) {
        self.focus_epoch.set(
            self.focus_epoch
                .get()
                .checked_add(1)
                .expect("shell keyboard focus epoch exhausted"),
        );
    }
    /// EmbeddedHost::text_input_changed forwards only the exact current
    /// host. The existing relay owns activation, preedit, commit and delete;
    /// no second IME or editor is created here.
    pub fn update_text_input(
        &self,
        tree: &mut SurfaceHierarchy,
        window: &Rc<HostWindow>,
        state: Option<&TextInputState>,
        from_input_method: bool,
    ) {
        if self.dispatcher.owns_hierarchy(tree)
            && self
                .target()
                .is_some_and(|active| Rc::ptr_eq(&active, window))
            && self
                .focused()
                .is_some_and(|active| Rc::ptr_eq(&active, window))
        {
            let text_window: Rc<dyn ShellTextWindow> = window.clone();
            self.text
                .update(tree, Some(&text_window), state, from_input_method);
        }
    }
    /// Host callbacks are synchronous at the Seat boundary. Queue a Toolkit
    /// state notification until both the Seat/key translator and tree have
    /// returned; revalidate the exact host at delivery rather than replaying
    /// a stale state into a replacement mount.
    pub fn post_text_input(
        self: &Rc<Self>,
        window: &Rc<HostWindow>,
        state: Option<TextInputState>,
        from_input_method: bool,
    ) {
        if !self
            .focused()
            .is_some_and(|focused| Rc::ptr_eq(&focused, window))
        {
            return;
        }
        let epoch = self.focus_epoch.get();
        let owner = Rc::downgrade(self);
        let window = Rc::downgrade(window);
        self.ev.post(move |_| {
            let Some(owner) = owner.upgrade() else {
                return;
            };
            let Some(window) = window.upgrade() else {
                owner.reconcile_focus();
                return;
            };
            let dispatcher = owner.dispatcher.clone();
            dispatcher.mutate_when_idle(move |tree| {
                if owner.focus_epoch.get() == epoch {
                    owner.update_text_input(tree, &window, state.as_ref(), from_input_method);
                }
            });
        });
    }
    fn stop_repeat(&self) {
        self.repeat_code.set(None);
        self.repeat_timer.stop();
    }
    fn native_event(&self, code: u32, repeat: bool) -> (KeyEvent, bool) {
        let xkb = self.seat.client_xkb_tracker();
        let modifiers = shell_xkb_modifiers(&xkb);
        let key = xkb.keysym(code);
        let text = char::from_u32(xkbcommon::xkb::keysym_to_utf32(
            xkbcommon::xkb::Keysym::new(key),
        ))
        .filter(|&ch| ch >= ' ' && ch != '\x7f')
        .map_or_else(String::new, |ch| ch.to_string());
        (
            KeyEvent {
                key,
                keycode: code,
                modifiers,
                text,
                repeat,
            },
            xkb.key_repeats(code),
        )
    }
    fn send_key(&self, code: u32, pressed: bool) {
        if !pressed && self.repeat_code.get() == Some(code) {
            self.stop_repeat();
        }
        self.reconcile_focus();
        let Some(window) = self.target().filter(|window| {
            self.focused()
                .is_some_and(|focused| Rc::ptr_eq(window, &focused))
        }) else {
            return;
        };
        let (event, repeatable) = self.native_event(code, false);
        let settings = self.seat.key_repeat_settings();
        if pressed && repeatable && settings.enabled && !self.ime_grabs_keys() {
            self.stop_repeat();
            self.repeat_code.set(Some(code));
            if self.repeat_timer.start_with(settings.delay).is_err() {
                self.stop_repeat();
            }
        }
        window.key(event, pressed);
    }
    fn ime_grabs_keys(&self) -> bool {
        self.relay
            .upgrade()
            .is_some_and(|relay| relay.grabs_keyboard())
    }
    fn repeat_timeout(&self) {
        self.reconcile_focus();
        let Some(code) = self.repeat_code.get() else {
            return;
        };
        let Some(window) = self.target().filter(|window| {
            self.focused()
                .is_some_and(|focused| Rc::ptr_eq(window, &focused))
        }) else {
            self.stop_repeat();
            return;
        };
        let settings = self.seat.key_repeat_settings();
        // No local repeat of captured/forwarded IME keys or a press from
        // another focus. The existing relay still sees all physical input.
        if !settings.enabled
            || self.ime_grabs_keys()
            || !self.seat.client_pressed_keys().contains_key(&code)
        {
            self.stop_repeat();
            return;
        }
        let (event, repeatable) = self.native_event(code, true);
        if !repeatable {
            self.stop_repeat();
            return;
        }
        window.key(event, true);
        if self.repeat_code.get() == Some(code)
            && self
                .repeat_timer
                .start_with(settings.interval.max(Duration::from_millis(1)))
                .is_err()
        {
            self.stop_repeat();
        }
    }
    pub fn shutdown(&self, tree: &mut SurfaceHierarchy) {
        if !self.dispatcher.owns_hierarchy(tree) {
            return;
        }
        if self.stopped.replace(true) {
            return;
        }
        self.reconcile_focus();
        self.windows.borrow_mut().clear();
        if let Some(keyboard) = self.keyboard.take() {
            keyboard.shutdown(tree);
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
impl Drop for ShellKeyboard {
    fn drop(&mut self) {
        self.stopped.set(true);
        self.stop_repeat();
        self.remove_observers();
        let window = self.focused();
        self.focused.take();
        self.text.reset_context();
        if let Some(window) = window {
            window.keyboard_focus_changed(false);
        }
    }
}
struct Delegate(Weak<ShellKeyboard>);
impl KeyboardDelegate for Delegate {
    fn can_accept_keyboard_events_for_surface(&self, surface: SurfaceId) -> bool {
        self.0
            .upgrade()
            .is_some_and(|owner| owner.lookup(surface).is_some())
    }
    // Keyboard deliberately retains focus through a borrowed Seat focus.
    // GPUI's actual focus follows our Seat observer, not this loan state.
    fn on_keyboard_enter(&self, _: SurfaceId, _: &PressedKeys) {}
    fn on_keyboard_leave(&self, _: SurfaceId) {}
    fn on_keyboard_key(&self, _: Timestamp, code: u32, pressed: bool) -> u32 {
        if let Some(owner) = self.0.upgrade() {
            owner.send_key(code, pressed);
        }
        0 // The source internal keyboard has no Wayland serial.
    }
    fn on_keyboard_modifiers(&self, _: KeyboardModifiers) {
        if let Some(owner) = self.0.upgrade() {
            owner.publish_modifiers();
        }
    }
    fn on_key_repeat_settings_changed(&self, settings: KeyRepeatSettings) {
        if !settings.enabled
            && let Some(owner) = self.0.upgrade()
        {
            owner.stop_repeat();
        }
    }
    fn on_keyboard_layout_updated(&self, _: &str) {
        if let Some(owner) = self.0.upgrade() {
            owner.stop_repeat();
        }
    }
}
impl SeatObserver for ShellKeyboard {
    fn on_surface_focused(
        &self,
        _: &Seat,
        _: &mut SurfaceHierarchy,
        _: Option<SurfaceId>,
        _: Option<SurfaceId>,
    ) {
        self.reconcile_focus();
    }
}
impl SessionObserver for ShellKeyboard {
    fn on_session_state_changed(&self, _: SessionState) {
        self.reconcile_focus();
    }
    fn on_session_sleeping_changed(&self, _: bool) {
        self.reconcile_focus();
    }
    fn on_session_seat_active_changed(&self, _: bool) {
        self.reconcile_focus();
    }
}
