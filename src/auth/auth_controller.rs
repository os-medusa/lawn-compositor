// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    auth_backend::{AuthBackend, AuthPrompt, BackendEvent, FingerprintAttempt},
    login_sessions::LoginSession,
    secret::Secret,
};
use lawn_toolkit::base::signal::{Signal, Subscription};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Login,
    Lock,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Authenticating,
    Failed,
    Succeeded,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    StateChanged,
    ConversationChanged,
    UserChanged,
    SessionChanged,
    SessionsChanged,
    UsersChanged,
    FingerprintChanged,
    PasswordAsked,
    AuthenticationFailed,
    AuthenticationSucceeded,
    SystemWoke,
}
/// Host-provided local account/presentation metadata. It never supplies an auth verdict.
pub trait AccountSource {
    fn current_user(&self) -> String;
    fn users(&self) -> Vec<String>;
    fn sessions(&self) -> Vec<LoginSession>;
    fn remembered_session(&self, user: &str) -> String;
    fn clock_format(&self, _user: &str) -> Option<bool> {
        None
    }
    fn display_name(&self, user: &str) -> String;
    /// Path plus a file-identity stamp (the same filename may be overwritten).
    fn icon(&self, user: &str) -> (String, String);
}
pub struct AuthController {
    mode: Mode,
    backend: Rc<dyn AuthBackend>,
    accounts: Rc<dyn AccountSource>,
    state: Cell<State>,
    error: RefCell<String>,
    user: RefCell<String>,
    display: RefCell<String>,
    icon: RefCell<(String, String)>,
    users: RefCell<Vec<String>>,
    icons: RefCell<Vec<(String, String)>>,
    sessions: RefCell<Vec<LoginSession>>,
    session_index: Cell<Option<usize>>,
    prompt: RefCell<Option<AuthPrompt>>,
    notice: RefCell<String>,
    notice_error: Cell<bool>,
    fingerprint_failures: Cell<u32>,
    fingerprint_attempt: Cell<Option<FingerprintAttempt>>,
    started: Cell<bool>,
    sleeping: Cell<bool>,
    password_required: Cell<bool>,
    accepted: Cell<bool>,
    events: Signal<Event>,
    subscription: RefCell<Option<Subscription>>,
}
impl AuthController {
    pub const FINGERPRINT_ATTEMPTS: u32 = 5;
    pub fn new(
        mode: Mode,
        backend: Rc<dyn AuthBackend>,
        accounts: Rc<dyn AccountSource>,
    ) -> Rc<Self> {
        let mut user = backend.default_user_name();
        if user.is_empty() && mode == Mode::Lock {
            user = accounts.current_user();
        }
        let (display, icon) = if user.is_empty() {
            (String::new(), (String::new(), String::new()))
        } else {
            (accounts.display_name(&user), accounts.icon(&user))
        };
        let this = Rc::new(Self {
            mode,
            backend,
            accounts,
            state: Cell::new(State::Idle),
            error: Default::default(),
            user: user.into(),
            display: display.into(),
            icon: icon.into(),
            users: Default::default(),
            icons: Default::default(),
            sessions: Default::default(),
            session_index: Default::default(),
            prompt: Default::default(),
            notice: Default::default(),
            notice_error: Default::default(),
            fingerprint_failures: Default::default(),
            fingerprint_attempt: Default::default(),
            started: Default::default(),
            sleeping: Default::default(),
            password_required: Cell::new(true),
            accepted: Default::default(),
            events: Default::default(),
            subscription: Default::default(),
        });
        let weak = Rc::downgrade(&this);
        this.subscription
            .replace(Some(this.backend.subscribe(Box::new(move |e| {
                if let Some(this) = weak.upgrade() {
                    this.on_backend_event(e);
                }
            }))));
        if mode == Mode::Login {
            this.set_users(this.accounts.users());
            this.set_sessions(this.accounts.sessions());
        }
        this
    }
    fn emit(&self, e: Event) {
        self.events.emit(e)
    }
    /// Observe transitions; listeners cannot manufacture a success signal.
    pub fn subscribe(&self, callback: impl Fn(Event) + 'static) -> Subscription {
        self.events.connect(callback)
    }
    pub fn mode(&self) -> Mode {
        self.mode
    }
    pub fn state(&self) -> State {
        self.state.get()
    }
    pub fn error_message(&self) -> String {
        self.error.borrow().clone()
    }
    pub fn user_name(&self) -> String {
        self.user.borrow().clone()
    }
    pub fn display_name(&self) -> String {
        self.display.borrow().clone()
    }
    pub fn icon_source(&self) -> String {
        self.icon.borrow().0.clone()
    }
    pub fn busy(&self) -> bool {
        self.state() == State::Authenticating
    }
    pub fn failed(&self) -> bool {
        self.state() == State::Failed
    }
    pub fn succeeded(&self) -> bool {
        self.state() == State::Succeeded
    }
    pub fn interactive(&self) -> bool {
        self.mode == Mode::Login && self.backend.interactive()
    }
    pub fn prompt(&self) -> Option<AuthPrompt> {
        self.prompt.borrow().clone()
    }
    pub fn notice_text(&self) -> String {
        self.notice.borrow().clone()
    }
    pub fn notice_is_error(&self) -> bool {
        self.notice_error.get()
    }
    pub fn can_select_user(&self) -> bool {
        self.mode == Mode::Login
    }
    pub fn password_required(&self) -> bool {
        self.mode == Mode::Login || self.password_required.get()
    }
    /// Only for the trusted lock owner, after it determines the account policy.
    pub fn set_password_required(&self, required: bool) {
        self.password_required.set(required);
        if !self.password_required() {
            self.stop_fingerprint();
        }
    }
    pub fn user_logins(&self) -> Vec<String> {
        self.users.borrow().clone()
    }
    pub fn user_names(&self) -> Vec<String> {
        self.users
            .borrow()
            .iter()
            .map(|u| self.accounts.display_name(u))
            .collect()
    }
    pub fn user_icons(&self) -> Vec<String> {
        self.icons.borrow().iter().map(|x| x.0.clone()).collect()
    }
    pub fn user_index(&self) -> Option<usize> {
        self.users
            .borrow()
            .iter()
            .position(|x| *x == *self.user.borrow())
    }
    pub fn can_pick_user(&self) -> bool {
        self.users.borrow().len() > 1
    }
    pub fn types_user_name(&self) -> bool {
        self.mode == Mode::Login && self.users.borrow().is_empty()
    }
    pub fn set_user_index(&self, id: usize) {
        let user = self.users.borrow().get(id).cloned();
        if let Some(u) = user {
            self.set_user_name(&u);
        }
    }
    pub fn set_users(&self, users: Vec<String>) {
        self.icons
            .replace(users.iter().map(|u| self.accounts.icon(u)).collect());
        self.users.replace(users);
        self.emit(Event::UsersChanged);
        if self.users.borrow().is_empty() || self.user_index().is_some() {
            self.emit(Event::UserChanged);
            return;
        }
        let last = self.backend.default_user_name();
        let u = if self.users.borrow().contains(&last) {
            last
        } else {
            self.users.borrow()[0].clone()
        };
        self.set_user_name(&u);
    }
    pub fn set_user_name(&self, name: &str) {
        if !self.can_select_user() || self.busy() || self.succeeded() {
            return;
        }
        let user = name
            .trim_matches(|c: char| c == ' ' || ('\t'..='\r').contains(&c))
            .to_owned();
        self.user.replace(user.clone());
        self.display.replace(self.accounts.display_name(&user));
        self.icon.replace(self.accounts.icon(&user));
        self.emit(Event::UserChanged);
        self.select_session_for(&user);
    }
    pub fn account_changed(&self, user: &str) {
        let icon = self.accounts.icon(user);
        if self.user_name() == user && self.icon.borrow().1 != icon.1 {
            self.icon.replace(icon.clone());
            self.emit(Event::UserChanged);
        }
        let pos = self.users.borrow().iter().position(|u| u == user);
        if let Some(i) = pos
            && self.icons.borrow()[i].1 != icon.1
        {
            self.icons.borrow_mut()[i] = icon;
            self.emit(Event::UsersChanged);
        }
    }
    pub fn session_names(&self) -> Vec<String> {
        self.sessions
            .borrow()
            .iter()
            .map(|s| s.name.clone())
            .collect()
    }
    pub fn session_index(&self) -> Option<usize> {
        self.session_index.get()
    }
    pub fn can_select_session(&self) -> bool {
        self.sessions.borrow().len() > 1
    }
    pub fn set_sessions(&self, sessions: Vec<LoginSession>) {
        self.sessions.replace(sessions);
        self.session_index.set(None);
        self.emit(Event::SessionsChanged);
        self.select_session_for(&self.user_name());
    }
    pub fn set_session_index(&self, index: usize) {
        if index < self.sessions.borrow().len()
            && self.session_index() != Some(index)
            && !self.busy()
            && !self.succeeded()
        {
            self.session_index.set(Some(index));
            self.emit(Event::SessionChanged);
        }
    }
    fn select_session_for(&self, user: &str) {
        if self.sessions.borrow().is_empty() {
            return;
        }
        let last = if user.is_empty() {
            String::new()
        } else {
            self.accounts.remembered_session(user)
        };
        let idx = [last.as_str(), "cutefish-wayland"]
            .into_iter()
            .filter(|id| !id.is_empty())
            .find_map(|id| self.sessions.borrow().iter().position(|s| s.id == id))
            .unwrap_or(0);
        if self.session_index.replace(Some(idx)) != Some(idx) {
            self.emit(Event::SessionChanged);
        }
    }
    fn set_state(&self, s: State, error: String) {
        if self.state() == s && *self.error.borrow() == error {
            return;
        }
        self.state.set(s);
        self.error.replace(error);
        self.emit(Event::StateChanged);
    }
    fn on_backend_event(&self, e: BackendEvent) {
        match e {
            BackendEvent::Failed(error) => {
                if self.succeeded() {
                    return;
                }
                self.prompt.take();
                self.notice.take();
                self.set_state(State::Failed, error);
                self.emit(Event::ConversationChanged);
                self.emit(Event::AuthenticationFailed);
                self.start_fingerprint();
            }
            BackendEvent::Succeeded => {
                if self.accepted.get()
                    || !self.busy()
                    || (self.mode == Mode::Lock && self.sleeping.get())
                {
                    return;
                }
                self.accepted.set(true);
                self.prompt.take();
                self.notice.take();
                self.set_state(State::Succeeded, String::new());
                self.emit(Event::ConversationChanged);
                self.backend.accept();
                self.emit(Event::AuthenticationSucceeded);
            }
            BackendEvent::FingerprintSucceeded(attempt) => {
                if !self.accepts_fingerprint(attempt) {
                    return;
                }
                self.fingerprint_attempt.take();
                self.accepted.set(true);
                self.set_state(State::Succeeded, String::new());
                self.backend.accept();
                self.emit(Event::AuthenticationSucceeded);
            }
            BackendEvent::FingerprintNoMatch(attempt) => {
                if !self.accepts_fingerprint(attempt) {
                    return;
                }
                self.fingerprint_failures
                    .set(self.fingerprint_failures.get().saturating_add(1));
                if self.fingerprint_locked_out() {
                    self.stop_fingerprint();
                    self.emit(Event::FingerprintChanged);
                }
                self.emit(Event::PasswordAsked);
            }
            BackendEvent::FingerprintEnrollmentChanged => {
                self.emit(Event::FingerprintChanged);
                if self.fingerprint_offered() {
                    self.start_fingerprint();
                } else {
                    self.stop_fingerprint();
                }
            }
            BackendEvent::SystemWoke => {
                self.start_fingerprint();
                self.emit(Event::SystemWoke);
            }
            BackendEvent::Prompted(p) => {
                if self.interactive() && self.busy() {
                    self.prompt.replace(Some(p));
                    self.emit(Event::ConversationChanged);
                }
            }
            BackendEvent::Notice(text, error) => {
                if self.interactive() && self.busy() {
                    self.notice.replace(text);
                    self.notice_error.set(error);
                    self.emit(Event::ConversationChanged);
                }
            }
        }
    }
    pub fn fingerprint_offered(&self) -> bool {
        self.mode == Mode::Lock
            && self.password_required()
            && self.backend.fingerprint_available(&self.user_name())
            && self.backend.fingerprint_enrolled()
    }
    pub fn fingerprint_locked_out(&self) -> bool {
        self.fingerprint_failures.get() >= Self::FINGERPRINT_ATTEMPTS
    }
    fn accepts_fingerprint(&self, attempt: FingerprintAttempt) -> bool {
        self.fingerprint_attempt.get() == Some(attempt)
            && self.started.get()
            && !self.sleeping.get()
            && self.fingerprint_offered()
            && !self.fingerprint_locked_out()
            && !self.accepted.get()
            && !self.succeeded()
            && !self.busy()
    }
    fn stop_fingerprint(&self) {
        // Invalidate before the backend can deliver a cancellation callback.
        if self.fingerprint_attempt.take().is_some() {
            self.backend.stop_fingerprint();
        }
    }
    fn start_fingerprint(&self) {
        if self.started.get()
            && !self.sleeping.get()
            && self.fingerprint_offered()
            && !self.fingerprint_locked_out()
            && !self.accepted.get()
            && !self.succeeded()
            && !self.busy()
        {
            let attempt = self.fingerprint_attempt.get().unwrap_or_else(|| {
                let attempt = FingerprintAttempt::fresh();
                self.fingerprint_attempt.set(Some(attempt));
                attempt
            });
            self.backend.start_fingerprint(&self.user_name(), attempt);
        }
    }
    pub fn prepare(&self) {
        if self.mode == Mode::Lock && self.password_required() {
            self.backend.check_fingerprint_enrollment(&self.user_name());
        }
    }
    pub fn start(&self) {
        self.started.set(true);
        if self.password_required() {
            self.backend.start();
        }
        self.prepare();
        self.start_fingerprint();
    }
    pub fn user_active(&self) {
        self.start_fingerprint();
    }
    pub fn set_sleeping(&self, sleep: bool) {
        if self.sleeping.replace(sleep) != sleep {
            if sleep {
                self.stop_fingerprint();
                if self.mode == Mode::Lock && self.busy() {
                    self.backend.reset();
                    self.prompt.take();
                    self.notice.take();
                    self.set_state(State::Idle, String::new());
                    self.emit(Event::ConversationChanged);
                }
            } else {
                self.start_fingerprint();
            }
        }
    }
    pub fn authenticate(&self, password: String) {
        self.authenticate_secret(Secret::take(password));
    }
    pub(super) fn authenticate_secret(&self, mut secret: Secret) {
        if !self.password_required() || self.succeeded() || self.sleeping.get() {
            return;
        }
        if self.busy() {
            if self.interactive() && self.prompt.take().is_some() {
                self.emit(Event::ConversationChanged);
                self.backend.respond(secret);
            }
            return;
        }
        self.notice.take();
        if self.interactive() {
            secret.clear();
        }
        self.stop_fingerprint();
        self.set_state(State::Authenticating, String::new());
        let session = self
            .session_index()
            .and_then(|i| self.sessions.borrow().get(i).cloned());
        if let Some(s) = session {
            self.backend.set_session(&s);
        }
        self.backend.authenticate(&self.user_name(), secret);
    }
    pub fn cancel_conversation(&self) {
        if !self.interactive() || !self.busy() || self.prompt.take().is_none() {
            return;
        }
        self.notice.take();
        self.backend.reset();
        self.set_state(State::Idle, String::new());
        self.emit(Event::ConversationChanged);
    }
    pub fn unlock_without_password(&self) {
        if !self.password_required() && !self.sleeping.get() && !self.accepted.replace(true) {
            self.set_state(State::Succeeded, String::new());
            self.emit(Event::AuthenticationSucceeded);
        }
    }
    pub fn reset(&self) {
        if self.password_required() && !self.succeeded() && !self.busy() {
            self.backend.reset();
            self.set_state(State::Idle, String::new());
        }
    }
}
