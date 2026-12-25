// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Fixtures port tests/auth_controller_test.cpp and tests/greetd_backend_test.cpp.
// No real credentials, NSS enumeration, login/PAM service, socket path, or screen.
use super::{
    auth_backend::{AuthBackend, BackendEvent},
    auth_controller::{AccountSource, AuthController, Event, Mode, State},
    greetd_backend::GreetdBackend,
    login_sessions::LoginSession,
    pam_backend::{HelperExit, PamBackend, PamHelper, PasswordAttempt},
    secret::Secret,
};
use lawn_toolkit::base::{json::Value, signal::Signal};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    rc::Rc,
    time::{Duration, Instant},
};
#[derive(Default)]
struct Accounts;
impl AccountSource for Accounts {
    fn current_user(&self) -> String {
        "fixture".into()
    }
    fn users(&self) -> Vec<String> {
        vec![]
    }
    fn sessions(&self) -> Vec<LoginSession> {
        vec![]
    }
    fn remembered_session(&self, user: &str) -> String {
        if user == "alice" {
            "gnome".into()
        } else {
            String::new()
        }
    }
    fn display_name(&self, name: &str) -> String {
        name.to_owned()
    }
    fn icon(&self, _: &str) -> (String, String) {
        Default::default()
    }
}
#[derive(Default)]
struct Fake {
    e: Signal<BackendEvent>,
    calls: RefCell<Vec<String>>,
    has: Cell<bool>,
    enrolled: Cell<bool>,
    running: Cell<bool>,
    fingerprint_attempt: Cell<Option<super::auth_backend::FingerprintAttempt>>,
}
impl Fake {
    fn call(&self, s: &str) {
        self.calls.borrow_mut().push(s.into())
    }
    fn count(&self, s: &str) -> usize {
        self.calls.borrow().iter().filter(|x| *x == s).count()
    }
    fn pair(mode: Mode, reader: bool) -> (Rc<Self>, Rc<AuthController>) {
        let b = Rc::new(Self::default());
        b.has.set(reader);
        b.enrolled.set(reader);
        let c = AuthController::new(mode, b.clone(), Rc::new(Accounts));
        (b, c)
    }
    fn emit(&self, e: BackendEvent) {
        self.e.emit(e)
    }
}
impl AuthBackend for Fake {
    fn subscribe(
        &self,
        callback: Box<dyn Fn(BackendEvent)>,
    ) -> lawn_toolkit::base::signal::Subscription {
        self.e.connect(callback)
    }
    fn default_user_name(&self) -> String {
        "fixture".into()
    }
    fn start(&self) {
        self.call("start")
    }
    fn authenticate(&self, _: &str, secret: Secret) {
        self.call("authenticate");
        if secret.bytes() == b"first" {
            self.call("first");
        }
    }
    fn reset(&self) {
        self.call("reset")
    }
    fn accept(&self) {
        self.call("accept")
    }
    fn set_session(&self, s: &LoginSession) {
        self.call(&format!("session:{}", s.id));
    }
    fn fingerprint_available(&self, _: &str) -> bool {
        self.has.get()
    }
    fn fingerprint_enrolled(&self) -> bool {
        self.enrolled.get()
    }
    fn check_fingerprint_enrollment(&self, _: &str) {
        self.call("enrollment");
    }
    fn start_fingerprint(&self, _: &str, attempt: super::auth_backend::FingerprintAttempt) {
        self.fingerprint_attempt.set(Some(attempt));
        self.running.set(true);
        self.call("reader_start")
    }
    fn stop_fingerprint(&self) {
        self.running.set(false);
        self.call("reader_stop")
    }
}
fn watch(
    c: &AuthController,
) -> (
    Rc<RefCell<Vec<Event>>>,
    lawn_toolkit::base::signal::Subscription,
) {
    let log = Rc::new(RefCell::new(vec![]));
    let copy = log.clone();
    let sub = c.subscribe(move |e| copy.borrow_mut().push(e));
    (log, sub)
}
fn session(id: &str) -> LoginSession {
    LoginSession {
        id: id.into(),
        name: id.into(),
        command: vec![format!("{id}-session")],
        environment: vec!["XDG_SESSION_TYPE=wayland".into()],
    }
}
#[test]
fn login_starts_only_the_chosen_session_and_remembers_user_choice() {
    let (b, c) = Fake::pair(Mode::Login, false);
    c.set_sessions(vec![session("gnome"), session("cutefish-wayland")]);
    assert_eq!(c.session_index(), Some(1));
    assert!(c.can_select_session());
    c.set_session_index(7);
    assert_eq!(c.session_index(), Some(1));
    c.set_session_index(0);
    c.authenticate("first".into());
    assert_eq!(b.count("session:gnome"), 1);
    c.set_session_index(1);
    assert_eq!(c.session_index(), Some(0));
}
#[test]
fn login_offers_accounts_instead_of_typed_name() {
    let (_, c) = Fake::pair(Mode::Login, false);
    assert!(c.types_user_name());
    c.set_users(vec!["alice".into(), "fixture".into()]);
    assert_eq!(c.user_index(), Some(1));
    assert!(c.can_pick_user());
    c.set_sessions(vec![session("cutefish-wayland"), session("gnome")]);
    c.set_user_index(0);
    assert_eq!(c.session_index(), Some(1));
    c.set_user_index(8);
    assert_eq!(c.user_name(), "alice");
    c.set_users(vec!["bob".into()]);
    assert_eq!(c.user_name(), "bob");
    assert!(!c.can_pick_user());
    c.set_users(vec![]);
    assert!(c.types_user_name());
    let (_, c) = Fake::pair(Mode::Lock, false);
    c.set_user_name("alice");
    assert_eq!(c.user_name(), "fixture");
    assert!(!c.types_user_name());
}
#[test]
fn both_modes_share_controller_accept_once_after_outstanding_attempt() {
    for m in [Mode::Login, Mode::Lock] {
        let (b, c) = Fake::pair(m, false);
        let (events, _s) = watch(&c);
        b.emit(BackendEvent::Succeeded);
        assert!(!c.succeeded());
        c.start();
        c.authenticate("first".into());
        c.authenticate("second".into());
        assert_eq!(b.count("first"), 1);
        assert_eq!(b.count("authenticate"), 1);
        b.emit(BackendEvent::Succeeded);
        b.emit(BackendEvent::Succeeded);
        b.emit(BackendEvent::Failed("late".into()));
        c.reset();
        assert!(c.succeeded());
        assert_eq!(b.count("accept"), 1);
        assert_eq!(b.count("reset"), 0);
        assert_eq!(
            events
                .borrow()
                .iter()
                .filter(|e| **e == Event::AuthenticationSucceeded)
                .count(),
            1
        );
    }
}
#[test]
fn five_failures_never_accept_retry_and_reset_clears() {
    let (b, c) = Fake::pair(Mode::Lock, false);
    let (events, _s) = watch(&c);
    for _ in 0..5 {
        c.authenticate("bad".into());
        b.emit(BackendEvent::Failed("Incorrect password".into()));
    }
    assert_eq!(c.error_message(), "Incorrect password");
    assert_eq!(b.count("accept"), 0);
    assert_eq!(
        events
            .borrow()
            .iter()
            .filter(|e| **e == Event::AuthenticationFailed)
            .count(),
        5
    );
    c.reset();
    assert_eq!(c.state(), State::Idle);
    assert!(c.error_message().is_empty());
    c.authenticate("other".into());
    b.emit(BackendEvent::Succeeded);
    assert_eq!(b.count("accept"), 1);
}
#[test]
fn passwordless_lock_requires_explicit_owner_policy_and_never_applies_at_login() {
    let (b, c) = Fake::pair(Mode::Lock, false);
    c.unlock_without_password();
    assert!(!c.succeeded());
    c.set_password_required(false);
    c.start();
    c.authenticate("x".into());
    c.reset();
    assert_eq!(c.state(), State::Idle);
    let (ev, _s) = watch(&c);
    c.unlock_without_password();
    c.unlock_without_password();
    assert!(c.succeeded());
    assert_eq!(
        &*ev.borrow(),
        &[Event::StateChanged, Event::AuthenticationSucceeded]
    );
    assert!(b.calls.borrow().is_empty());
    let (b, c) = Fake::pair(Mode::Login, true);
    c.set_password_required(false);
    assert!(c.password_required());
    c.unlock_without_password();
    assert!(!c.succeeded());
    c.authenticate("first".into());
    assert_eq!(b.count("authenticate"), 1);
}
#[test]
fn fingerprint_lock_only_enrollment_change_wakes_and_fallback() {
    for (m, reader) in [(Mode::Login, true), (Mode::Lock, false)] {
        let (b, c) = Fake::pair(m, reader);
        c.start();
        assert!(!c.fingerprint_offered());
        assert_eq!(b.count("reader_start"), 0);
    }
    let (b, c) = Fake::pair(Mode::Lock, true);
    b.enrolled.set(false);
    c.start();
    assert_eq!(b.count("enrollment"), 1);
    assert!(!c.fingerprint_offered());
    b.enrolled.set(true);
    b.emit(BackendEvent::FingerprintEnrollmentChanged);
    assert!(b.running.get());
    c.user_active();
    b.emit(BackendEvent::SystemWoke);
    assert_eq!(b.count("reader_start"), 3);
    c.authenticate("value".into());
    assert!(!b.running.get());
    c.user_active();
    b.emit(BackendEvent::SystemWoke);
    assert_eq!(b.count("reader_start"), 3);
    b.emit(BackendEvent::Failed(String::new()));
    assert!(b.running.get());
    assert_eq!(b.count("reader_start"), 4);
    b.emit(BackendEvent::FingerprintSucceeded(
        b.fingerprint_attempt.get().unwrap(),
    ));
    b.emit(BackendEvent::FingerprintSucceeded(
        b.fingerprint_attempt.get().unwrap(),
    ));
    assert_eq!(b.count("accept"), 1);
}
#[test]
fn five_mismatches_disable_reader_and_leave_password_available() {
    let (b, c) = Fake::pair(Mode::Lock, true);
    let (e, _s) = watch(&c);
    c.start();
    for _ in 0..5 {
        b.emit(BackendEvent::FingerprintNoMatch(
            b.fingerprint_attempt.get().unwrap(),
        ));
    }
    assert!(c.fingerprint_locked_out());
    assert!(!b.running.get());
    assert_eq!(
        e.borrow()
            .iter()
            .filter(|e| **e == Event::PasswordAsked)
            .count(),
        5
    );
    b.emit(BackendEvent::FingerprintSucceeded(
        b.fingerprint_attempt.get().unwrap(),
    ));
    assert!(!c.succeeded());
    c.user_active();
    assert!(!b.running.get());
    c.authenticate("first".into());
    b.emit(BackendEvent::Succeeded);
    assert!(c.succeeded());
}
#[test]
fn sleeping_blocks_reader_and_system_wake_notifies_clock() {
    let (b, c) = Fake::pair(Mode::Lock, true);
    let (e, _s) = watch(&c);
    c.start();
    c.set_sleeping(true);
    c.user_active();
    b.emit(BackendEvent::SystemWoke);
    assert!(!b.running.get());
    c.set_sleeping(false);
    assert!(b.running.get());
    c.set_sleeping(false);
    assert_eq!(b.count("reader_start"), 2);
    assert_eq!(
        e.borrow()
            .iter()
            .filter(|e| **e == Event::SystemWoke)
            .count(),
        1
    );
}
fn write_greetd(peer: &mut UnixStream, body: &str) {
    peer.write_all(&(body.len() as u32).to_ne_bytes()).unwrap();
    peer.write_all(body.as_bytes()).unwrap();
}
fn read_greetd(peer: &mut UnixStream) -> String {
    let mut h = [0u8; 4];
    peer.read_exact(&mut h).unwrap();
    let mut v = vec![0; u32::from_ne_bytes(h) as usize];
    peer.read_exact(&mut v).unwrap();
    String::from_utf8(v).unwrap()
}
#[test]
fn cancellation_acknowledgement_cannot_authenticate() {
    let mut p = VecDeque::new();
    let mut sockets = vec![];
    for _ in 0..2 {
        let (sock, peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        p.push_back(sock);
        sockets.push(peer);
    }
    let peers = RefCell::new(p);
    let backend = Rc::new(GreetdBackend::new("fixture".into(), move || {
        peers
            .borrow_mut()
            .pop_front()
            .ok_or(io::ErrorKind::NotConnected.into())
    }));
    let c = AuthController::new(Mode::Login, backend.clone(), Rc::new(Accounts));
    let (e, _sub) = watch(&c);
    let mut peer = sockets.remove(0);
    c.set_sessions(vec![session("gnome")]);
    c.authenticate("must-not-be-sent".into());
    let pump = || backend.dispatch(Instant::now());
    let success = r#"{"type":"success"}"#;
    let ty = |p: &mut UnixStream| {
        Value::parse(&read_greetd(p)).unwrap()["type"]
            .as_str("")
            .to_owned()
    };
    assert_eq!(ty(&mut peer), "create_session");
    write_greetd(&mut peer, r#"{"type":"error","error_type":"auth_error"}"#);
    pump();
    assert!(c.failed());
    c.reset();
    assert_eq!(ty(&mut peer), "cancel_session");
    c.authenticate(String::new());
    write_greetd(&mut peer, success);
    pump();
    assert_eq!(ty(&mut peer), "create_session");
    assert!(!c.succeeded());
    for (kind, label, input) in [
        ("secret", "Password:", "dummy\"\\\n"),
        ("secret", "Verification code:", "fixture-code"),
        ("visible", "Department:", "accounting"),
    ] {
        let msg = format!(
            r#"{{"type":"auth_message","auth_message_type":"{kind}","auth_message":"{label}"}}"#
        );
        write_greetd(&mut peer, &msg);
        pump();
        let p = c.prompt().unwrap();
        assert_eq!(p.text, label);
        assert_eq!(p.secret, kind == "secret");
        c.authenticate(input.into());
        let msg = Value::parse(&read_greetd(&mut peer)).unwrap();
        assert_eq!(msg["type"].as_str(""), "post_auth_message_response");
        assert_eq!(msg["response"].as_str(""), input);
        write_greetd(
            &mut peer,
            r#"{"type":"auth_message","auth_message_type":"info","auth_message":"More."}"#,
        );
        pump();
        assert_eq!(ty(&mut peer), "post_auth_message_response");
        assert_eq!(c.notice_text(), "More.");
    }
    write_greetd(&mut peer, success);
    pump();
    assert_eq!(
        read_greetd(&mut peer),
        r#"{"cmd":["gnome-session"],"env":["XDG_SESSION_TYPE=wayland"],"session":"gnome","type":"start_session"}"#
    );
    assert!(!c.succeeded());
    write_greetd(&mut peer, r#"{"type":"error"}"#);
    pump();
    assert!(c.failed());
    drop(peer);
    pump();
    let mut peer = sockets.remove(0);
    c.authenticate(String::new());
    assert!(!c.succeeded());
    assert_eq!(ty(&mut peer), "create_session");
    assert!(c.prompt().is_none());
    assert!(c.notice_text().is_empty());
    write_greetd(&mut peer, success);
    pump();
    assert_eq!(ty(&mut peer), "start_session");
    assert!(!c.succeeded());
    write_greetd(&mut peer, success);
    drop(peer);
    pump();
    assert!(c.succeeded());
    assert_eq!(
        e.borrow()
            .iter()
            .filter(|e| **e == Event::AuthenticationSucceeded)
            .count(),
        1
    );
}
#[test]
fn greetd_partial_frames_wait_for_completion_and_timeout_fails_closed() {
    let (sock, mut peer) = UnixStream::pair().unwrap();
    let sock = RefCell::new(Some(sock));
    let backend = Rc::new(GreetdBackend::new("fixture".into(), move || {
        sock.borrow_mut()
            .take()
            .ok_or(io::ErrorKind::NotConnected.into())
    }));
    let c = AuthController::new(Mode::Login, backend.clone(), Rc::new(Accounts));
    c.authenticate(String::new());
    let _ = read_greetd(&mut peer);
    let message = br#"{"type":"success"}"#;
    peer.write_all(&(message.len() as u32).to_ne_bytes())
        .unwrap();
    peer.write_all(&message[..4]).unwrap();
    backend.dispatch(Instant::now());
    assert!(c.busy());
    assert_eq!(backend.next_deadline().is_some(), true);
    peer.write_all(&message[4..]).unwrap();
    backend.dispatch(Instant::now());
    assert_eq!(
        Value::parse(&read_greetd(&mut peer)).unwrap()["type"].as_str(""),
        "start_session"
    );
    let end = backend.next_deadline().unwrap();
    backend.dispatch(end);
    assert!(c.failed());
    assert!(!c.succeeded());
}
struct Child {
    done: Rc<Cell<Option<i32>>>,
    stops: Rc<Cell<u32>>,
}
impl PasswordAttempt for Child {
    fn try_wait(&mut self) -> io::Result<Option<HelperExit>> {
        Ok(self.done.take().map(|n| {
            if n < 0 {
                HelperExit::Crashed
            } else {
                HelperExit::Exited(n)
            }
        }))
    }
    fn stop_and_reap(&mut self) {
        self.stops.set(self.stops.get() + 1);
    }
}
struct Helper {
    done: Rc<Cell<Option<i32>>>,
    stops: Rc<Cell<u32>>,
    starts: Rc<Cell<u32>>,
}
impl PamHelper for Helper {
    fn current_user(&self) -> String {
        "fixture".into()
    }
    fn password(&self, input: Secret) -> io::Result<Box<dyn PasswordAttempt>> {
        assert_eq!(input.bytes(), b"synthetic-only");
        self.done.set(None);
        self.starts.set(self.starts.get() + 1);
        Ok(Box::new(Child {
            done: self.done.clone(),
            stops: self.stops.clone(),
        }))
    }
}
#[test]
fn pam_requires_bound_identity_nonempty_secret_and_trusted_helper_exit() {
    let starts = Rc::new(Cell::new(0));
    let stops = Rc::new(Cell::new(0));
    let done = Rc::new(Cell::new(None));
    let b = Rc::new(PamBackend::new(Box::new(Helper {
        starts: starts.clone(),
        stops: stops.clone(),
        done: done.clone(),
    })));
    let c = AuthController::new(Mode::Lock, b.clone(), Rc::new(Accounts));
    b.authenticate("other", Secret::take("synthetic-only".into()));
    assert_eq!(starts.get(), 0);
    for pw in [String::new(), "x".repeat(4097), "a\0b".into()] {
        c.authenticate(pw);
        assert!(c.failed());
        assert_eq!(starts.get(), 0);
    }
    c.authenticate("synthetic-only".into());
    b.dispatch(Instant::now());
    assert!(c.busy());
    done.set(Some(1));
    b.dispatch(Instant::now());
    assert!(c.failed());
    assert!(c.error_message().is_empty());
    c.authenticate("synthetic-only".into());
    done.set(Some(-1));
    b.dispatch(Instant::now());
    assert_eq!(c.error_message(), "Authentication service unavailable");
    c.authenticate("synthetic-only".into());
    b.dispatch(b.next_deadline().unwrap());
    assert_eq!(c.error_message(), "Authentication timed out");
    assert_eq!(stops.get(), 1);
    done.set(Some(0));
    b.dispatch(Instant::now());
    assert!(!c.succeeded());
    c.authenticate("synthetic-only".into());
    b.dispatch(Instant::now());
    assert!(c.busy());
    done.set(Some(0));
    b.dispatch(Instant::now());
    assert!(c.succeeded());
    assert_eq!(starts.get(), 4);
}
#[test]
fn screen_input_policy_picker_and_clock_follow_controller_without_unlocking_display() {
    use super::auth_view::AuthScreen;
    use lawn_toolkit::base::locale::{CalendarDate, ClockTime};
    let (b, c) = Fake::pair(Mode::Lock, true);
    let screen = AuthScreen::new(c.clone());
    assert!(screen.appearance().password_collapsed);
    assert!(!screen.appearance().reader_animated);
    screen.set_blocked(true);
    c.start();
    assert!(screen.appearance().reader_animated);
    b.emit(BackendEvent::FingerprintNoMatch(
        b.fingerprint_attempt.get().unwrap(),
    ));
    assert!(!screen.appearance().password_collapsed);
    assert!(!screen.unlock_key(0xff0d, false));
    c.set_password_required(false);
    assert!(!screen.unlock_key(0xff0d, true));
    assert!(!screen.unlock_key(0x20, false));
    assert!(screen.unlock_key(0xff8d, false));
    assert!(c.succeeded());
    assert_eq!(b.count("accept"), 0);
    let (_, c) = Fake::pair(Mode::Login, false);
    let screen = AuthScreen::new(c.clone());
    screen.set_picker_open(true);
    assert!(!screen.picker_open());
    c.set_users(vec!["a".into(), "b".into()]);
    screen.set_picker_open(true);
    assert!(screen.picker_open());
    c.authenticate("ignored".into());
    assert!(!screen.picker_open());
    assert!(!screen.appearance().choices_enabled);
    let time = ClockTime {
        hour: 0,
        minute: 59,
        second: 59,
        millisecond: 995,
    };
    let date = CalendarDate {
        year: 2026,
        month: 12,
        day: 25,
    };
    let tick = screen.tick(date, time, None, false);
    assert_eq!(
        (tick.time.hour, tick.time.minute, tick.time_pattern),
        (12, 59, "H:mm")
    );
    assert_eq!(tick.next_tick, None);
    screen.set_blocked(true);
    let tick = screen.tick(date, time, Some(true), false);
    assert_eq!(
        (tick.time.hour, tick.time.minute, tick.time_pattern),
        (0, 59, "HH:mm")
    );
    assert_eq!(tick.next_tick, Some(Duration::from_millis(25)));
    assert_eq!(tick.date_pattern, "ddd MMM d");
}

#[test]
fn picker_arrows_return_escape_and_tile_activation_follow_original_auth_ui() {
    use super::auth_view::AuthScreen;
    let (_, c) = Fake::pair(Mode::Login, false);
    c.set_users(vec!["alice".into(), "bob".into(), "fixture".into()]);
    let a = AuthScreen::new(c.clone());
    a.set_picker_open(true);
    assert!(a.picker_key(0xff51, 304.));
    assert!(a.picker_key(0xff0d, 304.));
    assert_eq!(c.user_name(), "bob");
    assert!(!a.picker_open());
    a.set_picker_open(true);
    let expected = c.user_name();
    a.picker_key(0xff51, 304.);
    a.picker_key(0xff1b, 304.);
    assert_eq!(c.user_name(), expected);
    assert!(!a.activate_tile(0));
    a.set_picker_open(true);
    assert!(!a.activate_tile(99));
    assert!(a.activate_tile(0));
    assert_eq!(c.user_name(), "alice");
    assert!(!a.picker_open());
    c.authenticate("fixture".into());
    a.set_picker_open(true);
    assert!(!a.picker_open());
}

#[test]
fn fingerprint_requires_current_live_lock_attempt_not_sleep_or_login() {
    let (b, c) = Fake::pair(Mode::Lock, true);
    let unrelated = super::auth_backend::FingerprintAttempt::fresh();
    b.emit(BackendEvent::FingerprintSucceeded(unrelated));
    assert!(!c.succeeded());
    c.start();
    let old = b.fingerprint_attempt.get().unwrap();
    c.set_sleeping(true);
    b.emit(BackendEvent::FingerprintSucceeded(old));
    assert!(!c.succeeded());
    c.set_sleeping(false);
    let current = b.fingerprint_attempt.get().unwrap();
    assert_ne!(old, current);
    b.emit(BackendEvent::FingerprintNoMatch(old));
    b.emit(BackendEvent::FingerprintSucceeded(old));
    assert!(!c.succeeded());
    assert!(!c.fingerprint_locked_out());
    b.emit(BackendEvent::FingerprintSucceeded(current));
    assert!(c.succeeded());

    let (b, login) = Fake::pair(Mode::Login, true);
    login.start();
    b.emit(BackendEvent::FingerprintSucceeded(current));
    assert!(!login.succeeded());
}
