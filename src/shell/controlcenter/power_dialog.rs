// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::base::{i18n::tr, signal::Signal};
use std::cell::Cell;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Reboot,
    Shutdown,
    Logout,
}
impl Action {
    pub fn title(self) -> String {
        tr(match self {
            Self::Reboot => "Restart now?",
            Self::Shutdown => "Shut down now?",
            Self::Logout => "Log out now?",
        })
    }
    pub fn confirm_text(self) -> String {
        tr(match self {
            Self::Reboot => "Restart",
            Self::Shutdown => "Shut Down",
            Self::Logout => "Log Out",
        })
    }
}
/// A confirmation model only. The owner (PowerActions in the source) is
/// responsible for any actual quit/power operations after acceptance.
#[derive(Default)]
pub struct PowerDialog {
    pending: Cell<Option<Action>>,
    pub accepted: Signal<Action>,
    pub rejected: Signal<Action>,
}
impl PowerDialog {
    pub fn text() -> String {
        tr("Every application is asked to quit first, so you can save your work.")
    }
    pub fn open(&self, action: Action) {
        self.pending.set(Some(action));
    }
    pub fn pending(&self) -> Option<Action> {
        self.pending.get()
    }
    pub fn close(&self) {
        self.pending.set(None);
    }
    pub fn finish(&self, accept: bool) {
        if let Some(action) = self.pending.take() {
            if accept {
                self.accepted.emit(action);
            } else {
                self.rejected.emit(action);
            }
        }
    }
}
