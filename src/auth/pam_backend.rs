// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Password side of pam_backend.cpp. A host must provide the trusted, fixed
//! helper process, with secret input only via its private inherited stdin.
//! No built-in verifier or fingerprint flow. The optional native_helper adapter uses the existing installed helper.
pub mod event_loop;
pub mod native_helper;
use super::{
    auth_backend::{AuthBackend, BackendEvent},
    secret::Secret,
};
use lawn_toolkit::base::i18n::tr;
use lawn_toolkit::base::signal::Signal;
use std::{
    cell::{Cell, RefCell},
    io,
    time::{Duration, Instant},
};

pub enum HelperExit {
    Exited(i32),
    Crashed,
}
pub trait PasswordAttempt {
    fn try_wait(&mut self) -> io::Result<Option<HelperExit>>;
    /// Stop/reap this exact child even on timeout or controller teardown.
    fn stop_and_reap(&mut self);
}
pub trait PamHelper {
    /// Must resolve the current real UID, not a displayed username, greeter
    /// selection, environment variable, or client-supplied identity.
    fn current_user(&self) -> String;
    /// Launch only the installed, trusted cutefish-auth-helper with no args.
    /// Its success means pam_authenticate AND pam_acct_mgmt succeeded and it
    /// answered a password challenge; write the secret only to inherited stdin.
    fn password(&self, input: Secret) -> io::Result<Box<dyn PasswordAttempt>>;
}
pub struct PamBackend {
    helper: Box<dyn PamHelper>,
    child: RefCell<Option<Box<dyn PasswordAttempt>>>,
    deadline: Cell<Option<Instant>>,
    signals: Signal<BackendEvent>,
}
impl PamBackend {
    pub fn new(helper: Box<dyn PamHelper>) -> Self {
        Self {
            helper,
            child: Default::default(),
            deadline: Default::default(),
            signals: Default::default(),
        }
    }
    pub(super) fn unavailable(&self) {
        self.reset();
        self.signals.emit(BackendEvent::Failed(tr(
            "Authentication service unavailable",
        )));
    }
    pub fn next_deadline(&self) -> Option<Instant> {
        self.deadline.get()
    }
    pub fn dispatch(&self, now: Instant) {
        if self.deadline.get().is_some_and(|d| now >= d) {
            self.reset();
            self.signals
                .emit(BackendEvent::Failed(tr("Authentication timed out")));
            return;
        }
        let status = {
            let mut child = self.child.borrow_mut();
            let Some(c) = child.as_mut() else {
                return;
            };
            c.try_wait()
        };
        if matches!(status, Ok(None)) {
            return;
        }
        if status.is_err() {
            self.reset();
        } else {
            self.child.take();
            self.deadline.set(None);
        }
        match status {
            Ok(Some(HelperExit::Exited(0))) => self.signals.emit(BackendEvent::Succeeded),
            Ok(Some(HelperExit::Exited(_))) => {
                self.signals.emit(BackendEvent::Failed(String::new()))
            }
            _ => self.signals.emit(BackendEvent::Failed(tr(
                "Authentication service unavailable",
            ))),
        }
    }
}
impl AuthBackend for PamBackend {
    fn subscribe(
        &self,
        callback: Box<dyn Fn(BackendEvent)>,
    ) -> lawn_toolkit::base::signal::Subscription {
        self.signals.connect(callback)
    }
    fn default_user_name(&self) -> String {
        self.helper.current_user()
    }
    fn start(&self) {}
    fn accept(&self) {}
    fn authenticate(&self, user: &str, secret: Secret) {
        if self.child.borrow().is_some() {
            return;
        }
        if user.is_empty()
            || user != self.default_user_name()
            || secret.len() > 4096
            || secret.is_empty()
            || secret.bytes().contains(&0)
        {
            self.signals.emit(BackendEvent::Failed(String::new()));
            return;
        }
        match self.helper.password(secret) {
            Ok(child) => {
                self.child.replace(Some(child));
                self.deadline
                    .set(Some(Instant::now() + Duration::from_secs(30)));
            }
            Err(_) => self.signals.emit(BackendEvent::Failed(tr(
                "Authentication service unavailable",
            ))),
        }
    }
    fn reset(&self) {
        self.deadline.set(None);
        if let Some(mut c) = self.child.take() {
            c.stop_and_reap();
        }
    }
}
impl Drop for PamBackend {
    fn drop(&mut self) {
        self.reset();
    }
}
