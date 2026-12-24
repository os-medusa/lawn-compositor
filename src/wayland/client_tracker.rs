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
use wayland_server::backend::{ClientData, ClientId, DisconnectReason};

#[derive(Default)]
struct State {
    clients: HashMap<ClientId, Recipient>,
    next_recipient: u64,
}

/// Real wayland-rs client lifecycle callback. A client is removed before
/// any of its protocol objects' destruction handlers run. Client IDs are
/// native backend identities, not numeric wire object IDs or addresses.
#[derive(Default)]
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
    /// Called for every insertion into the native Display. The weak tracker
    /// preserves the source contract that clients may outlive their tracker.
    pub fn client_data(&self) -> Arc<dyn ClientData> {
        self.client_data_with(Arc::new(()))
    }
    /// Allows adapter-owned client data alongside the lifetime observer, not
    /// an independent client registry.
    pub fn client_data_with(&self, data: Arc<dyn ClientData>) -> Arc<TrackedClientData> {
        Arc::new(TrackedClientData {
            tracker: Arc::downgrade(&self.state),
            data,
        })
    }
}
pub struct TrackedClientData {
    tracker: Weak<Mutex<State>>,
    data: Arc<dyn ClientData>,
}
impl TrackedClientData {
    pub fn inner_data(&self) -> &Arc<dyn ClientData> {
        &self.data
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
