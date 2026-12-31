// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/display/types/native_display_delegate.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{display_types::*, native_display_delegate::*};
use crate::session::session_controller::SessionController;
use lawn_toolkit::base::{event_loop::EventLoop, signal::Signal};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
pub type ConfigureHandler =
    Rc<dyn Fn(&DisplayConfiguration, ConfigureMode, &ConfigureOperation) -> ConfigurationResult>;
pub type PowerHandler = Rc<dyn Fn(&[DisplayId], PowerState) -> ConfigurationResult>;
fn failure(code: DisplayErrorCode, message: &str) -> ConfigurationResult {
    ConfigurationResult {
        error: DisplayError {
            code,
            message: message.into(),
            affected_displays: vec![],
        },
        ..Default::default()
    }
}
pub struct CallbackNativeDisplayDelegate {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    session: Option<Weak<SessionController>>,
    epoch: Cell<u64>,
    snapshot: RefCell<HardwareSnapshot>,
    configure: Option<ConfigureHandler>,
    power: Option<PowerHandler>,
    invalidated: Signal<u64>,
}
impl CallbackNativeDisplayDelegate {
    pub fn new(
        ev: &Rc<EventLoop>,
        snapshot: HardwareSnapshot,
        session: Option<&Rc<SessionController>>,
        configure: Option<ConfigureHandler>,
        power: Option<PowerHandler>,
    ) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ev: ev.clone(),
            session: session.map(Rc::downgrade),
            epoch: Cell::new(0),
            snapshot: RefCell::new(snapshot),
            configure,
            power,
            invalidated: Signal::default(),
        })
    }
    pub fn invalidate_snapshots(&self) {
        self.epoch.set(self.epoch.get().wrapping_add(1));
        let generation = self.snapshot.borrow().topology_generation.wrapping_add(1);
        self.invalidated.emit(generation);
    }
    pub fn set_snapshot(&self, snapshot: HardwareSnapshot) {
        self.epoch.set(self.epoch.get().wrapping_add(1));
        let generation = snapshot.topology_generation;
        self.snapshot.replace(snapshot);
        self.invalidated.emit(generation);
    }
}
impl NativeDisplayDelegate for CallbackNativeDisplayDelegate {
    fn take_display_control(&self, callback: ControlCallback) {
        callback(true);
    }
    fn query_hardware(&self, callback: QueryCallback) {
        let snapshot = self.snapshot.borrow().clone();
        if snapshot.is_valid() {
            callback(Some(snapshot), DisplayError::default());
        } else {
            callback(
                None,
                DisplayError {
                    code: DisplayErrorCode::Unavailable,
                    message: "Display hardware is unavailable".into(),
                    affected_displays: vec![],
                },
            );
        }
    }
    fn begin_configuration(&self) -> ConfigureOperation {
        ConfigureOperation::capture(self.session.as_ref())
    }
    fn configure(
        &self,
        configuration: &DisplayConfiguration,
        mode: ConfigureMode,
        operation: ConfigureOperation,
        callback: ConfigureCallback,
    ) {
        let weak = self.this.clone();
        let request = configuration.clone();
        let epoch = self.epoch.get();
        self.ev.post(move |_| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.epoch.get() != epoch {
                callback(failure(
                    DisplayErrorCode::StaleConfiguration,
                    "Display snapshots were invalidated",
                ));
                return;
            }
            if !operation.current_for(this.session.as_ref()) {
                callback(ConfigureOperation::stale());
                return;
            }
            callback(this.configure.as_ref().map_or_else(
                || {
                    failure(
                        DisplayErrorCode::Unavailable,
                        "No display backend is available",
                    )
                },
                |configure| configure(&request, mode, &operation),
            ));
        });
    }
    fn set_display_power(
        &self,
        displays: &[DisplayId],
        state: PowerState,
        callback: ConfigureCallback,
    ) {
        let weak = self.this.clone();
        let displays = displays.to_vec();
        let epoch = self.epoch.get();
        self.ev.post(move |_| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.epoch.get() != epoch {
                callback(failure(
                    DisplayErrorCode::StaleConfiguration,
                    "Display snapshots were invalidated",
                ));
                return;
            }
            callback(this.power.as_ref().map_or_else(
                || {
                    failure(
                        DisplayErrorCode::UnsupportedProperty,
                        "Display power control is unavailable",
                    )
                },
                |power| power(&displays, state),
            ));
        });
    }
    fn hardware_invalidated(&self) -> &Signal<u64> {
        &self.invalidated
    }
}
