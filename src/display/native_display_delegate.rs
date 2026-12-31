// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/display/types/native_display_delegate.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::display_types::{
    ConfigurationResult, DisplayConfiguration, DisplayError, DisplayId, HardwareSnapshot,
};
use super::native_reprobe_rescue::{ReprobeReceipt, RescueReceipt};
use crate::session::session_controller::SessionController;
use lawn_toolkit::base::signal::Signal;
use std::{
    cell::OnceCell,
    rc::{Rc, Weak},
};

/// Process-local rejection check shared by TEST and COMMIT. Neither this
/// snapshot nor its absence grants native authority or describes IPC state.
#[derive(Clone)]
pub struct ConfigureOperation {
    lifecycle: Option<(Weak<SessionController>, u64)>,
    reprobe: Option<ReprobeReceipt>,
    rescue: Rc<OnceCell<RescueReceipt>>,
}

impl ConfigureOperation {
    pub(crate) fn capture(session: Option<&Weak<SessionController>>) -> Self {
        Self {
            lifecycle: session.map(|owner| {
                let revision = owner.upgrade().map_or(0, |s| s.last_lifecycle_transition());
                (owner.clone(), revision)
            }),
            reprobe: None,
            rescue: Rc::new(OnceCell::new()),
        }
    }

    pub(crate) fn with_reprobe(mut self, reprobe: Option<ReprobeReceipt>) -> Self {
        self.reprobe = reprobe;
        self
    }
    pub(super) fn reprobe(&self) -> Option<&ReprobeReceipt> {
        self.reprobe.as_ref()
    }
    pub(super) fn rescue(&self) -> Option<&RescueReceipt> {
        self.rescue.get()
    }
    pub(super) fn record_rescue(&self, receipt: RescueReceipt) -> bool {
        self.rescue.set(receipt).is_ok()
    }
    pub(super) fn ordinary_active(&self) -> bool {
        self.is_current()
            && self
                .lifecycle
                .as_ref()
                .and_then(|(owner, _)| owner.upgrade())
                .is_some_and(|s| s.allows_supervised_shell())
    }
    pub(crate) fn is_current(&self) -> bool {
        self.lifecycle.as_ref().is_none_or(|(owner, revision)| {
            owner
                .upgrade()
                .is_some_and(|s| s.last_lifecycle_transition() == *revision)
        })
    }

    pub(crate) fn current_for(&self, session: Option<&Weak<SessionController>>) -> bool {
        match (&self.lifecycle, session) {
            (Some((origin, _)), Some(owner)) => origin.ptr_eq(owner) && self.is_current(),
            (None, None) => true,
            _ => false,
        }
    }

    pub(crate) fn stale() -> ConfigurationResult {
        ConfigurationResult {
            error: DisplayError {
                code: super::display_types::DisplayErrorCode::StaleConfiguration,
                message: "Session changed before display configuration was issued".into(),
                affected_displays: vec![],
            },
            ..Default::default()
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigureMode {
    TestOnly,
    Commit,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerState {
    On,
    Off,
    Suspend,
}
pub type ControlCallback = Box<dyn FnOnce(bool)>;
pub type QueryCallback = Box<dyn FnOnce(Option<HardwareSnapshot>, DisplayError)>;
pub type ConfigureCallback = Box<dyn FnOnce(ConfigurationResult)>;
pub trait NativeDisplayDelegate {
    fn take_display_control(&self, callback: ControlCallback);
    fn query_hardware(&self, callback: QueryCallback);
    /// Sessionless model delegates have no native lifetime to track.
    fn begin_configuration(&self) -> ConfigureOperation {
        ConfigureOperation::capture(None)
    }
    fn configure(
        &self,
        configuration: &DisplayConfiguration,
        mode: ConfigureMode,
        operation: ConfigureOperation,
        callback: ConfigureCallback,
    );
    fn set_display_power(
        &self,
        displays: &[DisplayId],
        state: PowerState,
        callback: ConfigureCallback,
    );
    fn hardware_invalidated(&self) -> &Signal<u64>;
}
