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

/// Immutable disposition of ordinary input evidence for one native client
/// lifetime. This is only a restrictive filter; existing resource, session
/// and operation checks still decide whether any ordinary evidence is usable.
/// Missing or foreign client data never supplies such a disposition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InputEvidenceScope {
    Ordinary,
    Restricted,
}
impl InputEvidenceScope {
    fn allows_ordinary(self) -> bool {
        matches!(self, Self::Ordinary)
    }
}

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
    fn ordinary_input_data(&self, data: Option<&TrackedClientData>) -> bool {
        data.is_some_and(|data| {
            Weak::ptr_eq(&data.tracker, &Arc::downgrade(&self.state))
                && data.input_evidence.allows_ordinary()
        })
    }
    pub(crate) fn ordinary_input_evidence(&self, client: &Client) -> bool {
        self.owns_client(client) && self.ordinary_input_data(client.get_data::<TrackedClientData>())
    }
    pub(crate) fn ordinary_backend_input_evidence(&self, handle: &Handle, id: &ClientId) -> bool {
        !self.is_client_destroyed(id)
            && self.ordinary_input_data(
                handle
                    .get_client_data(id.clone())
                    .ok()
                    .and_then(|data| data.downcast_arc::<TrackedClientData>().ok())
                    .as_deref(),
            )
    }
    /// Called for every insertion into the native Display. The weak tracker
    /// preserves the source contract that clients may outlive their tracker.
    pub fn client_data(&self) -> Arc<dyn ClientData> {
        self.client_data_with(Arc::new(()))
    }
    /// Ordinary display adapter data alongside the existing lifetime
    /// observer, not an independent registry or evidence grant. The server's
    /// explicit native insertion routes specify their own disposition.
    pub fn client_data_with(&self, data: Arc<dyn ClientData>) -> Arc<TrackedClientData> {
        self.client_data_with_credentials(data, None, InputEvidenceScope::Ordinary)
    }
    pub(crate) fn client_data_with_credentials(
        &self,
        data: Arc<dyn ClientData>,
        credentials: Option<rustix::net::UCred>,
        input_evidence: InputEvidenceScope,
    ) -> Arc<TrackedClientData> {
        Arc::new(TrackedClientData {
            tracker: Arc::downgrade(&self.state),
            data,
            credentials,
            input_evidence,
        })
    }
}
pub struct TrackedClientData {
    tracker: Weak<Mutex<State>>,
    data: Arc<dyn ClientData>,
    credentials: Option<rustix::net::UCred>,
    input_evidence: InputEvidenceScope,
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

#[cfg(test)]
mod evidence_scope_tests {
    use super::*;

    #[test]
    fn immutable_native_client_data_preserves_explicit_evidence_disposition() {
        let tracker = ClientTracker::new();
        let ordinary =
            tracker.client_data_with_credentials(Arc::new(()), None, InputEvidenceScope::Ordinary);
        let restricted = tracker.client_data_with_credentials(
            Arc::new(()),
            None,
            InputEvidenceScope::Restricted,
        );
        assert!(tracker.ordinary_input_data(Some(&ordinary)));
        assert!(!tracker.ordinary_input_data(Some(&restricted)));
        assert!(Weak::ptr_eq(&ordinary.tracker, &restricted.tracker));
        // The data does not acquire an actual client or hold the tracker
        // alive merely by carrying a disposition.
        assert_eq!(tracker.tracked_client_count(), 0);
        drop(tracker);
        assert!(ordinary.tracker.upgrade().is_none());
        assert!(restricted.tracker.upgrade().is_none());
    }

    #[test]
    fn missing_or_foreign_evidence_data_fails_the_exact_owner_predicate() {
        let tracker = ClientTracker::new();
        let foreign = ClientTracker::new();
        let known = tracker.client_data_with(Arc::new(()));
        let foreign_data = foreign.client_data_with(Arc::new(()));
        // This is only the local data predicate, not a live client or
        // ordinary input admission. The native checks also require tracking.
        assert!(tracker.ordinary_input_data(Some(&known)));
        assert!(!tracker.ordinary_input_data(None));
        assert!(!tracker.ordinary_input_data(Some(&foreign_data)));
        assert_eq!(tracker.tracked_client_count(), 0);
        assert_eq!(foreign.tracked_client_count(), 0);
    }
}
