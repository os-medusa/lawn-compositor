// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use lawn_toolkit::base::signal::Signal;
use std::{
    os::fd::{BorrowedFd, RawFd},
    path::Path,
};
/// Opaque session-local token for the original libseat device id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(pub(crate) u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenedDevice {
    pub id: DeviceId,
    /// The session owns the descriptor, which becomes invalid at close.
    /// Prefer with_device_fd when making a scoped native request.
    pub fd: RawFd,
}
pub trait Session {
    fn seat_name(&self) -> String;
    fn is_active(&self) -> bool;
    fn open_device(&self, path: &Path) -> Option<OpenedDevice>;
    /// Native provider is notified before its descriptor is closed.
    fn close_device(&self, id: DeviceId);
    fn with_device_fd(&self, id: DeviceId, action: &mut dyn FnMut(BorrowedFd<'_>)) -> bool;
    fn switch_session(&self, vt: i32);
    /// In particular false is emitted before acknowledging a seat disable.
    fn active_changed(&self) -> &Signal<bool>;
}
