// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Source PrivilegedClients: trust only the explicitly adopted session
// socketpair, never named socket clients or credentials. Native
// GlobalDispatch::can_view applies per-global authorization before bind.
use super::{client_tracker::TrackedClientData, server::Server};
use std::{
    collections::HashSet,
    io,
    os::unix::net::UnixStream,
    rc::{Rc, Weak as RcWeak},
    sync::{Arc, Mutex, Weak},
};
use wayland_server::{
    Client,
    backend::{ClientData, ClientId, DisconnectReason},
};
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Shell,
    Capture,
}
#[derive(Default)]
struct Trusted {
    enabled: bool,
    shell: Option<ClientId>,
    captures: HashSet<ClientId>,
}
#[derive(Clone)]
pub struct PrivilegeGate(Arc<Mutex<Trusted>>);
impl PrivilegeGate {
    fn authorized(&self, client: &Client, kind: Kind) -> bool {
        // A native ClientId is backend-scoped; validate the actual data
        // owner as well as its identity and its current role.
        let Some(data) = client
            .get_data::<TrackedClientData>()
            .and_then(|d| d.inner_data().downcast_ref::<Connection>())
        else {
            return false;
        };
        if data.kind != kind || !data.state.ptr_eq(&Arc::downgrade(&self.0)) {
            return false;
        }
        let state = self.0.lock().unwrap();
        state.enabled
            && match kind {
                Kind::Shell => state.shell.as_ref() == Some(&client.id()),
                Kind::Capture => state.captures.contains(&client.id()),
            }
    }
    pub fn is_trusted(&self, client: &Client) -> bool {
        self.authorized(client, Kind::Shell)
    }
    pub fn is_capture_connection(&self, client: &Client) -> bool {
        self.authorized(client, Kind::Capture)
    }
}
struct Connection {
    state: Weak<Mutex<Trusted>>,
    kind: Kind,
}
impl ClientData for Connection {
    fn initialized(&self, id: ClientId) {
        let Some(state) = self.state.upgrade() else {
            return;
        };
        let mut state = state.lock().unwrap();
        if !state.enabled {
            return;
        }
        match self.kind {
            Kind::Shell => state.shell = Some(id),
            Kind::Capture => {
                state.captures.insert(id);
            }
        }
    }
    fn disconnected(&self, id: ClientId, _: DisconnectReason) {
        let Some(state) = self.state.upgrade() else {
            return;
        };
        let mut state = state.lock().unwrap();
        match self.kind {
            Kind::Shell => {
                if state.shell.as_ref() == Some(&id) {
                    state.shell = None;
                }
            }
            Kind::Capture => {
                state.captures.remove(&id);
            }
        }
    }
}
pub struct PrivilegedClients<S: 'static> {
    server: RcWeak<Server<S>>,
    gate: PrivilegeGate,
}
impl<S: 'static> PrivilegedClients<S> {
    pub fn new(server: &Rc<Server<S>>) -> Self {
        Self {
            server: Rc::downgrade(server),
            gate: PrivilegeGate(Arc::new(Mutex::new(Trusted {
                enabled: true,
                ..Default::default()
            }))),
        }
    }
    pub fn gate(&self) -> PrivilegeGate {
        self.gate.clone()
    }
    pub fn shell_client(&self) -> Option<ClientId> {
        self.gate.0.lock().unwrap().shell.clone()
    }
    pub fn is_trusted(&self, client: &Client) -> bool {
        self.gate.is_trusted(client)
    }
    pub fn is_capture_connection(&self, client: &Client) -> bool {
        self.gate.is_capture_connection(client)
    }
    pub fn adopt_shell_connection(&self, stream: UnixStream) -> io::Result<Client> {
        let server = self.server.upgrade().ok_or(io::ErrorKind::NotConnected)?;
        let previous = {
            let mut trusted = self.gate.0.lock().unwrap();
            if !trusted.enabled {
                return Err(io::ErrorKind::NotConnected.into());
            }
            trusted.shell.take()
        };
        // Original destroys the previous client first. Revocation precedes
        // disconnect callbacks and cannot accidentally revoke the new id.
        if let Some(previous) = previous {
            server
                .handle()
                .backend_handle()
                .kill_client(previous, DisconnectReason::ConnectionClosed);
        }
        server.insert_client_with_data(
            stream,
            Arc::new(Connection {
                state: Arc::downgrade(&self.gate.0),
                kind: Kind::Shell,
            }),
        )
    }
    pub fn create_capture_connection(&self) -> io::Result<UnixStream> {
        let server = self.server.upgrade().ok_or(io::ErrorKind::NotConnected)?;
        if !self.gate.0.lock().unwrap().enabled {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let (server_stream, peer) = UnixStream::pair()?;
        server.insert_client_with_data(
            server_stream,
            Arc::new(Connection {
                state: Arc::downgrade(&self.gate.0),
                kind: Kind::Capture,
            }),
        )?;
        Ok(peer)
    }
    pub fn shutdown(&self) {
        let mut state = self.gate.0.lock().unwrap();
        state.enabled = false;
        state.shell = None;
        state.captures.clear();
    }
}
impl<S: 'static> Drop for PrivilegedClients<S> {
    fn drop(&mut self) {
        self.shutdown();
    }
}
