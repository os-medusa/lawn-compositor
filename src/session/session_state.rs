// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Session state follows Ash at revision 7acd40ddefff49c9d36144999aafdbb674dbd07a.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SessionState {
    #[default]
    Active,
    Login,
    Locking,
    Locked,
    Unlocking,
}
impl SessionState {
    /// Both transitions remain blocked until secure presentation completes.
    pub const fn is_blocked(self) -> bool {
        !matches!(self, Self::Active)
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "Active",
            Self::Login => "Login",
            Self::Locking => "Locking",
            Self::Locked => "Locked",
            Self::Unlocking => "Unlocking",
        }
    }
}
pub trait SessionObserver {
    fn on_session_state_changed(&self, state: SessionState);
    fn on_session_outputs_changed(&self) {}
    fn on_session_sleeping_changed(&self, _: bool) {}
    /// Native VT/seat activity is independent of system sleep.
    fn on_session_seat_active_changed(&self, _: bool) {}
    fn on_auth_ui_presentation_changed(&self, _: bool) {}
}
