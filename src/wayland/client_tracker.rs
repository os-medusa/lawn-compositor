// Copyright 2023 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/client_tracker.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use crate::clipboard::selection::Recipient;
use std::{
    collections::HashMap,
    num::NonZeroU64,
    sync::{Arc, Mutex, Weak},
};
use wayland_server::{
    Client,
    backend::{ClientData, ClientId, DisconnectReason, Handle},
};

#[derive(Default)]
struct State {
    clients: HashMap<ClientId, Recipient>,
    next_recipient: u64,
}

/// Real wayland-rs client lifecycle callback. A client is removed before
/// any of its protocol objects' destruction handlers run. Client IDs are
/// native backend identities, not numeric wire object IDs or addresses.
#[derive(Clone, Default)]
pub struct ClientTracker {
    state: Arc<Mutex<State>>,
}
impl ClientTracker {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn is_client_destroyed(&self, client: &ClientId) -> bool {
        !self.state.lock().unwrap().clients.contains_key(client)
    }
    pub fn tracked_client_count(&self) -> usize {
        self.state.lock().unwrap().clients.len()
    }
    pub fn recipient(&self, client: &ClientId) -> Option<Recipient> {
        self.state.lock().unwrap().clients.get(client).copied()
    }
    pub fn clients(&self) -> Vec<ClientId> {
        self.state.lock().unwrap().clients.keys().cloned().collect()
    }
    /// A wayland-rs ClientId is backend-scoped; verify the actual
    /// ClientData's owner as well as the numeric identity.
    pub fn owns_client(&self, client: &Client) -> bool {
        !self.is_client_destroyed(&client.id())
            && client
                .get_data::<TrackedClientData>()
                .is_some_and(|data| Weak::ptr_eq(&data.tracker, &Arc::downgrade(&self.state)))
    }
    pub(crate) fn owns_backend_client(&self, handle: &Handle, id: &ClientId) -> bool {
        !self.is_client_destroyed(id)
            && handle
                .get_client_data(id.clone())
                .ok()
                .and_then(|data| data.downcast_arc::<TrackedClientData>().ok())
                .is_some_and(|data| Weak::ptr_eq(&data.tracker, &Arc::downgrade(&self.state)))
    }
    /// Called for every insertion into the native Display. The weak tracker
    /// preserves the source contract that clients may outlive their tracker.
    pub fn client_data(&self) -> Arc<dyn ClientData> {
        self.client_data_with(Arc::new(()))
    }
    /// Allows adapter-owned client data alongside the lifetime observer, not
    /// an independent client registry.
    pub fn client_data_with(&self, data: Arc<dyn ClientData>) -> Arc<TrackedClientData> {
        self.client_data_with_credentials(data, None)
    }
    pub(crate) fn client_data_with_credentials(
        &self,
        data: Arc<dyn ClientData>,
        credentials: Option<rustix::net::UCred>,
    ) -> Arc<TrackedClientData> {
        Arc::new(TrackedClientData {
            tracker: Arc::downgrade(&self.state),
            data,
            credentials,
        })
    }
}
pub struct TrackedClientData {
    tracker: Weak<Mutex<State>>,
    data: Arc<dyn ClientData>,
    credentials: Option<rustix::net::UCred>,
}
impl TrackedClientData {
    pub fn inner_data(&self) -> &Arc<dyn ClientData> {
        &self.data
    }
    /// Immutable kernel SO_PEERCRED from the actual accepted socket. A native
    /// registry filter runs under the backend lock and must not call back into
    /// DisplayHandle::get_client_credentials.
    pub(crate) fn credentials(&self) -> Option<rustix::net::UCred> {
        self.credentials
    }
}

impl ClientData for TrackedClientData {
    fn initialized(&self, client_id: ClientId) {
        if let Some(tracker) = self.tracker.upgrade() {
            let mut state = tracker.lock().unwrap();
            state.next_recipient = state
                .next_recipient
                .checked_add(1)
                .expect("client identity exhaustion");
            let id = Recipient(NonZeroU64::new(state.next_recipient).unwrap());
            state.clients.insert(client_id.clone(), id);
        }
        self.data.initialized(client_id);
    }
    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        if let Some(tracker) = self.tracker.upgrade() {
            tracker.lock().unwrap().clients.remove(&client_id);
        }
        self.data.disconnected(client_id, reason);
    }
}
