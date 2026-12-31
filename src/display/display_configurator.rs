// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/display/manager/display_configurator.h/.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    display_configuration_validator::validate_extended, display_types::*,
    native_display_delegate::*, native_reprobe_rescue::ReprobeReceipt,
};
use lawn_toolkit::base::signal::Subscription;
use std::{
    cell::Cell,
    rc::{Rc, Weak},
};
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
pub struct DisplayConfigurator {
    this: Weak<Self>,
    delegate: Rc<dyn NativeDisplayDelegate>,
    busy: Cell<bool>,
    invalidated: Cell<bool>,
    _hardware_invalidated: Subscription,
}
impl DisplayConfigurator {
    pub fn new(delegate: Rc<dyn NativeDisplayDelegate>) -> Rc<Self> {
        Rc::new_cyclic(|this: &Weak<Self>| {
            let weak = this.clone();
            let subscription = delegate.hardware_invalidated().connect(move |_| {
                if let Some(this) = weak.upgrade()
                    && this.busy.get()
                {
                    this.invalidated.set(true);
                }
            });
            Self {
                this: this.clone(),
                delegate,
                busy: Cell::new(false),
                invalidated: Cell::new(false),
                _hardware_invalidated: subscription,
            }
        })
    }
    pub fn test(
        &self,
        hardware: &HardwareSnapshot,
        revision: u64,
        request: &DisplayConfiguration,
        completion: ConfigureCallback,
    ) {
        self.run(hardware, revision, request, false, None, completion);
    }
    pub fn apply(
        &self,
        hardware: &HardwareSnapshot,
        revision: u64,
        request: &DisplayConfiguration,
        completion: ConfigureCallback,
    ) {
        self.run(hardware, revision, request, true, None, completion);
    }
    pub(crate) fn apply_reprobe(
        &self,
        hardware: &HardwareSnapshot,
        revision: u64,
        request: &DisplayConfiguration,
        reprobe: Option<ReprobeReceipt>,
        completion: ConfigureCallback,
    ) {
        self.run(hardware, revision, request, true, reprobe, completion);
    }
    fn run(
        &self,
        hardware: &HardwareSnapshot,
        revision: u64,
        request: &DisplayConfiguration,
        commit: bool,
        reprobe: Option<ReprobeReceipt>,
        completion: ConfigureCallback,
    ) {
        if self.busy.get() {
            completion(failure(
                DisplayErrorCode::Busy,
                "A display operation is active",
            ));
            return;
        }
        let validated = validate_extended(hardware, revision, request);
        if !validated.succeeded {
            completion(ConfigurationResult {
                error: validated.error,
                ..Default::default()
            });
            return;
        }
        self.busy.set(true);
        self.invalidated.set(false);
        let weak = self.this.clone();
        let hardware = hardware.clone();
        let normalized = validated.normalized.clone();
        let operation = self.delegate.begin_configuration().with_reprobe(reprobe);
        self.delegate.configure(
            &validated.normalized,
            ConfigureMode::TestOnly,
            operation.clone(),
            Box::new(move |tested| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                if this.invalidated.get() {
                    this.busy.set(false);
                    completion(failure(
                        DisplayErrorCode::StaleConfiguration,
                        "Display hardware changed during configuration testing",
                    ));
                    return;
                }
                if !tested.succeeded || !commit {
                    this.busy.set(false);
                    completion(tested);
                    return;
                }
                let mut selected = tested
                    .selected
                    .clone()
                    .unwrap_or_else(|| normalized.clone());
                let checked = validate_extended(&hardware, revision, &selected);
                if !checked.succeeded
                    || (tested.selected.is_some() && !normalized.allow_mode_fallback)
                {
                    this.busy.set(false);
                    completion(failure(
                        DisplayErrorCode::TestFailed,
                        "Native testing returned an invalid or unauthorized fallback",
                    ));
                    return;
                }
                selected = checked.normalized;
                selected.allow_mode_fallback = false;
                let weak = this.this.clone();
                let selected_for_result = selected.clone();
                this.delegate.configure(
                    &selected,
                    ConfigureMode::Commit,
                    operation,
                    Box::new(move |mut result| {
                        let Some(this) = weak.upgrade() else {
                            return;
                        };
                        this.busy.set(false);
                        if result.succeeded && tested.selected.is_some() {
                            result.selected = Some(selected_for_result);
                            result.degraded = tested.degraded;
                            result.error = tested.error;
                        }
                        if this.invalidated.get() {
                            result = failure(
                                DisplayErrorCode::StaleConfiguration,
                                "Display hardware changed during configuration commit",
                            );
                        }
                        completion(result);
                    }),
                );
            }),
        );
    }
}
