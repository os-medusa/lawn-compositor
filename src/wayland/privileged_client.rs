//
// Source PrivilegedClients: trust only the explicitly adopted session
// socketpair, never named socket clients or credentials. Native
// GlobalDispatch::can_view applies per-global authorization before bind.
use super::{
    client_tracker::{InputEvidenceScope, TrackedClientData},
    protocols::{
        ProtocolState,
        layer_shell::{PassiveAvailabilityLease, PassiveAvailabilityTerminal, PassiveShellSession},
    },
    server::Server,
};
use lawn_toolkit::base::signal::Subscription;
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    process::{Pid, PidfdFlags, pidfd_open},
};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    io,
    os::{fd::OwnedFd, unix::net::UnixStream},
    rc::{Rc, Weak as RcWeak},
    sync::{Arc, Mutex, Weak},
};
use wayland_server::{
    Client,
    backend::{ClientData, ClientId, DisconnectReason},
};
/// The externally supervised shell's narrowly scoped identities. They are
/// not the historical trusted shell role and carry no capture/clipboard grant.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ShellComponent {
    Dock,
    Panel,
}
/// Internal launch target for the existing supervised connection owner.
/// Unified is a host lifetime only: no component, trusted-shell, input,
/// clipboard or capture rights follow from it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum SupervisedTarget {
    Component(ShellComponent),
    Unified,
}
impl SupervisedTarget {
    fn input_evidence_scope(self) -> InputEvidenceScope {
        match self {
            // Preserve the existing separate component source behavior.
            Self::Component(_) => InputEvidenceScope::Ordinary,
            // The unified transport never serves ordinary input evidence,
            // even before admission or after the supervisor lease retires.
            Self::Unified => InputEvidenceScope::Restricted,
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Shell,
    Capture,
    Supervised(SupervisedTarget),
}
struct Supervised {
    client: ClientId,
    // Set only after the private peer was inherited by a successfully
    // spawned direct child. PID reuse cannot re-authorize an old endpoint.
    process: Option<OwnedFd>,
}
impl Supervised {
    fn live(&self) -> bool {
        self.process.as_ref().is_some_and(|process| {
            poll(
                &mut [PollFd::new(process, PollFlags::IN)],
                Some(&Timespec {
                    tv_sec: 0,
                    tv_nsec: 0,
                }),
            ) == Ok(0)
        })
    }
}
#[derive(Default)]
struct Trusted {
    enabled: bool,
    shell: Option<ClientId>,
    captures: HashSet<ClientId>,
    supervised: HashMap<SupervisedTarget, Supervised>,
}
impl Trusted {
    fn can_reserve_supervised(&self, target: SupervisedTarget) -> bool {
        self.enabled
            && match target {
                SupervisedTarget::Component(_) => {
                    !self.supervised.contains_key(&SupervisedTarget::Unified)
                        && !self.supervised.contains_key(&target)
                }
                SupervisedTarget::Unified => self.supervised.is_empty(),
            }
    }
}
/// An opaque observation of the actual verified unified supervisor
/// connection. It retains neither a connection nor its process lease,
/// and becomes unavailable permanently when the exact owner retires.
pub struct UnifiedHostObservation {
    owner: Weak<Mutex<Trusted>>,
    client: ClientId,
}
impl UnifiedHostObservation {
    pub fn is_current(&self) -> bool {
        self.owner.upgrade().is_some_and(|owner| {
            let state = owner.lock().unwrap();
            state.enabled
                && state
                    .supervised
                    .get(&SupervisedTarget::Unified)
                    .is_some_and(|entry| entry.client == self.client && entry.live())
        })
    }
    /// A read-only check that the observation belongs to the existing
    /// native owner. It never produces a verified observation.
    pub(crate) fn belongs_to(&self, gate: &PrivilegeGate) -> bool {
        self.owner.ptr_eq(&Arc::downgrade(&gate.0)) && self.is_current()
    }

    /// Check the actual request client as well as the observation's
    /// exact owner. A matching raw client ID alone cannot establish this.
    pub fn matches(&self, client: &Client) -> bool {
        client.id() == self.client
            && self
                .owner
                .upgrade()
                .is_some_and(|owner| PrivilegeGate(owner).is_supervised_unified_host(client))
    }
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
                Kind::Supervised(target) => state
                    .supervised
                    .get(&target)
                    .is_some_and(|entry| entry.client == client.id() && entry.live()),
            }
    }
    pub fn is_trusted(&self, client: &Client) -> bool {
        self.authorized(client, Kind::Shell)
    }
    pub fn is_capture_connection(&self, client: &Client) -> bool {
        self.authorized(client, Kind::Capture)
    }
    /// Protocol owners must additionally enforce their own current session
    /// and operation/epoch rules; this is connection identity only.
    pub fn is_supervised_shell(&self, client: &Client, component: ShellComponent) -> bool {
        self.authorized(
            client,
            Kind::Supervised(SupervisedTarget::Component(component)),
        )
    }
    /// Observe only the exact verified unified host connection lifetime.
    /// Its component roles and current session must be checked separately;
    /// none of the existing component predicates recognizes this target.
    pub fn is_supervised_unified_host(&self, client: &Client) -> bool {
        self.authorized(client, Kind::Supervised(SupervisedTarget::Unified))
    }
    /// Observe the real verified host before any native root exists.
    /// This is not a session admission, role association or operation grant.
    pub fn observe_supervised_unified_host(
        &self,
        client: &Client,
    ) -> Option<UnifiedHostObservation> {
        self.is_supervised_unified_host(client)
            .then(|| UnifiedHostObservation {
                owner: Arc::downgrade(&self.0),
                client: client.id(),
            })
    }
    pub fn is_any_supervised_shell(&self, client: &Client) -> bool {
        self.is_supervised_shell(client, ShellComponent::Dock)
            || self.is_supervised_shell(client, ShellComponent::Panel)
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
            Kind::Supervised(target) => {
                // Recheck under the existing owner even if client
                // initialization occurs after reservation lookup. Never
                // replace another lease or admit both startup modes.
                if !state.can_reserve_supervised(target) {
                    return;
                }
                state.supervised.insert(
                    target,
                    Supervised {
                        client: id,
                        process: None,
                    },
                );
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
            Kind::Supervised(target) => {
                if state
                    .supervised
                    .get(&target)
                    .is_some_and(|entry| entry.client == id)
                {
                    state.supervised.remove(&target);
                }
            }
        }
    }
}

/// A factory for only the existing supervised endpoints and the distinct
/// unified host lifetime. This cannot create capture, trusted shell or
/// arbitrary adopted-socket clients.
pub(crate) struct SupervisedShellConnections<S: 'static> {
    server: RcWeak<Server<S>>,
    gate: PrivilegeGate,
}
impl<S: 'static> Clone for SupervisedShellConnections<S> {
    fn clone(&self) -> Self {
        Self {
            server: self.server.clone(),
            gate: self.gate.clone(),
        }
    }
}
impl<S: 'static> SupervisedShellConnections<S> {
    /// Identity of the installed server owner, not a client authorization.
    pub(crate) fn belongs_to(&self, gate: &PrivilegeGate) -> bool {
        self.server.strong_count() != 0 && Arc::ptr_eq(&self.gate.0, &gate.0)
    }

    #[cfg(test)]
    pub(crate) fn create(
        &self,
        component: ShellComponent,
    ) -> io::Result<(UnixStream, SupervisedShellLease<S>)> {
        self.create_for(SupervisedTarget::Component(component))
    }

    /// Same process/connection lease owner for either explicit launch mode.
    /// The native session still selects separate components by default.
    pub(crate) fn create_for(
        &self,
        target: SupervisedTarget,
    ) -> io::Result<(UnixStream, SupervisedShellLease<S>)> {
        let server = self.server.upgrade().ok_or(io::ErrorKind::NotConnected)?;
        {
            let state = self.gate.0.lock().unwrap();
            if !state.enabled {
                return Err(io::ErrorKind::NotConnected.into());
            }
            if !state.can_reserve_supervised(target) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
        }
        let (accepted, peer) = UnixStream::pair()?;
        let client = server.insert_client_with_data(
            accepted,
            Arc::new(Connection {
                state: Arc::downgrade(&self.gate.0),
                kind: Kind::Supervised(target),
            }),
            target.input_evidence_scope(),
        )?;
        Ok((
            peer,
            SupervisedShellLease {
                server: self.server.clone(),
                gate: self.gate.clone(),
                target,
                client,
                passive_availability: Default::default(),
            },
        ))
    }
}

/// Exact connection lifetime of one child. Dropping/replacing this owner
/// revokes its role before closing the socket, even if a child passed its
/// endpoint to another process. No reconnect on the public socket inherits it.
pub(crate) struct SupervisedShellLease<S: 'static> {
    server: RcWeak<Server<S>>,
    gate: PrivilegeGate,
    target: SupervisedTarget,
    client: Client,
    passive_availability: RefCell<Option<PassiveAvailabilityLease>>,
}
impl<S: 'static> SupervisedShellLease<S> {
    /// The supervisor supplies only the PID of its actually started child,
    /// before its Process owner can dispatch a reap. All requests check a
    /// stable pidfd, never the numeric PID or a claimed identity.
    pub(crate) fn activate(&self, pid: u32) -> io::Result<()> {
        let pid = Pid::from_raw(i32::try_from(pid).map_err(|_| io::ErrorKind::InvalidInput)?)
            .ok_or(io::ErrorKind::InvalidInput)?;
        let process = pidfd_open(pid, PidfdFlags::empty())?;
        let mut state = self.gate.0.lock().unwrap();
        if !state.enabled {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let entry = state
            .supervised
            .get_mut(&self.target)
            .filter(|entry| entry.client == self.client.id() && entry.process.is_none())
            .ok_or(io::ErrorKind::NotConnected)?;
        entry.process = Some(process);
        if !entry.live() {
            entry.process.take();
            return Err(io::ErrorKind::NotConnected.into());
        }
        Ok(())
    }
}
impl SupervisedShellLease<ProtocolState> {
    /// Only the existing verified direct child lease can make the already
    /// checked passive role/geometry interfaces available to its own host.
    /// The installation is not a launch selection or an operation grant.
    pub(crate) fn install_passive_availability(
        &self,
        owner: &Rc<PassiveShellSession>,
        connections: &SupervisedShellConnections<ProtocolState>,
    ) -> io::Result<()> {
        if self.target != SupervisedTarget::Unified || self.passive_availability.borrow().is_some()
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let server = self.server.upgrade().ok_or(io::ErrorKind::NotConnected)?;
        let host = self
            .gate
            .observe_supervised_unified_host(&self.client)
            .ok_or(io::ErrorKind::NotConnected)?;
        let availability = owner.register_passive_availability(&server, connections, host)?;
        self.passive_availability.replace(Some(availability));
        Ok(())
    }

    pub(crate) fn has_mapped_root(&self) -> bool {
        self.passive_availability
            .borrow()
            .as_ref()
            .is_some_and(PassiveAvailabilityLease::has_mapped_root)
    }

    /// Local terminal observation of the exact installed passive registration.
    /// The caller must still match the event to its currently owned lease.
    pub(crate) fn on_passive_terminal(
        &self,
        callback: impl Fn(PassiveAvailabilityTerminal) + 'static,
    ) -> Option<Subscription> {
        self.passive_availability
            .borrow()
            .as_ref()
            .map(|availability| availability.on_terminal(callback))
    }

    pub(crate) fn matches_passive_terminal(&self, event: &PassiveAvailabilityTerminal) -> bool {
        self.passive_availability
            .borrow()
            .as_ref()
            .is_some_and(|availability| availability.matches_terminal(event))
    }
}
impl<S: 'static> Drop for SupervisedShellLease<S> {
    fn drop(&mut self) {
        // Retire the exact passive registration before the underlying lease.
        drop(self.passive_availability.take());
        let id = self.client.id();
        {
            let mut state = self.gate.0.lock().unwrap();
            if state
                .supervised
                .get(&self.target)
                .is_some_and(|entry| entry.client == id)
            {
                state.supervised.remove(&self.target);
            }
        }
        if let Some(server) = self.server.upgrade() {
            server.disconnect_client(id);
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
    pub(crate) fn supervised_shell_connections(&self) -> SupervisedShellConnections<S> {
        SupervisedShellConnections {
            server: self.server.clone(),
            gate: self.gate.clone(),
        }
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
            InputEvidenceScope::Ordinary,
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
            InputEvidenceScope::Ordinary,
        )?;
        Ok(peer)
    }
    pub fn shutdown(&self) {
        let mut state = self.gate.0.lock().unwrap();
        state.enabled = false;
        state.shell = None;
        state.captures.clear();
        state.supervised.clear();
    }
}
impl<S: 'static> Drop for PrivilegedClients<S> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command};
    struct ChildFixture(Child);
    impl Drop for ChildFixture {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    #[test]
    fn revoked_idle_supervised_connection_closes_peer_and_drains_backend() {
        verify_revoked_connection(0);
    }

    #[test]
    fn revoked_supervised_connection_among_ready_peers_does_not_strand_dispatch() {
        verify_revoked_connection(40);
    }

    #[test]
    fn shutdown_drains_last_revoked_lease_without_an_intervening_dispatch() {
        use std::io::Read;
        let server = Server::new(()).unwrap();
        let owner = PrivilegedClients::new(&server);
        let gate = owner.gate();
        let (mut peer, lease) = owner
            .supervised_shell_connections()
            .create(ShellComponent::Panel)
            .unwrap();
        lease.activate(std::process::id()).unwrap();
        peer.set_nonblocking(true).unwrap();
        let client = lease.client.clone();
        let id = client.id();
        let backend = server.handle().backend_handle();
        drop(lease);
        assert!(!gate.is_any_supervised_shell(&client));
        assert_eq!(server.tracked_client_count(), 0);
        assert_eq!(peer.read(&mut [0; 1]).unwrap(), 0);
        // The real supervisor can go straight to ordered shutdown without
        // pumping the loop between authority revocation and display stop.
        server.shutdown().unwrap();
        assert!(backend.get_client_data(id).is_err());
        server.shutdown().unwrap();
    }

    fn verify_revoked_connection(ready_peers: usize) {
        use std::{
            io::{Read, Write},
            time::Duration,
        };

        let server = Server::new(()).unwrap();
        let owner = PrivilegedClients::new(&server);
        let gate = owner.gate();
        let factory = owner.supervised_shell_connections();
        let (mut peer, panel) = factory.create(ShellComponent::Panel).unwrap();
        let (mut sibling_peer, sibling) = factory.create(ShellComponent::Dock).unwrap();
        peer.set_nonblocking(true).unwrap();
        sibling_peer.set_nonblocking(true).unwrap();
        panel.activate(std::process::id()).unwrap();
        sibling.activate(std::process::id()).unwrap();
        let old = panel.client.clone();
        let old_id = old.id();
        let handle = server.handle().backend_handle();

        // No client traffic is necessary to retire a supervised connection.
        assert_eq!(server.dispatch(Duration::ZERO).unwrap(), 0);
        assert!(gate.is_supervised_shell(&old, ShellComponent::Panel));
        assert_eq!(
            peer.read(&mut [0u8; 1]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );

        // Make unrelated clients ready before the revoked fd, exceeding
        // one backend epoll batch. A retained duplicate of a dead client
        // must not strand an old HUP registration or starve live clients.
        let request: Vec<u8> = [1u32, 12u32 << 16, 2u32]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect(); // wl_display.sync(new wl_callback@2)
        let mut unrelated = Vec::new();
        for _ in 0..ready_peers {
            let (accepted, mut remote) = UnixStream::pair().unwrap();
            let client = server.insert_client(accepted).unwrap();
            remote.write_all(&request).unwrap();
            unrelated.push((client, remote));
        }
        drop(panel);
        assert!(!gate.is_any_supervised_shell(&old));
        assert!(server.is_client_destroyed(&old_id));
        assert_eq!(peer.read(&mut [0u8; 1]).unwrap(), 0);
        assert!(gate.is_supervised_shell(&sibling.client, ShellComponent::Dock));
        assert_eq!(
            sibling_peer.read(&mut [0u8; 1]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        // Normal dispatch retires actual backend state, not only tracker
        // authority, and still services every unrelated pending request.
        assert!(server.dispatch(Duration::ZERO).unwrap() >= unrelated.len());
        server.flush().unwrap();
        assert!(handle.get_client_data(old_id).is_err());
        assert_eq!(server.tracked_client_count(), unrelated.len() + 1);
        for (client, _) in &unrelated {
            assert!(handle.get_client_data(client.id()).is_ok());
        }
        assert_eq!(server.dispatch(Duration::ZERO).unwrap(), 0);

        // A replacement receives a genuinely new generation; old client
        // identity never recovers even if its peer remained open.
        let (_replacement_peer, replacement) = factory.create(ShellComponent::Panel).unwrap();
        replacement.activate(std::process::id()).unwrap();
        assert!(!gate.is_any_supervised_shell(&old));
        assert!(gate.is_supervised_shell(&replacement.client, ShellComponent::Panel));
        server.shutdown().unwrap();
    }

    #[test]
    fn supervised_roles_require_live_process_and_same_exact_private_connection() {
        let server = Server::new(()).unwrap();
        let owner = PrivilegedClients::new(&server);
        let gate = owner.gate();
        let factory = owner.supervised_shell_connections();
        let (plain, _plain_peer) = UnixStream::pair().unwrap();
        let plain = server.insert_client(plain).unwrap();
        assert!(!gate.is_any_supervised_shell(&plain));
        let (_dock_peer, dock) = factory.create(ShellComponent::Dock).unwrap();
        let (_panel_peer, panel) = factory.create(ShellComponent::Panel).unwrap();
        assert!(!gate.is_any_supervised_shell(&dock.client));
        assert!(!gate.is_any_supervised_shell(&panel.client));
        assert!(factory.create(ShellComponent::Dock).is_err());

        // A local fixture process only; no real login/system session.
        let mut child = ChildFixture(Command::new("/bin/sleep").arg("30").spawn().unwrap());
        dock.activate(child.0.id()).unwrap();
        panel.activate(std::process::id()).unwrap();
        assert!(gate.is_supervised_shell(&dock.client, ShellComponent::Dock));
        assert!(!gate.is_supervised_shell(&dock.client, ShellComponent::Panel));
        assert!(gate.is_supervised_shell(&panel.client, ShellComponent::Panel));
        assert!(!gate.is_supervised_shell(&panel.client, ShellComponent::Dock));
        assert!(!gate.is_trusted(&dock.client));
        assert!(!gate.is_capture_connection(&dock.client));
        assert!(!gate.is_trusted(&panel.client));
        assert!(!gate.is_capture_connection(&panel.client));
        assert!(
            !PrivilegedClients::new(&Server::new(()).unwrap())
                .gate()
                .is_any_supervised_shell(&dock.client)
        );

        // Keep the endpoint open as if transferred. Dead-child authority
        // must nevertheless be revoked before supervisor callback/reaping.
        child.0.kill().unwrap();
        child.0.wait().unwrap();
        assert!(!gate.is_any_supervised_shell(&dock.client));
        assert!(gate.is_any_supervised_shell(&panel.client));
        let stale = dock.client.clone();
        drop(dock);
        let (_peer, replacement) = factory.create(ShellComponent::Dock).unwrap();
        replacement.activate(std::process::id()).unwrap();
        assert!(!gate.is_any_supervised_shell(&stale));
        assert!(gate.is_supervised_shell(&replacement.client, ShellComponent::Dock));
        owner.shutdown();
        assert!(!gate.is_any_supervised_shell(&replacement.client));
        assert!(!gate.is_any_supervised_shell(&panel.client));
        assert!(factory.create(ShellComponent::Dock).is_err());
    }
}

#[cfg(test)]
mod evidence_scope_tests {
    use super::*;

    #[test]
    fn existing_unified_native_target_is_never_ordinary_evidence() {
        assert_eq!(
            SupervisedTarget::Component(ShellComponent::Dock).input_evidence_scope(),
            InputEvidenceScope::Ordinary
        );
        assert_eq!(
            SupervisedTarget::Component(ShellComponent::Panel).input_evidence_scope(),
            InputEvidenceScope::Ordinary
        );
        assert_eq!(
            SupervisedTarget::Unified.input_evidence_scope(),
            InputEvidenceScope::Restricted
        );
    }
}
