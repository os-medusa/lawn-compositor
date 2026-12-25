// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{login_sessions::LoginSession, secret::Secret};
use lawn_toolkit::base::signal::Subscription;

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AuthPrompt {
    pub text: String,
    pub secret: bool,
}
/// Trusted backend signals only. Never deserialize this enum from client input.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum BackendEvent {
    Failed(String),
    Succeeded,
    FingerprintSucceeded,
    FingerprintNoMatch,
    FingerprintEnrollmentChanged,
    SystemWoke,
    Prompted(AuthPrompt),
    Notice(String, bool),
}
pub trait AuthBackend {
    fn subscribe(&self, callback: Box<dyn Fn(BackendEvent)>) -> Subscription;
    fn default_user_name(&self) -> String;
    fn start(&self);
    fn authenticate(&self, user: &str, secret: Secret);
    fn reset(&self);
    fn accept(&self);
    fn interactive(&self) -> bool {
        false
    }
    fn respond(&self, _secret: Secret) {}
    fn set_session(&self, _session: &LoginSession) {}
    fn fingerprint_available(&self, _user: &str) -> bool {
        false
    }
    fn fingerprint_enrolled(&self) -> bool {
        false
    }
    fn check_fingerprint_enrollment(&self, _user: &str) {}
    fn start_fingerprint(&self, _user: &str) {}
    fn stop_fingerprint(&self) {}
}
