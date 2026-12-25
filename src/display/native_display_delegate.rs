// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/display/types/native_display_delegate.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::display_types::{
    ConfigurationResult, DisplayConfiguration, DisplayError, DisplayId, HardwareSnapshot,
};
use lawn_toolkit::base::signal::Signal;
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
    fn configure(
        &self,
        configuration: &DisplayConfiguration,
        mode: ConfigureMode,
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
