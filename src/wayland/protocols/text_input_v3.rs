// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::text_input::{TextInputEdit, TextInputState};
use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{
    ChangeCause, ZwpTextInputV3,
};

/// The four outcomes of the source applyCommit; the native relay executes
/// the corresponding existing activate/deactivate/stateChanged operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApplyCommit {
    None,
    Deactivate,
    Activate,
    StateChanged,
}
#[derive(Default)]
pub struct TextInputV3State {
    state: TextInputState,
    pending: TextInputState,
    pending_enabled: bool,
    enabled: bool,
    enable: Option<bool>,
    serial: u32,
    entered: bool,
}
impl TextInputV3State {
    pub fn state(&self) -> &TextInputState {
        &self.state
    }
    pub fn serial(&self) -> u32 {
        self.serial
    }
    pub fn attached(&self) -> bool {
        self.entered
    }
    pub fn pending_mut(&mut self) -> &mut TextInputState {
        &mut self.pending
    }
    pub fn enable(&mut self) {
        self.pending = TextInputState::default();
        self.enable = Some(true);
    }
    pub fn disable(&mut self) {
        self.enable = Some(false);
    }
    // The native relay first deactivates the previous context, then calls
    // this on focus transition and sends leave/enter for actual resources.
    pub fn focus_changed(&mut self, entered: bool) {
        self.entered = entered;
        self.pending = TextInputState::default();
        self.state = TextInputState::default();
        self.pending_enabled = false;
        self.enabled = false;
        self.enable = None;
    }
    pub fn commit(
        &mut self,
        focused_client: bool,
        active_this: bool,
        active_other: bool,
    ) -> ApplyCommit {
        self.serial = self.serial.wrapping_add(1);
        let enable = self.enable.take();
        if !self.entered || !focused_client {
            self.pending = TextInputState::default();
            return ApplyCommit::None;
        }
        if enable == Some(true) && active_other {
            self.pending = self.state.clone();
            self.pending_enabled = self.enabled;
            return ApplyCommit::None;
        }
        if let Some(enable) = enable {
            self.pending_enabled = enable;
        }
        self.state = self.pending.clone();
        self.enabled = self.pending_enabled;
        self.pending.cause = ChangeCause::InputMethod as u32;
        if !self.enabled {
            self.state = TextInputState::default();
            self.pending = TextInputState::default();
            return ApplyCommit::Deactivate;
        }
        if !active_this || enable == Some(true) {
            ApplyCommit::Activate
        } else {
            ApplyCommit::StateChanged
        }
    }
    pub fn send_edit(&self, resource: &ZwpTextInputV3, edit: &TextInputEdit) {
        if let Some((before, after)) = edit.deletion {
            resource.delete_surrounding_text(before, after);
        }
        if let Some(commit) = &edit.commit {
            resource.commit_string(Some(commit.clone()));
        }
        // GTK treats an empty non-null preedit as an open composition.
        resource.preedit_string(
            (!edit.preedit.is_empty()).then(|| edit.preedit.clone()),
            edit.begin,
            edit.end,
        );
        resource.done(self.serial);
    }
    pub fn acknowledge(&self, resource: &ZwpTextInputV3, current_preedit: &TextInputEdit) {
        if self.entered {
            self.send_edit(resource, current_preedit);
        } else {
            resource.done(self.serial);
        }
    }
}
