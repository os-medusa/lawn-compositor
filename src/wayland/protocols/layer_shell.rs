//! Standard zwlr_layer_shell_v1 adapter. Keep resources on this Wayland
//! connection; the existing WindowManager and SurfaceHierarchy own mapping.
#[cfg(test)]
#[path = "layer_geometry_tests.rs"]
mod layer_geometry_tests;
use super::{
    ProtocolState,
    shell_geometry_observer::{self, Placement, Publisher, PublisherBinding, Targets},
    shell_surface_policy::{PlacementTarget, SurfaceProfile},
    unified_shell_role::{
        self, DataScope, HostScope, ManagerBinding, PassiveHostAvailability, RoleWire,
        protocol::{
            lawn_shell_dock_task_factory_v1::LawnShellDockTaskFactoryV1,
            lawn_shell_panel_observation_factory_v1::LawnShellPanelObservationFactoryV1,
            lawn_shell_role_manager_v1::LawnShellRoleManagerV1,
        },
    },
    wl_compositor::SurfaceResources,
    wl_output::{OutputId, OutputRegistry},
    xdg_shell::ParentlessPopupResult,
};
use crate::wm::dock_layout_manager::{DockAutoHideBehavior, NativeDockPolicy};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        output::OutputTransform,
        sub_surface::{
            OutputViewsObserver, PassiveShellRootOwner, ShellBootstrapFacts, SurfaceHierarchy,
            SurfaceId,
        },
        surface_observer::{InstallRoleState, ObserverId, ReceivedCommit, SurfaceObserver},
    },
    display::{
        display_manager::DisplayManager,
        display_types::{DisplayRotation, LogicalDisplay},
    },
    ipc::display_config_service::{DisplayConfigPublisherObservation, DisplayConfigService},
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
    wayland::{
        privileged_client::{
            PrivilegeGate, ShellComponent, SupervisedShellConnections, UnifiedHostObservation,
        },
        serial_tracker::EventType,
        server::Server,
    },
    wm::{
        layer_shell::{Commit, Handshake, LayerBand, Margins, StateError, reserve},
        shell_surface::ShellSurface,
        types::{FocusPolicy, ScreenEdge, WindowRole},
        window::Window,
        window_manager::{
            LayerZoneInstallId, ManagerObserverId, OutputArea, ShellWindowMetadata, WindowInit,
            WindowManager,
        },
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::{Point, Rect, Size},
    signal::{Signal, Subscription},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    rc::{Rc, Weak},
    sync::{Arc, Weak as ArcWeak},
};
use wayland_server::backend::ObjectId;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
    Weak as WlWeak,
    backend::{ClientId, GlobalId},
    protocol::{wl_output::WlOutput, wl_surface::WlSurface},
};

pub mod protocol {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_protocols::xdg::shell::server::*;
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_protocols::xdg::shell::server::__interfaces::*;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/wlr-layer-shell-unstable-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/wlr-layer-shell-unstable-v1.xml");
}
use protocol::{zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as surface};
// Deliberately expose only v1 (not set_layer/on-demand/exclusive_edge).
pub const LAYER_SHELL_VERSION: u32 = 1;

#[derive(Clone, Copy)]
pub struct GlobalData(u64);

/// The ordinary layer arrangement depends on logical placement, legacy
/// reservations, and the actual output object it arranges against. Rotation,
/// secondary mirror destinations and color are verified separately in the
/// current projection, not used as fictitious layer-layout invalidations.
#[derive(Clone, Debug, PartialEq)]
struct LayerLayoutInput {
    name: String,
    output: OutputId,
    bounds: Rect,
    primary: bool,
    base: Rect,
}
struct LayerLayoutBasis {
    display: Weak<DisplayManager>,
    inputs: Vec<LayerLayoutInput>,
}
impl LayerLayoutBasis {
    fn same(&self, other: &Self) -> bool {
        self.display.ptr_eq(&other.display) && self.inputs == other.inputs
    }
}
struct LayerSettlement {
    install: LayerZoneInstallId,
    basis: LayerLayoutBasis,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SettledRestingOutput {
    pub output: OutputId,
    pub logical: LogicalDisplay,
}
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SettledRestingGeometry {
    pub instance: String,
    pub seat: String,
    pub topology_generation: u64,
    pub applied_revision: u64,
    pub outputs: Vec<SettledRestingOutput>,
}
impl SettledRestingGeometry {
    /// Applied revision can advance for HDR alone. It is still fresh
    /// correlation metadata, not a separate resting-geometry epoch.
    pub(crate) fn same_geometry(&self, other: &Self) -> bool {
        self.instance == other.instance
            && self.seat == other.seat
            && self.topology_generation == other.topology_generation
            && self.outputs == other.outputs
    }
}
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum LayerGeometrySample {
    Busy,
    Unavailable,
    Ready(SettledRestingGeometry),
}

/// Crate-local observation of the existing layer owner; obtain it outside
/// the Wayland server state borrow before querying. No presentation receipt.
#[derive(Clone)]
pub(crate) struct LayerGeometryObservation(Weak<LayerRegistry>);
impl LayerGeometryObservation {
    pub(crate) fn current(&self) -> Option<SettledRestingGeometry> {
        match self.0.upgrade()?.sample_geometry(None) {
            LayerGeometrySample::Ready(value) => Some(value),
            LayerGeometrySample::Busy | LayerGeometrySample::Unavailable => None,
        }
    }
    pub(crate) fn sample_for(&self, expected: &Rc<DisplayManager>) -> LayerGeometrySample {
        self.0
            .upgrade()
            .map_or(LayerGeometrySample::Unavailable, |registry| {
                registry.sample_geometry(Some(expected))
            })
    }
    /// Cheap liveness check for an already published revision, not a grant
    /// or a replacement for sampling fresh geometry. Geometry changes are
    /// invalidated synchronously by the source subscriptions below.
    pub(crate) fn retains_settlement(&self, expected: &Rc<DisplayManager>) -> bool {
        let Some(registry) = self.0.upgrade() else {
            return false;
        };
        let Some(manager) = registry.manager.upgrade() else {
            return false;
        };
        !registry.reflowing.get()
            && !registry.dock_reflow_pending.get()
            && !registry.view_basis_disagreed.get()
            && !expected.is_publishing()
            && manager.surface_dispatcher().observation_idle()
            && manager
                .display_manager()
                .is_some_and(|display| Rc::ptr_eq(&display, expected))
            && registry
                .settlement
                .borrow()
                .as_ref()
                .is_some_and(|settled| {
                    manager.layer_zone_install_id() == Some(settled.install)
                        && settled.basis.display.ptr_eq(&Rc::downgrade(expected))
                })
    }
    pub(crate) fn on_invalidated(&self, changed: impl Fn(()) + 'static) -> Option<Subscription> {
        Some(self.0.upgrade()?.geometry_invalidated.connect(changed))
    }
}

/// Exact native resource identities and surface facts sampled from the
/// same already borrowed compositor hierarchy. These are neither a
/// preparation token nor a supervisor/role receipt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShellBootstrapRootFacts {
    pub client: ClientId,
    pub root_resource: ObjectId,
    pub output_resource: ObjectId,
    pub output: OutputId,
    pub surface: ShellBootstrapFacts,
}

/// Facts of the actual currently mapped native layer. This is not a
/// scoped Shell role, session admission, or presentation receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellLayerMappingFacts {
    pub root: SurfaceId,
    pub output: OutputId,
    pub window: u64,
    pub band: LayerBand,
    pub spec: crate::wm::layer_shell::LayerSpec,
}

/// Non-owning observation of one native layer/root/output/window mapping.
/// Reuse the existing layer and WM window lifetimes: a layer unmap retires
/// its old Window even when a later map uses the same Wayland surface.
/// Never infer a supervisor or component from this observation.
pub struct ShellLayerMappingObservation {
    layer: Weak<LayerSurface>,
    window: Weak<Window>,
    native_layer: ObjectId,
    root_resource: WlWeak<WlSurface>,
    output_resource: WlWeak<WlOutput>,
    client: ClientId,
    root: SurfaceId,
    output: OutputId,
}
impl ShellLayerMappingObservation {
    /// Reobserve the exact mapping. Unknown, destroyed, remapped or retired
    /// resource identities are unavailable. The separate role owner must
    /// validate supervisor/session, passive commit and shape on its own
    /// pre-publication paths; these facts confer no native authority.
    pub fn current(&self) -> Option<ShellLayerMappingFacts> {
        let layer = self.layer.upgrade()?;
        let native = layer.resource.upgrade().ok()?;
        let root = self.root_resource.upgrade().ok()?;
        let output = self.output_resource.upgrade().ok()?;
        let registry = layer.registry.upgrade()?;
        let old_window = self.window.upgrade()?;
        // Use the same live mapping read as legacy Dock previews and
        // Panel status hosts. The scoped observation only adds its exact
        // native resource, output and original window lifetime checks.
        let window = layer.current_mapped_window(self.root)?;
        if native.id() != self.native_layer
            || native.client()?.id() != self.client
            || root.client()?.id() != self.client
            || output.client()?.id() != self.client
            || layer.output_id.get() != Some(self.output)
            || registry.outputs.active_id_from_resource(&output) != Some(self.output)
            || !Rc::ptr_eq(&window, &old_window)
        {
            return None;
        }
        Some(ShellLayerMappingFacts {
            root: self.root,
            output: self.output,
            window: window.id(),
            band: layer.band,
            spec: layer.spec.get(),
        })
    }
}

/// A report of genuine terminal loss of the original passive registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PassiveAvailabilityLoss {
    OriginalOwnerOrPublisher,
    HostUnavailable,
}
impl PassiveAvailabilityLoss {
    pub(super) fn classify(original_current: bool, host_live: bool) -> Option<Self> {
        if !original_current {
            Some(Self::OriginalOwnerOrPublisher)
        } else if !host_live {
            Some(Self::HostUnavailable)
        } else {
            None
        }
    }
}

/// Local notification only, carrying the retired registration's exact
/// identity. It cannot acquire any host, role, session or operation grant.
pub(crate) struct PassiveAvailabilityTerminal {
    state: ArcWeak<PassiveHostAvailability>,
    reason: PassiveAvailabilityLoss,
}
impl PassiveAvailabilityTerminal {
    pub(crate) fn reason(&self) -> PassiveAvailabilityLoss {
        self.reason
    }
}

/// Passive observation globals belong to the same actual verified
/// host and publisher registration. The prepare hook observes terminal loss
/// on the existing owner turn, including before the first geometry request.
struct PassiveGlobals {
    server: Weak<Server<ProtocolState>>,
    state: Arc<PassiveHostAvailability>,
    publisher: DisplayConfigPublisherObservation,
    globals: [GlobalId; 4],
    prepare: (Weak<EventLoop>, u64),
    terminal: Rc<Signal<PassiveAvailabilityLoss>>,
}
impl Drop for PassiveGlobals {
    fn drop(&mut self) {
        self.state.retire();
        if let Some(ev) = self.prepare.0.upgrade() {
            ev.remove_prepare_hook(self.prepare.1);
        }
        if let Some(server) = self.server.upgrade() {
            for global in &self.globals {
                server
                    .handle()
                    .disable_global::<ProtocolState>(global.clone());
                server
                    .handle()
                    .remove_global::<ProtocolState>(global.clone());
            }
        }
    }
}

/// Held by the original verified supervisor lease, never by a child
/// request. Retiring the owner or this exact lease removes all its globals.
pub(crate) struct PassiveAvailabilityLease {
    owner: Weak<PassiveShellSession>,
    state: Arc<PassiveHostAvailability>,
    terminal: Rc<Signal<PassiveAvailabilityLoss>>,
}
impl PassiveAvailabilityLease {
    /// Startup progress for this child only. Do not infer presentation,
    /// completion of Shell startup or input rights from a mapped root.
    pub(crate) fn has_mapped_root(&self) -> bool {
        self.owner.upgrade().is_some_and(|owner| {
            owner.roots.borrow().iter().any(|root| {
                root.accepted.get()
                    && root
                        .manager
                        .upgrade()
                        .is_some_and(|manager| Arc::ptr_eq(manager.availability(), &self.state))
                    && root.current_for_admission()
            })
        })
    }

    pub(crate) fn on_terminal(
        &self,
        callback: impl Fn(PassiveAvailabilityTerminal) + 'static,
    ) -> Subscription {
        let state = Arc::downgrade(&self.state);
        self.terminal.connect(move |reason| {
            callback(PassiveAvailabilityTerminal {
                state: state.clone(),
                reason,
            })
        })
    }

    pub(crate) fn matches_terminal(&self, event: &PassiveAvailabilityTerminal) -> bool {
        self.state.retired()
            && self.state.terminal_loss() == Some(event.reason)
            && event.state.ptr_eq(&Arc::downgrade(&self.state))
    }
}
impl Drop for PassiveAvailabilityLease {
    fn drop(&mut self) {
        self.state.retire();
        if let Some(owner) = self.owner.upgrade() {
            // Voluntary drop, including normal reap or session inactivity,
            // never synthesizes a terminal loss notification.
            owner.retire_availability(&self.state, None);
        }
    }
}

/// Restrictive owner of the native non-login session. Installing the
/// context alone still does not register a global or start a host.
pub(crate) struct PassiveShellSession {
    registry: Weak<LayerRegistry>,
    gate: PrivilegeGate,
    session: Weak<SessionController>,
    dispatcher: SurfaceDispatcher,
    roots: RefCell<Vec<Rc<PassiveShellAssociation>>>,
    manager: RefCell<Option<Rc<ManagerBinding>>>,
    geometry_service: RefCell<Weak<DisplayConfigService>>,
    placement: RefCell<Option<Placement>>,
    geometry_binding: RefCell<Option<Rc<PublisherBinding>>>,
    geometry_prepare: RefCell<Option<(Weak<EventLoop>, u64)>>,
    availability: RefCell<Option<PassiveGlobals>>,
    observer: Cell<Option<SessionObserverId>>,
    stopped: Cell<bool>,
}

/// One prepared root on the original live supervisor, native output and
/// session scope. No child service or component operation follows from it.
pub(super) struct PassiveShellAssociation {
    owner: Weak<PassiveShellSession>,
    manager: Weak<ManagerBinding>,
    wire: RoleWire,
    lifecycle: u64,
    profile: SurfaceProfile,
    data_roles: RefCell<Vec<Rc<ShellDataRole>>>,
    resources: SurfaceResources,
    root: SurfaceId,
    root_resource: WlWeak<WlSurface>,
    output_resource: WlWeak<WlOutput>,
    output: OutputId,
    layer: RefCell<Weak<LayerSurface>>,
    layer_bound: Cell<bool>,
    applied_passive: Cell<Option<Commit>>,
    accepted: Cell<bool>,
    // Scoped children must not follow the same layer through a remap.
    accepted_window: RefCell<Weak<Window>>,
    retired: Cell<bool>,
    retirement_queued: Cell<bool>,
}

/// A data subscription is an independent resource lifetime tied to one exact
/// accepted root. Existing legacy roles use their typed wire for both the
/// root and its single observation; downstream readers retain only this
/// narrower owner, never an arbitrary surface placement capability.
pub(super) struct ShellDataRole {
    root: Weak<PassiveShellAssociation>,
    wire: RoleWire,
    retired: Cell<bool>,
    role_retired: Signal<()>,
}

impl ShellDataRole {
    fn new(root: &Rc<PassiveShellAssociation>, wire: RoleWire) -> Rc<Self> {
        Rc::new(Self {
            root: Rc::downgrade(root),
            wire,
            retired: Cell::new(false),
            role_retired: Signal::default(),
        })
    }

    fn scope(&self) -> DataScope {
        self.wire.data_scope()
    }

    fn matches(&self, id: &ObjectId, scope: DataScope) -> bool {
        !self.retired.get() && self.scope() == scope && self.wire.id() == *id
    }

    fn retire(&self) {
        if !self.retired.replace(true) {
            self.role_retired.emit(());
        }
    }

    fn current_root(
        &self,
        client: &Client,
        scope: DataScope,
    ) -> Option<Rc<PassiveShellAssociation>> {
        if self.retired.get() || self.scope() != scope || !self.wire.live(client) {
            return None;
        }
        let root = self.root.upgrade()?;
        if !root.accepted.get()
            || !root.current_for_admission()
            || !root
                .data_roles
                .borrow()
                .iter()
                .any(|role| std::ptr::eq(role.as_ref(), self))
        {
            return None;
        }
        Some(root)
    }
}

impl PassiveShellSession {
    fn install(
        registry: &Rc<LayerRegistry>,
        gate: PrivilegeGate,
        session: &Rc<SessionController>,
        dispatcher: SurfaceDispatcher,
    ) -> Rc<Self> {
        let owner = Rc::new(Self {
            registry: Rc::downgrade(registry),
            gate,
            session: Rc::downgrade(session),
            dispatcher,
            roots: Default::default(),
            manager: Default::default(),
            geometry_service: Default::default(),
            placement: Default::default(),
            geometry_binding: Default::default(),
            geometry_prepare: Default::default(),
            availability: Default::default(),
            observer: Default::default(),
            stopped: Cell::new(false),
        });
        registry.passive_shell.replace(Rc::downgrade(&owner));
        let observer: Rc<dyn SessionObserver> = owner.clone();
        owner.observer.set(Some(session.add_observer(&observer)));
        owner
    }

    /// Read the original native session owner for a supervisor's lifecycle
    /// observer. Unlike process admission this deliberately survives a locked
    /// or inactive seat; it observes no publisher, permission or new route.
    pub(crate) fn supervised_session(
        &self,
        connections: &SupervisedShellConnections<ProtocolState>,
    ) -> Option<Rc<SessionController>> {
        if self.stopped.get()
            || !self
                .registry
                .upgrade()
                .and_then(|registry| registry.passive_shell.borrow().upgrade())
                .is_some_and(|owner| std::ptr::eq(self, owner.as_ref()))
            || !connections.belongs_to(&self.gate)
        {
            return None;
        }
        self.session.upgrade()
    }

    /// Capture the actual registration at the accepted (already active)
    /// supervisor plan. Its registration-only lifetime survives temporary
    /// ordinary session inactivity but never substitutes another publisher.
    pub(crate) fn supervisor_registration(
        &self,
        connections: &SupervisedShellConnections<ProtocolState>,
    ) -> Option<(
        Rc<SessionController>,
        DisplayConfigPublisherObservation,
        Weak<DisplayConfigService>,
    )> {
        let session = self.supervised_session(connections)?;
        let service = self.geometry_service.borrow().upgrade()?;
        let publisher = service.publisher_observation(&session)?;
        Some((session, publisher, Rc::downgrade(&service)))
    }

    /// The unified supervisor needs this exact installed native owner and
    /// a current registration of its canonical DisplayConfig publisher.
    /// This is a precondition, not readiness or a client/role admission.
    pub(crate) fn has_supervisor(
        &self,
        connections: &SupervisedShellConnections<ProtocolState>,
    ) -> bool {
        !self.stopped.get()
            && self.session.strong_count() != 0
            && self
                .registry
                .upgrade()
                .and_then(|r| r.passive_shell.borrow().upgrade())
                .is_some_and(|owner| std::ptr::eq(self, owner.as_ref()))
            && connections.belongs_to(&self.gate)
            && self
                .geometry_service
                .borrow()
                .upgrade()
                .zip(self.session.upgrade())
                .is_some_and(|(service, session)| service.publisher_observation(&session).is_some())
    }

    /// Only the real native runtime registers this service with its existing
    /// bus and gives the exact owner weakly to the current Shell session.
    pub(crate) fn attach_geometry_service(&self, service: &Rc<DisplayConfigService>) {
        if !self.stopped.get() && self.geometry_service.borrow().strong_count() == 0 {
            self.geometry_service.replace(Rc::downgrade(service));
        }
    }

    /// Exact original attached source identity for an inactive Shell
    /// plan, not a publisher or role admission.
    pub(crate) fn pending_geometry_source_matches(
        &self,
        source: &Rc<DisplayConfigService>,
    ) -> bool {
        !self.stopped.get()
            && self
                .geometry_service
                .borrow()
                .ptr_eq(&Rc::downgrade(source))
    }

    /// Called only by the already verified Unified child lease. All fallible
    /// checks run before registering either passive interface. The original
    /// active owner, exact host, and actual publisher must all agree.
    pub(crate) fn register_passive_availability(
        self: &Rc<Self>,
        server: &Rc<Server<ProtocolState>>,
        connections: &SupervisedShellConnections<ProtocolState>,
        host: UnifiedHostObservation,
    ) -> io::Result<PassiveAvailabilityLease> {
        if self.availability.borrow().is_some() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        if !self.has_supervisor(connections) || !host.belongs_to(&self.gate) {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let registry = self.registry.upgrade().ok_or(io::ErrorKind::NotConnected)?;
        if !registry
            .server
            .upgrade()
            .is_some_and(|source| Rc::ptr_eq(&source, server))
            || !server.with_state(|state| {
                state
                    .passive_shell_owner()
                    .is_some_and(|owner| Rc::ptr_eq(&owner, self))
            })?
        {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let session = self.session.upgrade().ok_or(io::ErrorKind::NotConnected)?;
        let publisher = self
            .geometry_service
            .borrow()
            .upgrade()
            .and_then(|service| service.publisher_observation(&session))
            .ok_or(io::ErrorKind::NotConnected)?;
        let windows = registry
            .manager
            .upgrade()
            .ok_or(io::ErrorKind::NotConnected)?;
        let ev = windows.event_loop();
        if !session.allows_supervised_shell()
            || !publisher.registration_live()
            || !host.is_current()
        {
            return Err(io::ErrorKind::NotConnected.into());
        }

        let state = Arc::new(PassiveHostAvailability::new(host));
        // These creates are infallible on this owner turn. Only the exact
        // original host can see them; binds additionally require this
        // registration to have been installed in the same session owner.
        let globals = [
            server.handle().create_global::<ProtocolState, LawnShellRoleManagerV1, _>(
                1,
                unified_shell_role::GlobalData(state.clone()),
            ),
            server.handle().create_global::<ProtocolState,
                shell_geometry_observer::protocol::lawn_shell_geometry_observer_v1::LawnShellGeometryObserverV1,
                _>(1, shell_geometry_observer::GlobalData(state.clone())),
            server.handle().create_global::<ProtocolState, LawnShellDockTaskFactoryV1, _>(
                unified_shell_role::DOCK_ROSTER_VERSION,
                unified_shell_role::GlobalData(state.clone()),
            ),
            server.handle().create_global::<ProtocolState, LawnShellPanelObservationFactoryV1, _>(
                unified_shell_role::OPTIONAL_PANEL_OBSERVATION_VERSION,
                unified_shell_role::GlobalData(state.clone()),
            ),
        ];
        let weak = Rc::downgrade(self);
        let observed = Arc::downgrade(&state);
        let hook = ev.add_prepare_hook(move |_| {
            if let (Some(owner), Some(state)) = (weak.upgrade(), observed.upgrade())
                && !owner.availability_current(&state)
            {
                // Use the first irreversible disposition recorded on
                // this exact registration, never a second native sample.
                owner.retire_availability(&state, state.terminal_loss());
            }
        });
        let terminal = Rc::new(Signal::default());
        self.availability.replace(Some(PassiveGlobals {
            server: Rc::downgrade(server),
            state: state.clone(),
            publisher,
            globals,
            prepare: (Rc::downgrade(&ev), hook),
            terminal: terminal.clone(),
        }));
        Ok(PassiveAvailabilityLease {
            owner: Rc::downgrade(self),
            state,
            terminal,
        })
    }

    fn availability_current(&self, state: &Arc<PassiveHostAvailability>) -> bool {
        let registration = self.availability.borrow();
        let Some(registration) = registration
            .as_ref()
            .filter(|r| Arc::ptr_eq(&r.state, state))
        else {
            return false;
        };
        let original_current = !self.stopped.get()
            && self.session.strong_count() != 0
            && self
                .registry
                .upgrade()
                .and_then(|registry| registry.passive_shell.borrow().upgrade())
                .is_some_and(|owner| std::ptr::eq(self, owner.as_ref()))
            && registration.publisher.registration_live();
        // Transient inactivity is not a publisher-registration loss. The
        // state records any first actual unavailability without a second
        // host sample which might lose the terminal notification.
        state.current_with_original(original_current)
    }

    fn retire_availability(
        &self,
        state: &Arc<PassiveHostAvailability>,
        loss: Option<PassiveAvailabilityLoss>,
    ) {
        if !self
            .availability
            .borrow()
            .as_ref()
            .is_some_and(|r| Arc::ptr_eq(&r.state, state))
        {
            return;
        }
        let registration = self.availability.take();
        // Only a genuine prepare-turn loss gets a notification; never
        // ordinary lease drop, inactive-session withdrawal or shutdown.
        let notification = registration.as_ref().and_then(|registration| {
            loss.zip(registration.prepare.0.upgrade())
                .map(|(reason, ev)| (reason, ev, registration.terminal.clone()))
        });
        state.retire();
        self.retire_stale();
        self.clear_geometry_scope();
        drop(registration);
        // Defer outside registration/owner borrows and after all availability
        // has been revoked. The supervisor rechecks the event's exact lease.
        if let Some((reason, ev, terminal)) = notification {
            ev.post(move |_| terminal.emit(reason));
        }
    }

    // A changed settled-geometry revision is not a changed role scope.
    // Withdraw the single observation; the selected native outputs and
    // independently live publisher registration remain pinned.
    fn withdraw_geometry(&self, notify: bool) {
        let binding = self.geometry_binding.take();
        if notify
            && let Some(binding) = binding
            && let Some(client) = binding.withdraw()
            && let Some(server) = self
                .registry
                .upgrade()
                .and_then(|registry| registry.server.upgrade())
        {
            let _ = server.flush_client(&client);
        }
    }

    fn clear_geometry_scope(&self) {
        // Make all role-operation checks fail before notifying the peer.
        self.placement.take();
        self.withdraw_geometry(true);
        if let Some((ev, id)) = self.geometry_prepare.take()
            && let Some(ev) = ev.upgrade()
        {
            ev.remove_prepare_hook(id);
        }
    }

    fn refresh_geometry(&self, check: fn(&PublisherBinding, &Placement) -> bool) {
        let registered = self
            .placement
            .borrow()
            .as_ref()
            .is_some_and(|placement| placement.registration.registration_live());
        if !registered {
            self.clear_geometry_scope();
            return;
        }
        let binding = self.geometry_binding.borrow().clone();
        let valid = self.placement.borrow().as_ref().is_some_and(|placement| {
            binding
                .as_ref()
                .is_some_and(|binding| check(binding, placement))
        });
        if !valid {
            self.withdraw_geometry(true);
        }
    }

    fn observe_geometry(
        self: &Rc<Self>,
        client: &Client,
        manager: &LawnShellRoleManagerV1,
        resource: &Publisher,
    ) -> Option<()> {
        self.retire_stale();
        self.refresh_geometry(PublisherBinding::current);
        if self.geometry_binding.borrow().is_some() || self.stopped.get() {
            return None;
        }
        let session = self.session.upgrade()?;
        if !session.allows_supervised_shell()
            || !resource
                .client()
                .is_some_and(|actual| actual.id() == client.id())
        {
            return None;
        }
        let epoch = session.last_lifecycle_transition();
        let manager = self.manager_for(client, manager, epoch)?;
        let service = self.geometry_service.borrow().upgrade()?;
        let source = service.publisher_observation(&session)?;
        let snapshot = service.geometry_snapshot().ok()?;
        let rows = snapshot.ready?;
        if rows.instance != source.instance() || rows.seat != source.seat() {
            return None;
        }
        let registry = self.registry.upgrade()?;
        let windows = registry.manager.upgrade()?;
        let existing_selected = self
            .placement
            .borrow()
            .as_ref()
            .filter(|placement| placement.matches(&manager, epoch))
            .map(|placement| placement.targets.selected);
        let targets = Targets::select(&rows, existing_selected, windows.output_for_new_window())?;
        let placement = Placement {
            manager: Rc::downgrade(&manager),
            epoch,
            targets,
            registration: source.clone(),
        };
        let binding = Rc::new(PublisherBinding::new(
            resource,
            &manager,
            epoch,
            source,
            &service,
            snapshot.revision,
            targets,
        ));
        if !binding.current(&placement) {
            return None;
        }
        self.placement.replace(Some(placement));
        self.geometry_binding.replace(Some(binding.clone()));
        // Use the existing event-loop prepare turn. The actual publisher-loss
        // watcher wakes that loop once; no polling timer or extra bus call.
        if self.geometry_prepare.borrow().is_none() {
            let ev = windows.event_loop();
            let weak = Rc::downgrade(self);
            let hook = ev.add_prepare_hook(move |_| {
                if let Some(owner) = weak.upgrade() {
                    owner.refresh_geometry(PublisherBinding::retained);
                    owner.retire_stale();
                }
            });
            self.geometry_prepare
                .replace(Some((Rc::downgrade(ev), hook)));
        }
        binding.publish();
        Some(())
    }

    /// A selection observation does not admit a role. Continue to enforce
    /// the native exact owner and root checks, additionally requiring its
    /// original selected output to remain an actual current applied output.
    fn placement_allows(
        &self,
        manager: &Rc<ManagerBinding>,
        epoch: u64,
        target: PlacementTarget,
        output: OutputId,
    ) -> bool {
        let Some(registry) = self.registry.upgrade() else {
            return false;
        };
        let Some(display) = registry
            .manager
            .upgrade()
            .and_then(|manager| manager.display_manager())
        else {
            return false;
        };
        self.placement.borrow().as_ref().is_some_and(|placement| {
            placement.matches(manager, epoch)
                && placement.targets.output(target) == output
                && display.read_applied_geometry(|_, _, _, _, logicals| {
                    if target == PlacementTarget::Primary
                        && logicals.iter().filter(|logical| logical.primary).count() != 1
                    {
                        return false;
                    }
                    let mut eligible = logicals.iter().filter(|logical| {
                        (target != PlacementTarget::Primary || logical.primary)
                            && registry
                                .outputs
                                .unique_active_output_id(&logical.wayland_name)
                                == Some(output)
                    });
                    eligible.next().is_some() && eligible.next().is_none()
                }) == Some(true)
        })
    }

    fn root(&self, id: SurfaceId) -> Option<Rc<PassiveShellAssociation>> {
        self.roots
            .borrow()
            .iter()
            .find(|role| role.root == id)
            .cloned()
    }

    fn manager_scope(&self, manager: &ManagerBinding) -> HostScope {
        if self.stopped.get()
            || !self.availability_current(manager.availability())
            || !manager.live()
        {
            return HostScope::Retired;
        }
        let Some(session) = self.session.upgrade() else {
            return HostScope::Retired;
        };
        if session.allows_supervised_shell() {
            HostScope::Current(session.last_lifecycle_transition())
        } else {
            HostScope::Inactive
        }
    }

    fn refresh_manager(&self) {
        let manager = self.manager.borrow().clone();
        if let Some(manager) = manager {
            let scope = self.manager_scope(&manager);
            let retained = match scope {
                HostScope::Current(epoch) => self
                    .placement
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| p.matches(&manager, epoch)),
                _ => false,
            };
            if !retained {
                self.clear_geometry_scope();
            }
            manager.publish(scope);
        }
    }

    fn bind_manager(
        &self,
        client: &Client,
        resource: &LawnShellRoleManagerV1,
        availability: &Arc<PassiveHostAvailability>,
    ) -> bool {
        if self.stopped.get()
            || !self.availability_current(availability)
            || !availability.matches(client)
        {
            return false;
        }
        self.retire_stale();
        // Do not let a duplicate manager on the same supervisor revive
        // retired scopes, or replace a still-owned root.
        if self
            .manager
            .borrow()
            .as_ref()
            .is_some_and(|m| m.host_live())
            || !self.roots.borrow().is_empty()
        {
            return false;
        }
        let manager = Rc::new(ManagerBinding::new(resource, availability.clone()));
        let scope = self.manager_scope(&manager);
        if scope == HostScope::Retired {
            return false;
        }
        self.manager.replace(Some(manager.clone()));
        manager.publish(scope);
        true
    }

    fn manager_for(
        &self,
        client: &Client,
        resource: &LawnShellRoleManagerV1,
        epoch: u64,
    ) -> Option<Rc<ManagerBinding>> {
        self.manager
            .borrow()
            .as_ref()
            .filter(|manager| {
                manager.id() == resource.id()
                    && self.availability_current(manager.availability())
                    && manager.current(client, epoch)
            })
            .cloned()
    }

    fn retire_manager(&self, id: &ObjectId) {
        let manager = self
            .manager
            .borrow()
            .clone()
            .filter(|manager| manager.id() == *id);
        if let Some(manager) = manager {
            // A destroyed manager is terminal even if its verified process
            // remains alive. Preserve the tombstone until supervisor loss.
            manager.mark_destroyed();
            self.retire_stale();
        }
    }

    fn retire_role(&self, id: &ObjectId, scope: DataScope) {
        let role = self
            .roots
            .borrow()
            .iter()
            .find(|root| {
                root.data_roles
                    .borrow()
                    .iter()
                    .any(|role| role.matches(id, scope))
            })
            .cloned();
        if let Some(role) = role {
            role.retire();
        }
    }

    fn take_stale(&self) -> Vec<Rc<PassiveShellAssociation>> {
        let stale: Vec<_> = self
            .roots
            .borrow()
            .iter()
            .filter(|role| {
                (!role.host_current() || (role.accepted.get() && !role.mapped_current()))
                    && !role.retirement_queued.replace(true)
            })
            .cloned()
            .collect();
        // Mark all stale before closing any root can call back into WM.
        for role in &stale {
            role.mark_retired();
        }
        stale
    }

    fn retire_stale_in(&self, tree: &mut SurfaceHierarchy) {
        for role in self.take_stale() {
            tree.retire_passive_shell_root(role.root);
        }
        self.refresh_manager();
    }

    fn retire_stale(&self) {
        let stale = self.take_stale();
        if !stale.is_empty() {
            self.dispatcher.mutate_when_idle(move |tree| {
                for role in stale {
                    tree.retire_passive_shell_root(role.root);
                }
            });
        }
        self.refresh_manager();
    }

    pub(crate) fn shutdown(&self) {
        if self.stopped.replace(true) {
            return;
        }
        let availability = self.availability.borrow().as_ref().map(|r| r.state.clone());
        if let Some(state) = availability {
            self.retire_availability(&state, None);
        }
        if let Some((session, observer)) = self.session.upgrade().zip(self.observer.take()) {
            session.remove_observer(observer);
        }
        self.retire_stale();
        self.clear_geometry_scope();
        self.geometry_service.take();
    }
}

impl Drop for PassiveShellSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl SessionObserver for PassiveShellSession {
    fn on_session_state_changed(&self, _: SessionState) {
        self.retire_stale();
    }
    fn on_session_sleeping_changed(&self, _: bool) {
        self.retire_stale();
    }
    fn on_session_seat_active_changed(&self, _: bool) {
        self.retire_stale();
    }
    fn on_session_outputs_changed(&self) {
        self.retire_stale();
    }
}

impl PassiveShellAssociation {
    /// Typed role-resource withdrawal uses the same terminal owner.
    /// No prepared object can outlive its original root or be reused.
    pub(super) fn retire(self: &Rc<Self>) {
        self.mark_retired();
        if self.retirement_queued.replace(true) {
            return;
        }
        if let Some(owner) = self.owner.upgrade() {
            let role = self.clone();
            owner.dispatcher.mutate_when_idle(move |tree| {
                tree.retire_passive_shell_root(role.root);
            });
        }
    }
}

impl ShellDataRole {
    pub(super) fn on_role_retired(&self, callback: impl Fn(()) + 'static) -> Subscription {
        self.role_retired.connect(callback)
    }

    pub(super) fn panel_appearance_geometry(&self) -> Option<LayerGeometryObservation> {
        if self.retired.get() {
            return None;
        }
        Some(LayerGeometryObservation(
            self.root.upgrade()?.owner.upgrade()?.registry.clone(),
        ))
    }

    /// The original accepted Panel window, supervisor, native root/output and
    /// session must still match. Never select a role by client identity alone.
    pub(super) fn panel_appearance_context(
        &self,
        client: &Client,
        session: &Rc<SessionController>,
    ) -> Option<(OutputId, Rc<WindowManager>)> {
        let root = self.current_root(client, DataScope::PanelObservations)?;
        let owner = root.owner.upgrade()?;
        if !Rc::ptr_eq(&owner.session.upgrade()?, session) {
            return None;
        }
        let registry = owner.registry.upgrade()?;
        let layer = root.layer.borrow().upgrade()?;
        let window = layer.current_mapped_window(root.root)?;
        let spec = layer.spec.get();
        if !Rc::ptr_eq(&window, &root.accepted_window.borrow().upgrade()?)
            || spec.zone != 0
            || spec.exclusive_keyboard
            || spec.anchors != 13
        {
            return None;
        }
        Some((root.output, registry.manager.upgrade()?))
    }

    /// Dock metadata uses the same accepted mapping and actual WM/session
    /// owner as the canonical list runtime. It is not a task or capture grant.
    pub(super) fn dock_inventory_current(
        &self,
        client: &Client,
        session: &Rc<SessionController>,
        windows: &Rc<WindowManager>,
    ) -> bool {
        let Some(root) = self.current_root(client, DataScope::DockInventory) else {
            return false;
        };
        let Some(owner) = root.owner.upgrade() else {
            return false;
        };
        if !owner
            .session
            .upgrade()
            .is_some_and(|actual| Rc::ptr_eq(&actual, session))
            || !owner
                .registry
                .upgrade()
                .and_then(|registry| registry.manager.upgrade())
                .is_some_and(|actual| Rc::ptr_eq(&actual, windows))
        {
            return false;
        }
        let Some(layer) = root.layer.borrow().upgrade() else {
            return false;
        };
        let spec = layer.spec.get();
        layer
            .current_mapped_window(root.root)
            .zip(root.accepted_window.borrow().upgrade())
            .is_some_and(|(mapped, accepted)| Rc::ptr_eq(&mapped, &accepted))
            && spec.zone == 0
            && !spec.exclusive_keyboard
            && matches!(spec.anchors, 14 | 2 | 7 | 4 | 11 | 8)
    }
}

impl PassiveShellAssociation {
    fn host_current(&self) -> bool {
        if self.retired.get() {
            return false;
        }
        let Some(owner) = self.owner.upgrade().filter(|owner| !owner.stopped.get()) else {
            return false;
        };
        let Some(session) = owner.session.upgrade() else {
            return false;
        };
        if !session.allows_supervised_shell()
            || session.last_lifecycle_transition() != self.lifecycle
        {
            return false;
        }
        let Some(manager) = self.manager.upgrade().filter(|manager| {
            owner
                .manager
                .borrow()
                .as_ref()
                .is_some_and(|current| Rc::ptr_eq(current, manager))
        }) else {
            return false;
        };
        if !owner.availability_current(manager.availability()) {
            return false;
        }
        let (Ok(root), Ok(output), Some(registry)) = (
            self.root_resource.upgrade(),
            self.output_resource.upgrade(),
            owner.registry.upgrade(),
        ) else {
            return false;
        };
        let Some(client) = root.client() else {
            return false;
        };
        self.resources.surface_from_resource(&root) == Some(self.root)
            && manager.current(&client, self.lifecycle)
            && owner.placement_allows(
                &manager,
                self.lifecycle,
                self.profile.placement(),
                self.output,
            )
            && self.wire.live(&client)
            && output.client().is_some_and(|c| c.id() == client.id())
            && registry.outputs.active_id_from_resource(&output) == Some(self.output)
    }

    fn permits_layer(&self, output: Option<&WlOutput>, band: LayerBand) -> bool {
        self.host_current()
            && !self.layer_bound.get()
            && band == LayerBand::Top
            && self
                .output_resource
                .upgrade()
                .ok()
                .as_ref()
                .zip(output)
                .is_some_and(|(expected, actual)| expected.id() == actual.id())
    }

    fn bind_layer(&self, layer: &Rc<LayerSurface>) {
        self.layer_bound.set(true);
        self.layer.replace(Rc::downgrade(layer));
    }

    fn mapped_current(&self) -> bool {
        self.layer
            .borrow()
            .upgrade()
            .and_then(|layer| layer.current_mapped_window(self.root))
            .is_some_and(|mapped| {
                !self.accepted.get()
                    || self
                        .accepted_window
                        .borrow()
                        .upgrade()
                        .is_some_and(|accepted| Rc::ptr_eq(&mapped, &accepted))
            })
    }

    /// Only the existing applied-CU continuation can write this witness.
    /// Later reflow can settle the native mapping without another CU. Any
    /// newer applied commit replaces the witness; a failed CU retires the
    /// root instead, and receiving/capturing a request cannot mint one.
    fn remember_applied_commit(&self, commit: Commit) {
        self.applied_passive.set(
            (!self.accepted.get() && commit.mapped && self.permits_commit(commit))
                .then_some(commit),
        );
    }

    /// Consume the retained applied witness only when this exact native
    /// layer really maps. A reflow alone cannot establish applied content.
    fn accept_applied_mapping(&self, layer: &LayerSurface, tree: &SurfaceHierarchy) {
        let Some(commit) = self.applied_passive.get() else {
            return;
        };
        if self.accepted.get()
            || !commit.mapped
            || !self.permits_commit(commit)
            || self
                .layer
                .borrow()
                .upgrade()
                .is_none_or(|current| !std::ptr::eq(current.as_ref(), layer))
            || layer.committed_generation.get() != commit.generation
            || layer.spec.get() != commit.spec
            || !self.mapped_current()
            || !tree.shell_bootstrap_facts(self.root).is_some_and(|facts| {
                facts.isolated_tree
                    && facts.has_contents
                    && facts.committed_input_empty == Some(true)
            })
        {
            return;
        }
        let Some(window) = layer.current_mapped_window(self.root) else {
            return;
        };
        self.accepted_window.replace(Rc::downgrade(&window));
        self.applied_passive.take();
        self.accepted.set(true);
        self.wire.accepted();
        // Association acceptance does not itself construct a child, change
        // input policy or enable a reservation.
    }

    fn permits_commit(&self, commit: Commit) -> bool {
        self.current_for_admission() && self.profile.permits_passive_commit(commit)
    }
}

impl PassiveShellRootOwner for PassiveShellAssociation {
    fn current_for_admission(&self) -> bool {
        self.host_current()
            && self.layer.borrow().upgrade().is_some_and(|layer| {
                !layer.closed.get()
                    && layer.is_root(self.root)
                    && layer.band == LayerBand::Top
                    && !layer.follows_primary
                    && layer.output_id.get() == Some(self.output)
                    && layer
                        .resource
                        .upgrade()
                        .ok()
                        .and_then(|r| r.client())
                        .zip(self.root_resource.upgrade().ok().and_then(|r| r.client()))
                        .is_some_and(|(layer, root)| layer.id() == root.id())
                    && (!self.accepted.get() || self.mapped_current())
            })
    }

    fn mark_retired(&self) {
        self.applied_passive.take();
        if !self.retired.replace(true) {
            // Retire the independent observations before root destruction
            // or any reentrant data-service callback.
            let roles = self.data_roles.borrow().clone();
            for role in roles {
                role.retire();
            }
            self.wire.revoked();
        }
    }

    fn root_destroyed(&self) {
        if let Ok(resource) = self.root_resource.upgrade() {
            self.resources.retire_prepared_root(self.root, &resource);
        }
        if let Some(owner) = self.owner.upgrade() {
            owner
                .roots
                .borrow_mut()
                .retain(|role| role.root != self.root);
        }
    }

    fn close_layer(&self, tree: &mut SurfaceHierarchy) {
        let layer = self.layer.borrow().upgrade();
        if let Some(layer) = layer {
            layer.close(tree);
        }
    }
}

pub(super) struct LayerRegistry {
    manager: Weak<WindowManager>,
    server: Weak<Server<ProtocolState>>,
    outputs: OutputRegistry,
    output_subscription: RefCell<Option<lawn_toolkit::base::signal::Subscription>>,
    entries: RefCell<Vec<Weak<LayerSurface>>>,
    observer: Cell<Option<ManagerObserverId>>,
    reflowing: Cell<bool>,
    keyboard_owner: Cell<Option<u64>>,
    placement_gate: RefCell<Option<PrivilegeGate>>,
    passive_shell: RefCell<Weak<PassiveShellSession>>,
    dock_reflow: RefCell<lawn_toolkit::base::signal::Subscription>,
    dock_reflow_pending: Cell<bool>,
    settlement: RefCell<Option<LayerSettlement>>,
    geometry_views: RefCell<Option<Rc<OutputViewsObserver>>>,
    view_basis_disagreed: Cell<bool>,
    #[cfg(test)]
    geometry_samples: Cell<usize>,
    geometry_invalidated: Signal<()>,
    geometry_sources: RefCell<Vec<Subscription>>,
}

struct ReflowGuard<'a>(&'a Cell<bool>);
impl Drop for ReflowGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}
impl LayerRegistry {
    fn new(
        server: &Rc<Server<ProtocolState>>,
        manager: &Rc<WindowManager>,
        outputs: OutputRegistry,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            manager: Rc::downgrade(manager),
            server: Rc::downgrade(server),
            outputs,
            output_subscription: RefCell::new(None),
            entries: Default::default(),
            observer: Cell::new(None),
            reflowing: Cell::new(false),
            keyboard_owner: Cell::new(None),
            placement_gate: RefCell::new(None),
            passive_shell: RefCell::default(),
            dock_reflow: RefCell::default(),
            dock_reflow_pending: Cell::new(false),
            settlement: RefCell::default(),
            geometry_views: RefCell::default(),
            view_basis_disagreed: Cell::new(false),
            #[cfg(test)]
            geometry_samples: Cell::new(0),
            geometry_invalidated: Signal::default(),
            geometry_sources: RefCell::default(),
        });
        let erased: Rc<dyn WindowManagerObserver> = this.clone();
        this.observer.set(Some(manager.add_observer(&erased)));
        let weak = Rc::downgrade(&this);
        let output_geometry = this.outputs.on_geometry_changed(move |_| {
            if let Some(registry) = weak.upgrade() {
                registry.geometry_invalidated.emit(());
            }
        });
        let weak = Rc::downgrade(&this);
        let wm_geometry = manager.on_layer_geometry_changed(move |_| {
            if let Some(registry) = weak.upgrade() {
                registry.geometry_invalidated.emit(());
            }
        });
        this.geometry_sources
            .replace(vec![output_geometry, wm_geometry]);
        let weak = Rc::downgrade(&this);
        let dispatcher = manager.surface_dispatcher();
        this.output_subscription
            .replace(Some(this.outputs.on_removed(move |_| {
                let weak = weak.clone();
                dispatcher.mutate_when_idle(move |t| {
                    if let Some(registry) = weak.upgrade() {
                        registry.reflow(t);
                    }
                });
            })));
        let weak = Rc::downgrade(&this);
        let dispatcher = manager.surface_dispatcher();
        this.dock_reflow
            .replace(
                manager
                    .dock_layout()
                    .native_work_area_changed
                    .connect(move |_| {
                        let Some(registry) = weak.upgrade() else {
                            return;
                        };
                        if registry.dock_reflow_pending.replace(true) {
                            return;
                        }
                        registry.geometry_invalidated.emit(());
                        let weak = weak.clone();
                        dispatcher.mutate_when_idle(move |t| {
                            if let Some(registry) = weak.upgrade() {
                                registry.dock_reflow_pending.set(false);
                                registry.reflow(t);
                            }
                        });
                    }),
            );
        this
    }

    fn observe_geometry_views(self: &Rc<Self>, dispatcher: &SurfaceDispatcher) {
        // DisplayManager can publish while the tree is borrowed, before the
        // actual view/registry source converges. Observe the existing output
        // view transaction and reflow only when a coherent basis still needs
        // an installation; not on every display revision or nested callback.
        let weak = Rc::downgrade(self);
        let source_dispatcher = dispatcher.clone();
        let view_observer: Rc<OutputViewsObserver> = Rc::new(move |t| {
            let Some(registry) = weak.upgrade() else {
                return;
            };
            let Some(manager) = registry.manager.upgrade() else {
                registry.geometry_invalidated.emit(());
                return;
            };
            let basis = registry.geometry_basis(&manager, t);
            // The actual source views are keyed by logical identity in the
            // proof. A traversal-only reorder must not invalidate geometry.
            let differs = !registry.same_settlement_basis(basis.as_ref());
            // A transient view-only mismatch does not necessarily retire
            // the actual layer receipt. Remember that observed disagreement:
            // returning to exactly the retained basis is also an availability
            // transition, even when no new aggregate install is necessary.
            let was_disagreed = registry.view_basis_disagreed.replace(differs);
            if differs || was_disagreed {
                registry.geometry_invalidated.emit(());
            }
            if !registry.reflowing.get()
                && !registry.dock_reflow_pending.get()
                && basis
                    .as_ref()
                    .is_some_and(|basis| !registry.matches_settlement(&manager, basis))
            {
                registry.reflow_geometry_when_idle(&source_dispatcher);
            }
        });
        let register = view_observer.clone();
        self.geometry_views.replace(Some(view_observer));
        // Registration may drain deferred source edits. The registry and
        // global are installed and the server's mutable borrow is over.
        dispatcher.mutate_when_idle(move |t| t.observe_output_view_knowledge(&register));
    }

    /// Exact current view and active registry rows must agree before a
    /// layer aggregate can be attributed to the current placement inputs.
    /// This is the native observation; a retained global in an empty
    /// recovery layout, or a headless layout without matching publication,
    /// doesn't prove even an empty settled output set.
    fn layer_basis_from_rows(
        &self,
        manager: &WindowManager,
        t: &SurfaceHierarchy,
        display: &Rc<DisplayManager>,
        logicals: &[LogicalDisplay],
    ) -> Option<LayerLayoutBasis> {
        if !t.have_output_views()
            || t.output_views().len() != logicals.len()
            || self.outputs.active_output_count() != logicals.len()
        {
            return None;
        }
        let mut inputs = Vec::with_capacity(logicals.len());
        for logical in logicals {
            let mut views = t
                .output_views()
                .iter()
                .filter(|v| v.id == logical.id.value());
            let view = views.next()?;
            if views.next().is_some()
                || view.wayland_name != logical.wayland_name
                || view.bounds != logical.bounds
                || view.scale != logical.scale
            {
                return None;
            }
            let (output, metrics) = self.outputs.unique_active_output(&logical.wayland_name)?;
            let transform = match logical.rotation {
                DisplayRotation::Normal => OutputTransform::Normal,
                DisplayRotation::Rotate90 => OutputTransform::Rotate90,
                DisplayRotation::Rotate180 => OutputTransform::Rotate180,
                DisplayRotation::Rotate270 => OutputTransform::Rotate270,
                DisplayRotation::Unknown(_) => return None,
            };
            if metrics.display_id != logical.destinations.first()?.value()
                || metrics.logical_bounds() != logical.bounds
                || metrics.scale != logical.scale
                || metrics.transform != transform
            {
                return None;
            }
            inputs.push(LayerLayoutInput {
                name: logical.wayland_name.clone(),
                output,
                bounds: logical.bounds,
                primary: logical.primary,
                base: manager.layer_base_work_area_for_logical(logical),
            });
        }
        inputs.sort_by(|a, b| a.name.cmp(&b.name));
        Some(LayerLayoutBasis {
            display: Rc::downgrade(display),
            inputs,
        })
    }

    fn geometry_basis(
        &self,
        manager: &WindowManager,
        t: &SurfaceHierarchy,
    ) -> Option<LayerLayoutBasis> {
        let display = manager.display_manager()?;
        display.read_applied_geometry(|_, _, _, _, logicals| {
            self.layer_basis_from_rows(manager, t, &display, logicals)
        })?
    }

    /// Build projection rows only for an observation, never on the layer's
    /// ordinary reflow path. Base work_area remains untouched in DisplayManager.
    fn geometry_snapshot(
        &self,
        manager: &WindowManager,
        t: &SurfaceHierarchy,
    ) -> Option<(LayerLayoutBasis, SettledRestingGeometry)> {
        let display = manager.display_manager()?;
        display.read_applied_geometry(
            |instance, seat, topology_generation, applied_revision, logicals| {
                let basis = self.layer_basis_from_rows(manager, t, &display, logicals)?;
                let mut outputs = Vec::with_capacity(logicals.len());
                for logical in logicals {
                    let output = basis
                        .inputs
                        .iter()
                        .find(|i| i.name == logical.wayland_name)?
                        .output;
                    let mut logical = logical.clone();
                    logical.work_area = manager.resting_work_area_for_logical(&logical);
                    outputs.push(SettledRestingOutput { output, logical });
                }
                outputs.sort_by(|a, b| a.logical.wayland_name.cmp(&b.logical.wayland_name));
                Some((
                    basis,
                    SettledRestingGeometry {
                        instance: instance.into(),
                        seat: seat.into(),
                        topology_generation,
                        applied_revision,
                        outputs,
                    },
                ))
            },
        )?
    }

    fn matches_settlement(&self, manager: &WindowManager, basis: &LayerLayoutBasis) -> bool {
        self.settlement.borrow().as_ref().is_some_and(|settled| {
            manager.layer_zone_install_id() == Some(settled.install) && settled.basis.same(basis)
        })
    }
    fn same_settlement_basis(&self, proposed: Option<&LayerLayoutBasis>) -> bool {
        match (self.settlement.borrow().as_ref(), proposed) {
            (Some(old), Some(new)) => old.basis.same(new),
            (None, None) => true,
            _ => false,
        }
    }

    fn needs_geometry_reflow(&self, t: &SurfaceHierarchy) -> bool {
        if self.reflowing.get() || self.dock_reflow_pending.get() {
            return false;
        }
        self.manager.upgrade().is_some_and(|manager| {
            self.geometry_basis(&manager, t)
                .is_some_and(|basis| !self.matches_settlement(&manager, &basis))
        })
    }

    fn reflow_geometry_when_idle(self: &Rc<Self>, dispatcher: &SurfaceDispatcher) {
        let weak = Rc::downgrade(self);
        dispatcher.mutate_when_idle(move |t| {
            if let Some(registry) = weak.upgrade()
                && registry.needs_geometry_reflow(t)
            {
                registry.reflow(t);
            }
        });
    }

    fn sample_geometry(&self, expected: Option<&Rc<DisplayManager>>) -> LayerGeometrySample {
        #[cfg(test)]
        self.geometry_samples.set(self.geometry_samples.get() + 1);
        use LayerGeometrySample::{Busy, Ready, Unavailable};
        let Some(manager) = self.manager.upgrade() else {
            return Unavailable;
        };
        let Some(display) = manager.display_manager() else {
            return Unavailable;
        };
        if expected.is_some_and(|expected| !Rc::ptr_eq(expected, &display)) {
            return Unavailable;
        }
        let dispatcher = manager.surface_dispatcher();
        if self.reflowing.get()
            || self.dock_reflow_pending.get()
            || display.is_publishing()
            || !dispatcher.observation_idle()
        {
            return Busy;
        }
        let Some(install) = manager.layer_zone_install_id() else {
            return Unavailable;
        };
        // A pure observation must not drain deferred edits, change fences or
        // wake the loop. With the owner tree exclusively observed and no
        // callbacks in this projection, the snapshot cannot run nested work.
        let Some(snapshot) = dispatcher.try_observe(|t| self.geometry_snapshot(&manager, t)) else {
            return Busy;
        };
        let Some((basis, snapshot)) = snapshot else {
            return Unavailable;
        };
        if manager.layer_zone_install_id() != Some(install)
            || !self.matches_settlement(&manager, &basis)
            || !basis.display.ptr_eq(&Rc::downgrade(&display))
            || manager
                .display_manager()
                .is_none_or(|current| !Rc::ptr_eq(&current, &display))
            || display.read_applied_geometry(|instance, seat, generation, revision, _| {
                instance == snapshot.instance
                    && seat == snapshot.seat
                    && generation == snapshot.topology_generation
                    && revision == snapshot.applied_revision
            }) != Some(true)
        {
            return Unavailable;
        }
        Ready(snapshot)
    }
    fn entries(&self) -> Vec<Rc<LayerSurface>> {
        let mut entries = self.entries.borrow_mut();
        entries.retain(|w| w.strong_count() != 0);
        entries
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|s| !s.closed.get())
            .collect()
    }
    fn reflow(&self, t: &mut SurfaceHierarchy) {
        if self.reflowing.replace(true) {
            return;
        }
        let _guard = ReflowGuard(&self.reflowing);
        let passive_shell = self.passive_shell.borrow().upgrade();
        if let Some(passive_shell) = passive_shell {
            passive_shell.retire_stale_in(t);
        }
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let basis = self.geometry_basis(&manager, t);
        let previously_proven = basis
            .as_ref()
            .is_some_and(|basis| self.matches_settlement(&manager, basis));
        if !self.same_settlement_basis(basis.as_ref()) {
            self.geometry_invalidated.emit(());
        }
        let outputs = manager.output_areas();
        // An unapplied display layout produces an empty output_areas snapshot.
        let primary = outputs
            .iter()
            .find(|o| o.primary)
            .or_else(|| outputs.first());
        let mut entries = self.entries();
        // Stable within each band; topmost reserving surfaces arrange first.
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.band));
        for entry in &entries {
            if entry
                .output_id
                .get()
                .is_some_and(|id| self.outputs.metrics(id).is_none())
            {
                entry.close(t);
                continue;
            }
            // Source Shell sorts primary first and its single DockWindow uses
            // output({}). Only an authenticated Dock requesting *no* wl_output
            // follows that policy. Ordinary panels/clients and explicit output
            // targets keep their original placement semantics.
            if entry.follows_primary
                && let Some(primary) = primary
            {
                let changed = entry
                    .output
                    .borrow()
                    .as_ref()
                    .is_some_and(|name| name != &primary.name);
                if changed {
                    // End old popup/input authority before another role can
                    // reserve the new primary, even for two equal-size mirrors.
                    entry.close(t);
                    continue;
                }
            }
            if entry.output.borrow().is_none() {
                let output = if entry.follows_primary {
                    primary
                } else {
                    let target = manager.output_for_new_window();
                    outputs.iter().find(|o| o.bounds == target).or(primary)
                };
                if let Some(output) = output {
                    entry.output.replace(Some(output.name.clone()));
                    entry.output_id.set(self.outputs.id_by_name(&output.name));
                }
            }
            let output = entry.output.borrow().clone();
            if let Some(name) = output {
                if outputs.iter().any(|o| o.name == name) {
                    entry.had_output.set(true);
                } else if entry.had_output.get() {
                    if entry.passive_shell.is_none()
                        && manager
                            .display_manager()
                            .is_some_and(|d| d.applied().is_none())
                        && entry
                            .output_id
                            .get()
                            .is_some_and(|id| self.outputs.metrics(id).is_some())
                    {
                        entry.release_mapping(t);
                    } else {
                        entry.close(t);
                    }
                }
            }
        }
        let mut zones = BTreeMap::new();
        let mut overview_zones = BTreeMap::new();
        for output in &outputs {
            let mut area = manager.layer_base_work_area(output.bounds);
            if area.is_empty() {
                continue;
            }
            let living: Vec<_> = entries
                .iter()
                .filter(|e| {
                    !e.closed.get()
                        && e.initialized.get()
                        && e.output.borrow().as_deref() == Some(output.name.as_str())
                })
                .collect();
            let mut margins = Margins::default();
            let mut overview_margins = Margins::default();
            for entry in &living {
                let Some((edge, amount)) = entry.reservation(&manager, output.bounds) else {
                    continue;
                };
                entry.arrange(t, &manager, output, area);
                if entry.host.window().is_some() {
                    let (remaining, n) = reserve(area, edge, amount);
                    area = remaining;
                    match edge {
                        ScreenEdge::Top => margins.top += n,
                        ScreenEdge::Bottom => margins.bottom += n,
                        ScreenEdge::Left => margins.left += n,
                        ScreenEdge::Right => margins.right += n,
                    }
                    // Preserve the full envelope of any retained inner layer,
                    // even when a hidden outer layer preceded it.
                    if entry.overview_edge() != Some(edge) {
                        match edge {
                            ScreenEdge::Top => overview_margins.top = margins.top,
                            ScreenEdge::Bottom => overview_margins.bottom = margins.bottom,
                            ScreenEdge::Left => overview_margins.left = margins.left,
                            ScreenEdge::Right => overview_margins.right = margins.right,
                        }
                    }
                }
            }
            for entry in living {
                if entry.reservation(&manager, output.bounds).is_some() {
                    continue;
                }
                let placement = if entry.spec.get().zone == -1 {
                    output.bounds
                } else {
                    area
                };
                entry.arrange(t, &manager, output, placement);
            }
            if margins != Margins::default() {
                let name = if manager.display_manager().is_some() {
                    output.name.clone()
                } else {
                    String::new()
                };
                zones.insert(name.clone(), margins);
                if overview_margins != Margins::default() {
                    overview_zones.insert(name, overview_margins);
                }
            }
        }
        let install = manager.set_layer_zone_views(t, zones, overview_zones);
        for entry in &entries {
            if !entry.closed.get() {
                entry.host.configure_ready_layer_popups(t);
            }
        }
        // Exclusive focus is separate from ordinary app activation. Never
        // replace a non-layer grab (lock, picker, popup or input-method owner).
        let target = entries
            .iter()
            .rev()
            .filter(|e| {
                !e.closed.get() && e.band >= LayerBand::Top && e.spec.get().exclusive_keyboard
            })
            .filter_map(|e| e.host.window().map(|w| (e.band, w)))
            .max_by_key(|(band, _)| *band)
            .map(|(_, w)| w);
        let old = self.keyboard_owner.get();
        let next = target.as_ref().map(|w| w.id());
        if old != next && manager.keyboard_grab().is_some_and(|w| Some(w.id()) == old) {
            manager.release_keyboard_grab(t);
        }
        self.keyboard_owner.set(None);
        if let Some(w) = target {
            if manager.keyboard_grab().is_none()
                || manager.keyboard_grab().is_some_and(|g| g.id() == w.id())
            {
                manager.set_keyboard_grab(t, &w);
                if manager.keyboard_grab().is_some_and(|g| g.id() == w.id()) {
                    self.keyboard_owner.set(Some(w.id()));
                }
            }
        }
        // The aggregate just installed is evidence only for its actual
        // input basis. A nested equal install or a genuine pending dock
        // reflow cannot be mistaken for this completed owner's receipt.
        let settled = basis
            .filter(|before| {
                !self.dock_reflow_pending.get()
                    && manager.layer_zone_install_id() == Some(install)
                    && self
                        .geometry_basis(&manager, t)
                        .is_some_and(|after| before.same(&after))
            })
            .map(|basis| LayerSettlement { install, basis });
        let changed = !self.same_settlement_basis(settled.as_ref().map(|value| &value.basis))
            || previously_proven != settled.is_some();
        if settled.is_some() {
            self.view_basis_disagreed.set(false);
        }
        self.settlement.replace(settled);
        if changed {
            self.geometry_invalidated.emit(());
        }
        // Only an applied-CU witness can complete a pending association.
        // Recheck after actual mapping/reflow and its mutable callbacks, so
        // a later legitimate layout can settle an earlier admitted layer.
        for entry in &entries {
            if let Some(owner) = entry.passive_shell.as_ref().and_then(Weak::upgrade) {
                owner.accept_applied_mapping(entry, t);
            }
        }
    }
}
impl WindowManagerObserver for LayerRegistry {
    fn on_outputs_changed(&self, t: &mut SurfaceHierarchy) {
        self.reflow(t);
    }
    fn on_exclusive_zones_changed(&self, t: &mut SurfaceHierarchy) {
        self.reflow(t);
    }
    fn on_active_window_changed(&self, t: &mut SurfaceHierarchy, _: Option<&Window>) {
        self.reflow(t);
    }
}
impl Drop for LayerRegistry {
    fn drop(&mut self) {
        self.geometry_invalidated.emit(());
        if let Some(manager) = self.manager.upgrade() {
            if let Some(id) = self.observer.take() {
                manager.remove_observer(id);
            }
            let dispatcher = manager.surface_dispatcher();
            let owner = self.keyboard_owner.take();
            dispatcher.mutate_when_idle(move |t| {
                if manager
                    .keyboard_grab()
                    .is_some_and(|w| Some(w.id()) == owner)
                {
                    manager.release_keyboard_grab(t);
                }
                manager.set_layer_zones(t, BTreeMap::new());
            });
        }
    }
}
pub(super) struct LayerSurface {
    this: Weak<Self>,
    registry: Weak<LayerRegistry>,
    dispatcher: SurfaceDispatcher,
    resource: WlWeak<surface::ZwlrLayerSurfaceV1>,
    root: Cell<Option<SurfaceId>>,
    observer: Cell<Option<ObserverId>>,
    host: Rc<ShellSurface>,
    band: LayerBand,
    output: RefCell<Option<String>>,
    output_id: Cell<Option<OutputId>>,
    had_output: Cell<bool>,
    follows_primary: bool,
    passive_shell: Option<Weak<PassiveShellAssociation>>,
    handshake: RefCell<Handshake>,
    requested: Cell<Option<Commit>>,
    committed: Cell<Option<Commit>>,
    committed_generation: Cell<u64>,
    spec: Cell<crate::wm::layer_shell::LayerSpec>,
    initialized: Cell<bool>,
    mapped: Cell<bool>,
    closed: Cell<bool>,
    edge_owner: RefCell<Option<ObjectId>>,
    overview_owner: RefCell<Option<ObjectId>>,
    overview_hide: Cell<bool>,
    // Once delegated, never resurrect an old layer-shell strut on revocation.
    delegated_this_mapping: Cell<bool>,
    edge_policy: Cell<Option<NativeDockPolicy>>,
    pub(super) status_host_invalidated: lawn_toolkit::base::signal::Signal<()>,
}
impl LayerSurface {
    fn passive_shell_current(&self) -> bool {
        self.passive_shell.as_ref().is_none_or(|owner| {
            owner
                .upgrade()
                .is_some_and(|owner| owner.current_for_admission())
        })
    }

    pub(super) fn is_root(&self, surface: SurfaceId) -> bool {
        self.root.get() == Some(surface)
    }
    fn edge(&self) -> Option<ScreenEdge> {
        if self.band != LayerBand::Top || self.spec.get().exclusive_keyboard {
            return None;
        }
        match self.spec.get().anchors {
            14 | 2 => Some(ScreenEdge::Bottom),
            7 | 4 => Some(ScreenEdge::Left),
            11 | 8 => Some(ScreenEdge::Right),
            _ => None,
        }
    }
    fn overview_edge(&self) -> Option<ScreenEdge> {
        if !self.overview_hide.get()
            || self.spec.get().exclusive_keyboard
            || !matches!(self.band, LayerBand::Top | LayerBand::Bottom)
        {
            return None;
        }
        match self.spec.get().anchors {
            13 | 1 => Some(ScreenEdge::Top),
            14 | 2 => Some(ScreenEdge::Bottom),
            7 | 4 => Some(ScreenEdge::Left),
            11 | 8 => Some(ScreenEdge::Right),
            _ => None,
        }
    }
    pub(super) fn set_overview_behavior(
        &self,
        t: &mut SurfaceHierarchy,
        owner: ObjectId,
        hide: bool,
    ) {
        if self.closed.get()
            || self.root.get().is_none()
            || self
                .overview_owner
                .borrow()
                .as_ref()
                .is_some_and(|current| current != &owner)
        {
            return;
        }
        self.overview_owner.replace(Some(owner));
        if self.overview_hide.replace(hide) != hide {
            if let Some(registry) = self.registry.upgrade() {
                registry.reflow(t);
            }
        }
    }
    pub(super) fn withdraw_overview_behavior(&self, owner: &ObjectId) {
        if self.overview_owner.borrow().as_ref() != Some(owner) {
            return;
        }
        self.overview_owner.take();
        if self.overview_hide.replace(false) {
            let weak = self.registry.clone();
            self.dispatcher.mutate_when_idle(move |t| {
                if let Some(registry) = weak.upgrade() {
                    registry.reflow(t);
                }
            });
        }
    }
    fn reservation(&self, wm: &WindowManager, output: Rect) -> Option<(ScreenEdge, i32)> {
        if let Some(policy) = self.edge_policy.get() {
            return (self.mapped.get()
                && self.edge() == Some(policy.edge)
                && wm.dock_layout().native_reserves(policy.behavior, output))
            .then_some((policy.edge, policy.rest_thickness));
        }
        if self.delegated_this_mapping.get() {
            return None;
        }
        self.spec.get().reservation()
    }
    pub(super) fn set_edge_policy(
        &self,
        t: &mut SurfaceHierarchy,
        owner: ObjectId,
        behavior: DockAutoHideBehavior,
        thickness: i32,
        reach: i32,
        hold_open: bool,
    ) -> bool {
        let Some(edge) = self.edge() else {
            return false;
        };
        if !self.mapped.get()
            || self.closed.get()
            || self.host.window().is_none()
            || self.output.borrow().is_none()
            || self
                .edge_owner
                .borrow()
                .as_ref()
                .is_some_and(|current| current != &owner)
        {
            return false;
        }
        let policy = NativeDockPolicy {
            edge,
            behavior,
            rest_thickness: thickness,
            reach,
            hold_open,
        };
        self.delegated_this_mapping.set(true);
        self.edge_owner.replace(Some(owner));
        if self.edge_policy.replace(Some(policy)) != Some(policy) {
            if let Some(registry) = self.registry.upgrade() {
                registry.reflow(t);
            }
        }
        true
    }
    pub(super) fn withdraw_edge(&self, owner: &ObjectId) {
        if self.edge_owner.borrow().as_ref() != Some(owner) {
            return;
        }
        self.retire_edge_policy();
        let weak = self.registry.clone();
        self.dispatcher.mutate_when_idle(move |t| {
            if let Some(registry) = weak.upgrade() {
                registry.reflow(t);
            }
        });
    }
    fn retire_edge_policy(&self) {
        // The grant belongs to this live WM host and eligible committed edge,
        // not merely to the longer-lived Wayland role. Keep delegation sticky
        // until the client resets the role's mapping; an old ordinary strut
        // must not take over when privileged authority has been withdrawn.
        self.edge_owner.take();
        self.edge_policy.set(None);
    }
    /// Read-only diagnostic identity from the same gate as privileged shell
    /// protocols. Never infer identity from namespace, application ID, or PID.
    fn supervised_window(&self, gate: &PrivilegeGate) -> Option<(u64, ShellComponent)> {
        if !self.mapped.get() || self.closed.get() || self.root.get().is_none() {
            return None;
        }
        let window = self.host.window()?;
        let client = self.resource.upgrade().ok()?.client()?;
        [ShellComponent::Panel, ShellComponent::Dock]
            .into_iter()
            .find(|role| gate.is_supervised_shell(&client, *role))
            .map(|role| (window.id(), role))
    }

    /// Read the current mapping of an already-selected server layer object.
    /// This is not a role or authorization check. The caller still owns its
    /// protocol-specific connection, session and visibility checks.
    pub(super) fn current_mapped_window(&self, root: SurfaceId) -> Option<Rc<Window>> {
        if !self.mapped.get() || self.closed.get() || !self.is_root(root) {
            return None;
        }
        self.resource.upgrade().ok()?;
        let registry = self.registry.upgrade()?;
        // Match the existing reflow rule without waiting for the next
        // layout pass. An absent legacy output ID is not a replacement ID.
        if self
            .output_id
            .get()
            .is_some_and(|id| registry.outputs.metrics(id).is_none())
        {
            return None;
        }
        let window = self.host.window()?;
        (self.host.root_surface() == Some(root) && window.root_surface() == Some(root))
            .then_some(window)
    }

    /// Exact live top layer object, never inferred from namespace/app-id.
    pub(super) fn status_host_shell(&self) -> Option<Rc<ShellSurface>> {
        if self.band != LayerBand::Top {
            return None;
        }
        self.current_mapped_window(self.root.get()?)?;
        Some(self.host.clone())
    }
    pub(super) fn status_host_output(&self) -> Option<String> {
        self.status_host_shell()?;
        self.output.borrow().clone()
    }
    fn new(
        t: &mut SurfaceHierarchy,
        registry: &Rc<LayerRegistry>,
        root: SurfaceId,
        output: Option<(String, OutputId)>,
        follows_primary: bool,
        band: LayerBand,
        resource: &surface::ZwlrLayerSurfaceV1,
        passive_shell: Option<&Rc<PassiveShellAssociation>>,
    ) -> Option<Rc<Self>> {
        let manager = registry.manager.upgrade()?;
        let dispatcher = manager.surface_dispatcher();
        let host = ShellSurface::new(t, dispatcher.clone(), &manager, root)?;
        if !host.set_layer_host(t) {
            return None;
        }
        let this = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            registry: Rc::downgrade(registry),
            dispatcher,
            resource: resource.downgrade(),
            root: Cell::new(Some(root)),
            observer: Cell::new(None),
            host,
            band,
            output: RefCell::new(output.as_ref().map(|(name, _)| name.clone())),
            output_id: Cell::new(output.as_ref().map(|(_, id)| *id)),
            had_output: Cell::new(output.is_some()),
            follows_primary,
            passive_shell: passive_shell.map(Rc::downgrade),
            handshake: RefCell::default(),
            requested: Cell::default(),
            committed: Cell::default(),
            committed_generation: Cell::new(0),
            spec: Cell::default(),
            initialized: Cell::new(false),
            mapped: Cell::new(false),
            closed: Cell::new(false),
            edge_owner: Default::default(),
            overview_owner: Default::default(),
            overview_hide: Cell::new(false),
            delegated_this_mapping: Cell::new(false),
            edge_policy: Default::default(),
            status_host_invalidated: Default::default(),
        });
        let erased: Rc<dyn SurfaceObserver> = this.clone();
        this.observer.set(t.add_surface_observer(root, &erased));
        Some(this)
    }
    fn error(&self, err: StateError) {
        if let Ok(resource) = self.resource.upgrade() {
            let (code, message) = match err {
                StateError::InvalidAnchor => (surface::Error::InvalidAnchor, "invalid anchors"),
                StateError::InvalidSize => (
                    surface::Error::InvalidSize,
                    "invalid dimensions or missing opposite anchors",
                ),
                StateError::InvalidState => (
                    surface::Error::InvalidSurfaceState,
                    "invalid state or buffer before configure acknowledgement",
                ),
                StateError::InvalidSerial => (
                    surface::Error::InvalidSurfaceState,
                    "unknown or already acknowledged configure",
                ),
            };
            resource.post_error(code, message);
        }
    }
    fn configure(&self, hint: Size) {
        if !self.passive_shell_current() {
            return;
        }
        let mut h = self.handshake.borrow_mut();
        if h.generation() != self.committed_generation.get() || !h.needs_configure(hint) {
            return;
        }
        let Some(server) = self.registry.upgrade().and_then(|r| r.server.upgrade()) else {
            return;
        };
        let Ok(resource) = self.resource.upgrade() else {
            return;
        };
        let serial = server.serial_tracker().next_serial(EventType::OtherEvent);
        h.sent_configure(serial, hint);
        resource.configure(serial, hint.width as u32, hint.height as u32);
        drop(h);
        if let Some(client) = resource.client() {
            let _ = server.flush_client(&client.id());
        }
    }
    fn arrange(
        &self,
        t: &mut SurfaceHierarchy,
        manager: &Rc<WindowManager>,
        output: &OutputArea,
        area: Rect,
    ) {
        let Some(root) = self.root.get() else {
            return;
        };
        if !self.passive_shell_current() {
            self.close(t);
            return;
        }
        let spec = self.spec.get();
        let content = self
            .mapped
            .get()
            .then(|| t.surface(root).map(|s| s.content_size()))
            .flatten()
            .filter(|s| !s.is_empty());
        let (bounds, hint) = spec.arrange(area, content);
        self.configure(hint);
        // Until a too-large old buffer is replaced after output shrink, do
        // not let it spill into a neighbouring output. Size is a suggestion.
        if content.is_none_or(|s| s.width > area.width() || s.height > area.height())
            || bounds.is_empty()
        {
            if self.host.window().is_some() {
                if self.passive_shell.is_some() {
                    self.close(t);
                } else {
                    self.retire_edge_policy();
                    self.host.unmap_layer_host(t);
                }
            }
            return;
        }
        let focus = if spec.exclusive_keyboard {
            FocusPolicy::Normal
        } else {
            FocusPolicy::NoFocus
        };
        manager.set_shell_metadata(
            t,
            root,
            ShellWindowMetadata {
                role: WindowRole::Layer,
                focus_policy: focus,
                position: bounds.top_left(),
                has_position: true,
                output_name: output.name.clone(),
                protected_from_control: true,
                ..Default::default()
            },
        );
        if !self.passive_shell_current() {
            self.close(t);
            return;
        }
        let window = if let Some(window) = self.host.window() {
            window
        } else {
            let Some(window) = manager.create_window(
                t,
                Some(root),
                WindowInit {
                    requested_size: bounds.size(),
                    output: output.bounds,
                    focus_policy: focus,
                    ..Default::default()
                },
            ) else {
                return;
            };
            if !self.passive_shell_current() {
                manager.destroy_window(t, &window);
                self.close(t);
                return;
            }
            if !self.host.attach_layer_window(t, &window) {
                manager.destroy_window(t, &window);
                return;
            }
            window
        };
        if !self.passive_shell_current() {
            self.close(t);
            return;
        }
        window.set_layer_band(t, self.band);
        window.set_resizable(false);
        if window.bounds() != bounds {
            window.set_bounds(t, bounds);
        }
        let policy = self
            .edge_policy
            .get()
            .filter(|p| self.edge() == Some(p.edge));
        manager.dock_layout().set_native_policy(t, &window, policy);
        manager.dock_layout().set_native_overview_policy(
            t,
            &window,
            self.overview_edge().map(|edge| (edge, output.bounds)),
        );
    }
    fn release_mapping(&self, t: &mut SurfaceHierarchy) {
        self.retire_edge_policy();
        self.status_host_invalidated.emit(());
        self.host.unmap_layer_host(t);
        if let Some((registry, root)) = self.registry.upgrade().zip(self.root.get()) {
            if let Some(manager) = registry.manager.upgrade() {
                manager.clear_shell_metadata(t, root);
            }
        }
    }
    fn close(&self, t: &mut SurfaceHierarchy) {
        // Mark the prepared root terminal before any unmap callback.
        // The hierarchy calls back into this close once the marker is
        // Retiring, then destroys the exact compositor surface.
        if self.passive_shell.is_some()
            && self
                .root
                .get()
                .is_some_and(|root| t.retire_passive_shell_root(root))
        {
            return;
        }
        if self.closed.replace(true) {
            return;
        }
        if let Some(owner) = self.passive_shell.as_ref().and_then(Weak::upgrade) {
            owner.mark_retired();
        }
        self.release_mapping(t);
        if let Ok(resource) = self.resource.upgrade() {
            resource.closed();
        }
    }
    fn destroy(&self, t: &mut SurfaceHierarchy) {
        self.closed.set(true);
        self.release_mapping(t);
        if let Some(root) = self.root.take() {
            if let Some(observer) = self.observer.take() {
                t.remove_surface_observer(root, observer);
            }
        }
        self.host.shutdown(t);
        if let Some(registry) = self.registry.upgrade() {
            registry.reflow(t);
        }
    }
}
impl SurfaceObserver for LayerSurface {
    fn on_surface_destroying(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
        if self.root.get() == Some(id) {
            self.destroy(t);
        }
    }
    fn capture_role_state(&self, commit: ReceivedCommit) -> Option<InstallRoleState> {
        let id = commit.surface;
        if self.root.get() != Some(id) || self.closed.get() {
            return None;
        }
        let commit = self.requested.take();
        if let Some(restriction) = &self.passive_shell {
            let owner = restriction.upgrade()?;
            if !commit.is_some_and(|commit| owner.permits_commit(commit)) {
                owner.mark_retired();
                return None;
            }
        }
        let commit = commit?;
        let weak = self.this.clone();
        // Private per-CU mailbox, consumed by the effectful on_commit
        // continuation (not an active scene/WM state mutation).
        Some(InstallRoleState::AfterPublish(Box::new(move |_, id| {
            if let Some(this) = weak
                .upgrade()
                .filter(|s| s.root.get() == Some(id) && !s.closed.get())
            {
                this.committed.set(Some(commit));
            }
        })))
    }
    fn on_surface_commit(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
        if self.root.get() != Some(id) || self.closed.get() {
            return;
        }
        // Other publication callbacks can withdraw the session after CU
        // admission. Never let the resulting stale root reach WM reflow.
        if !self.passive_shell_current() {
            t.retire_passive_shell_root(id);
            return;
        }
        let Some(commit) = self.committed.take() else {
            return;
        };
        if commit.reset {
            self.initialized.set(false);
            self.mapped.set(false);
            self.delegated_this_mapping.set(false);
            self.release_mapping(t);
        } else {
            self.initialized.set(true);
            self.mapped.set(commit.mapped);
        }
        self.committed_generation.set(commit.generation);
        self.spec.set(commit.spec);
        if let Some(owner) = self.passive_shell.as_ref().and_then(Weak::upgrade) {
            owner.remember_applied_commit(commit);
        }
        if self
            .edge_policy
            .get()
            .is_some_and(|p| self.edge() != Some(p.edge))
        {
            self.retire_edge_policy();
        }
        if let Some(registry) = self.registry.upgrade() {
            registry.reflow(t);
        }
    }
}
impl Drop for LayerSurface {
    fn drop(&mut self) {
        let Some(root) = self.root.take() else {
            return;
        };
        let observer = self.observer.take();
        let host = self.host.clone();
        let registry = self.registry.clone();
        self.dispatcher.mutate_when_idle(move |t| {
            if let Some(observer) = observer {
                t.remove_surface_observer(root, observer);
            }
            host.unmap_layer_host(t);
            host.shutdown(t);
            if let Some(registry) = registry.upgrade() {
                if let Some(manager) = registry.manager.upgrade() {
                    manager.clear_shell_metadata(t, root);
                }
                registry.reflow(t);
            }
        });
    }
}
impl ProtocolState {
    /// Install only the actual native ordinary session owner. No role
    /// manager or factory is advertised by this internal context.
    pub(crate) fn install_passive_shell_session(
        &self,
        session: &Rc<SessionController>,
    ) -> Option<Rc<PassiveShellSession>> {
        let mut registries = self.layer_shell_globals.values();
        let registry = registries.next()?;
        if registries.next().is_some() || registry.passive_shell.borrow().strong_count() != 0 {
            return None;
        }
        let gate = registry.placement_gate.borrow().clone()?;
        Some(PassiveShellSession::install(
            registry,
            gate,
            session,
            self.surfaces.clone(),
        ))
    }

    fn passive_shell_association(&self, id: SurfaceId) -> Option<Rc<PassiveShellAssociation>> {
        let registry = self.layer_shell_globals.values().next()?;
        let owner = registry.passive_shell.borrow().upgrade()?;
        owner.root(id)
    }

    /// An output's individual binding can retire while the logical head
    /// remains active. Withdraw exact prepared roots on that resource loss.
    pub(super) fn check_passive_shell_output_lifetimes(&self) {
        for registry in self.layer_shell_globals.values() {
            let owner = registry.passive_shell.borrow().upgrade();
            if let Some(owner) = owner {
                owner.retire_stale();
            }
        }
    }

    fn passive_shell_owner(&self) -> Option<Rc<PassiveShellSession>> {
        let mut registries = self.layer_shell_globals.values();
        let registry = registries.next()?;
        if registries.next().is_some() {
            return None;
        }
        registry.passive_shell.borrow().upgrade()
    }

    pub(super) fn passive_availability_current(
        &self,
        availability: &Arc<PassiveHostAvailability>,
    ) -> bool {
        self.passive_shell_owner()
            .is_some_and(|owner| owner.availability_current(availability))
    }

    pub(super) fn observe_shell_geometry(
        &self,
        client: &Client,
        manager: &LawnShellRoleManagerV1,
        resource: &Publisher,
        availability: &Arc<PassiveHostAvailability>,
    ) {
        if self
            .passive_shell_owner()
            .filter(|owner| {
                availability.matches(client) && owner.availability_current(availability)
            })
            .and_then(|owner| owner.observe_geometry(client, manager, resource))
            .is_none()
        {
            resource.withdrawn();
        }
    }

    pub(super) fn retire_shell_geometry(&self, id: &ObjectId) {
        if let Some(owner) = self.passive_shell_owner() {
            let current = owner
                .geometry_binding
                .borrow()
                .as_ref()
                .is_some_and(|b| b.id() == *id);
            if current {
                owner.withdraw_geometry(false);
            }
        }
    }

    pub(super) fn bind_passive_shell_manager(
        &self,
        client: &Client,
        resource: &LawnShellRoleManagerV1,
        availability: &Arc<PassiveHostAvailability>,
    ) -> bool {
        self.passive_shell_owner()
            .is_some_and(|owner| owner.bind_manager(client, resource, availability))
    }

    pub(super) fn retire_passive_shell_manager(&self, id: &ObjectId) {
        if let Some(owner) = self.passive_shell_owner() {
            owner.retire_manager(id);
        }
    }

    fn shell_data_role(&self, id: &ObjectId, scope: DataScope) -> Option<Rc<ShellDataRole>> {
        let owner = self.passive_shell_owner()?;
        let roots = owner.roots.borrow();
        roots.iter().find_map(|root| {
            root.data_roles
                .borrow()
                .iter()
                .find(|role| role.matches(id, scope))
                .cloned()
        })
    }

    pub(super) fn panel_appearance_role(&self, id: &ObjectId) -> Option<Rc<ShellDataRole>> {
        self.shell_data_role(id, DataScope::PanelObservations)
    }

    pub(super) fn dock_inventory_role(&self, id: &ObjectId) -> Option<Rc<ShellDataRole>> {
        self.shell_data_role(id, DataScope::DockInventory)
    }

    pub(super) fn retire_passive_shell_role(&self, id: &ObjectId, scope: DataScope) {
        if let Some(owner) = self.passive_shell_owner() {
            owner.retire_role(id, scope);
        }
    }

    /// Prepare through the typed manager, without registering a global.
    /// A denied role is inert; a successfully
    /// prepared root remains permanently restricted even on role destruction.
    pub(super) fn prepare_passive_shell_root(
        &self,
        client: &Client,
        resource: &LawnShellRoleManagerV1,
        wire: RoleWire,
        profile: SurfaceProfile,
        root: &WlSurface,
        output: &WlOutput,
    ) {
        let role =
            self.prepare_passive_shell_association(client, resource, &wire, profile, root, output);
        if let Some(role) = role {
            if !role.host_current() {
                role.retire();
            }
        } else {
            wire.revoked();
        }
    }

    fn prepare_passive_shell_association(
        &self,
        client: &Client,
        resource: &LawnShellRoleManagerV1,
        wire: &RoleWire,
        profile: SurfaceProfile,
        root: &WlSurface,
        output: &WlOutput,
    ) -> Option<Rc<PassiveShellAssociation>> {
        let owner = self.passive_shell_owner()?;
        owner.retire_stale();
        let session = owner.session.upgrade()?;
        if owner.stopped.get() || !session.allows_supervised_shell() || !wire.live(client) {
            return None;
        }
        let lifecycle = session.last_lifecycle_transition();
        let manager = owner.manager_for(client, resource, lifecycle)?;
        let data_scope = wire.data_scope();
        // The first role must explicitly choose the native output selected
        // by a current verified geometry scope. No arbitrary client fallback.
        owner.refresh_geometry(PublisherBinding::current);
        if owner.geometry_binding.borrow().is_none() {
            return None;
        }
        self.mutate_surfaces(|tree| {
            let facts = self.shell_bootstrap_root_facts(tree, root, output)?;
            if facts.client != client.id()
                || !owner.placement_allows(&manager, lifecycle, profile.placement(), facts.output)
                || owner.roots.borrow().iter().any(|role| {
                    role.profile == profile
                        || role
                            .data_roles
                            .borrow()
                            .iter()
                            .any(|child| child.scope() == data_scope)
                        || role.root == facts.surface.root
                })
            {
                return None;
            }
            let role = Rc::new(PassiveShellAssociation {
                owner: Rc::downgrade(&owner),
                manager: Rc::downgrade(&manager),
                wire: wire.clone(),
                lifecycle,
                profile,
                data_roles: Default::default(),
                resources: self.surface_resources.clone(),
                root: facts.surface.root,
                root_resource: root.downgrade(),
                output_resource: output.downgrade(),
                output: facts.output,
                layer: RefCell::default(),
                layer_bound: Cell::new(false),
                applied_passive: Cell::new(None),
                accepted: Cell::new(false),
                accepted_window: Default::default(),
                retired: Cell::new(false),
                retirement_queued: Cell::new(false),
            });
            role.data_roles
                .borrow_mut()
                .push(ShellDataRole::new(&role, wire.clone()));
            let erased: Rc<dyn PassiveShellRootOwner> = role.clone();
            if !role.host_current() || !tree.prepare_passive_shell_root(role.root, &erased) {
                return None;
            }
            owner.roots.borrow_mut().push(role.clone());
            Some(role)
        })
        .flatten()
    }

    /// Read the actual pending/committed root facts for a future scoped
    /// role preparation or pre-publication guard. Require the *current*
    /// caller's already borrowed hierarchy, avoiding a second borrow or
    /// deferred dispatcher drain. This does not mark a root, admit a role,
    /// or alter any ordinary commit or native input policy.
    pub fn shell_bootstrap_root_facts(
        &self,
        tree: &SurfaceHierarchy,
        root_resource: &WlSurface,
        output_resource: &WlOutput,
    ) -> Option<ShellBootstrapRootFacts> {
        if !self.surfaces.owns_hierarchy(tree) {
            return None;
        }
        let client = root_resource.client()?.id();
        if output_resource.client()?.id() != client {
            return None;
        }
        let root = self
            .surface_resources
            .surface_from_resource(root_resource)?;
        let output = self.outputs.active_id_from_resource(output_resource)?;
        Some(ShellBootstrapRootFacts {
            client,
            root_resource: root_resource.id(),
            output_resource: output_resource.id(),
            output,
            surface: tree.shell_bootstrap_facts(root)?,
        })
    }

    /// Observe the existing native layer mapping on an exact root/output
    /// resource, not a numeric display index or a role name. Does not open
    /// a socket, prepare a role, change input, or decide any permission.
    pub fn observe_shell_layer_mapping(
        &self,
        layer_resource: &surface::ZwlrLayerSurfaceV1,
        root_resource: &WlSurface,
        output_resource: &WlOutput,
    ) -> Option<ShellLayerMappingObservation> {
        let client = layer_resource.client()?.id();
        if root_resource.client()?.id() != client || output_resource.client()?.id() != client {
            return None;
        }
        let root = self
            .surface_resources
            .surface_from_resource(root_resource)?;
        let output = self.outputs.active_id_from_resource(output_resource)?;
        let layer = self.layer_surfaces.get(&layer_resource.id())?;
        let window = layer.current_mapped_window(root)?;
        let observation = ShellLayerMappingObservation {
            layer: Rc::downgrade(layer),
            window: Rc::downgrade(&window),
            native_layer: layer_resource.id(),
            root_resource: root_resource.downgrade(),
            output_resource: output_resource.downgrade(),
            client,
            root,
            output,
        };
        observation.current()?;
        Some(observation)
    }

    pub(crate) fn layer_geometry_observation(&self) -> Option<LayerGeometryObservation> {
        let mut registries = self.layer_shell_globals.values();
        let registry = registries.next()?;
        if registries.next().is_some() {
            return None;
        }
        Some(LayerGeometryObservation(Rc::downgrade(registry)))
    }
    /// Installed once before exposing the listening socket. This gate is
    /// consulted only for the normal layer-shell default-output decision,
    /// never to grant a client access to input, capture or another surface.
    pub(crate) fn set_shell_layer_placement_gate(&self, gate: PrivilegeGate) {
        for registry in self.layer_shell_globals.values() {
            registry.placement_gate.replace(Some(gate.clone()));
        }
    }
    /// No new protocol authority: report only current mapped layer windows on
    /// live supervised connections while the shell is admitted by the session.
    pub(crate) fn supervised_layer_windows(
        &self,
        gate: &PrivilegeGate,
        session: &crate::session::session_controller::SessionController,
    ) -> BTreeMap<u64, ShellComponent> {
        if !session.allows_supervised_shell() {
            return BTreeMap::new();
        }
        self.layer_surfaces
            .values()
            .filter_map(|layer| layer.supervised_window(gate))
            .collect()
    }
}

pub fn create_layer_shell_global(
    server: &Rc<Server<ProtocolState>>,
    manager: &Rc<WindowManager>,
) -> io::Result<GlobalId> {
    let (data, registry) = server.with_state_mut(|state| {
        if !state.layer_shell_globals.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "layer-shell registry already exists",
            ));
        }
        state.next_layer_shell_global = state
            .next_layer_shell_global
            .checked_add(1)
            .expect("layer shell identity exhausted");
        let id = state.next_layer_shell_global;
        let registry = LayerRegistry::new(server, manager, state.outputs.clone());
        state.layer_shell_globals.insert(id, registry.clone());
        Ok((GlobalData(id), registry))
    })??;
    let global = server
        .handle()
        .create_global::<ProtocolState, shell::ZwlrLayerShellV1, _>(LAYER_SHELL_VERSION, data);
    registry.observe_geometry_views(&manager.surface_dispatcher());
    // A layer owner registered after the current outputs were published must
    // positively install its empty aggregate. Normally publication supplies
    // the first real reflow instead. Do not infer settlement from no clients.
    if manager
        .display_manager()
        .is_some_and(|display| display.applied().is_some())
    {
        registry.reflow_geometry_when_idle(&manager.surface_dispatcher());
    }
    Ok(global)
}
impl GlobalDispatch<shell::ZwlrLayerShellV1, GlobalData> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<shell::ZwlrLayerShellV1>,
        data: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(new, *data);
    }
}
impl Dispatch<shell::ZwlrLayerShellV1, GlobalData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &shell::ZwlrLayerShellV1,
        request: shell::Request,
        data: &GlobalData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let shell::Request::GetLayerSurface {
            id,
            surface,
            output,
            layer,
            namespace: _,
        } = request
        {
            let native = init.init(id, ());
            let band = match layer {
                WEnum::Value(shell::Layer::Background) => LayerBand::Background,
                WEnum::Value(shell::Layer::Bottom) => LayerBand::Bottom,
                WEnum::Value(shell::Layer::Top) => LayerBand::Top,
                WEnum::Value(shell::Layer::Overlay) => LayerBand::Overlay,
                _ => {
                    resource.post_error(shell::Error::InvalidLayer, "invalid layer");
                    return;
                }
            };
            let Some(root) = state
                .surface_resources
                .surface_from_resource(&surface)
                .filter(|_| surface.client().is_some_and(|c| c.id() == client.id()))
            else {
                resource.post_error(
                    shell::Error::Role,
                    "surface does not belong to this connection",
                );
                return;
            };
            let (prepared, already_constructed) = state.surfaces.read(|t| {
                (
                    t.is_passive_shell_root(root),
                    t.surface(root)
                        .is_some_and(|s| s.has_contents() || s.has_pending_attached_buffer())
                        || t.held_commit_count(root) != 0,
                )
            });
            if already_constructed {
                if prepared {
                    let _ = state.mutate_surfaces(|t| t.retire_passive_shell_root(root));
                }
                resource.post_error(
                    shell::Error::AlreadyConstructed,
                    "surface already has a buffer or held commit",
                );
                return;
            }
            let Some(registry) = state.layer_shell_globals.get(&data.0).cloned() else {
                if prepared {
                    let _ = state.mutate_surfaces(|t| t.retire_passive_shell_root(root));
                }
                native.closed();
                return;
            };
            let passive_shell = if prepared {
                let context = registry.passive_shell.borrow().upgrade();
                let role = context.and_then(|owner| owner.root(root));
                let Some(role) = role.filter(|role| role.permits_layer(output.as_ref(), band))
                else {
                    let _ = state.mutate_surfaces(|t| t.retire_passive_shell_root(root));
                    native.closed();
                    return;
                };
                Some(role)
            } else {
                None
            };
            let invalid_output = output
                .as_ref()
                .is_some_and(|o| state.outputs.active_id_from_resource(o).is_none());
            let output = output.and_then(|output| {
                state
                    .outputs
                    .active_id_from_resource(&output)
                    .zip(state.outputs.output_name_from_resource(&output))
                    .map(|(id, name)| (name, id))
            });
            let follows_primary = !invalid_output
                && output.is_none()
                && band == LayerBand::Top
                && registry
                    .placement_gate
                    .borrow()
                    .as_ref()
                    .is_some_and(|gate| gate.is_supervised_shell(client, ShellComponent::Dock));
            if let Some(Some(binding)) = state.mutate_surfaces(|t| {
                LayerSurface::new(
                    t,
                    &registry,
                    root,
                    output,
                    follows_primary,
                    band,
                    &native,
                    passive_shell.as_ref(),
                )
            }) {
                if let Some(role) = &passive_shell {
                    role.bind_layer(&binding);
                    if !role.current_for_admission() {
                        let _ = state.mutate_surfaces(|t| {
                            t.retire_passive_shell_root(root);
                            binding.close(t);
                        });
                        return;
                    }
                }
                registry.entries.borrow_mut().push(Rc::downgrade(&binding));
                if invalid_output {
                    let _ = state.mutate_surfaces(|t| binding.close(t));
                }
                state.layer_surfaces.insert(native.id(), binding);
            } else {
                if prepared {
                    let _ = state.mutate_surfaces(|t| t.retire_passive_shell_root(root));
                }
                resource.post_error(shell::Error::Role, "surface already has another role");
            }
        }
    }
}
impl Dispatch<surface::ZwlrLayerSurfaceV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &surface::ZwlrLayerSurfaceV1,
        request: surface::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(binding) = state
            .layer_surfaces
            .get(&resource.id())
            .cloned()
            .filter(|s| !s.closed.get())
        else {
            return;
        };
        if !binding.passive_shell_current() {
            if let Some(root) = binding.root.get() {
                let _ = state.mutate_surfaces(|t| t.retire_passive_shell_root(root));
            }
            return;
        }
        match request {
            surface::Request::SetSize { width, height } => {
                let mut h = binding.handshake.borrow_mut();
                h.pending.width = width;
                h.pending.height = height;
            }
            surface::Request::SetAnchor { anchor } => {
                if let WEnum::Value(anchor) = anchor {
                    binding.handshake.borrow_mut().pending.anchors = anchor.bits();
                } else {
                    binding.error(StateError::InvalidAnchor);
                }
            }
            surface::Request::SetExclusiveZone { zone } => {
                binding.handshake.borrow_mut().pending.zone = zone
            }
            surface::Request::SetMargin {
                top,
                right,
                bottom,
                left,
            } => {
                binding.handshake.borrow_mut().pending.margin = Margins {
                    top,
                    right,
                    bottom,
                    left,
                }
            }
            surface::Request::SetKeyboardInteractivity {
                keyboard_interactivity,
            } => match keyboard_interactivity {
                WEnum::Value(surface::KeyboardInteractivity::None) => {
                    binding.handshake.borrow_mut().pending.exclusive_keyboard = false
                }
                WEnum::Value(surface::KeyboardInteractivity::Exclusive) => {
                    binding.handshake.borrow_mut().pending.exclusive_keyboard = true
                }
                _ => resource.post_error(
                    surface::Error::InvalidKeyboardInteractivity,
                    "v1 only supports none or exclusive",
                ),
            },
            surface::Request::AckConfigure { serial } => {
                let result = binding.handshake.borrow_mut().ack(serial);
                if let Err(err) = result {
                    binding.error(err);
                } else if let Some(registry) = binding.registry.upgrade() {
                    let _ = state.mutate_surfaces(|t| registry.reflow(t));
                }
            }
            surface::Request::GetPopup { popup } => {
                if binding.passive_shell.is_some() {
                    if let Some(root) = binding.root.get() {
                        let _ = state.mutate_surfaces(|t| t.retire_passive_shell_root(root));
                    }
                    return;
                }
                if !popup.client().is_some_and(|c| c.id() == client.id()) {
                    binding.error(StateError::InvalidState);
                    return;
                }
                let result = state.adopt_parentless_popup(
                    &popup,
                    Some(&binding.host),
                    Point::default(),
                    |child, bounds| {
                        state.mutate_surfaces(|t| child.set_popup(t, &binding.host, bounds))
                            == Some(true)
                    },
                );
                if matches!(result, ParentlessPopupResult::HasParent) {
                    binding.error(StateError::InvalidState);
                }
            }
            surface::Request::Destroy => {}
            _ => resource.post_error(
                surface::Error::InvalidSurfaceState,
                "request unsupported at layer-shell v1",
            ),
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &surface::ZwlrLayerSurfaceV1, _: &()) {
        if let Some(binding) = state.layer_surfaces.remove(&resource.id()) {
            state.surfaces.mutate_when_idle(move |t| {
                if let Some(root) = binding
                    .root
                    .get()
                    .filter(|root| t.is_passive_shell_root(*root))
                {
                    t.retire_passive_shell_root(root);
                } else {
                    binding.destroy(t);
                }
            });
        }
    }
}
impl ProtocolState {
    pub(super) fn validate_layer_attach(&self, id: SurfaceId, nonnull: bool) -> bool {
        let Some(binding) = self
            .layer_surfaces
            .values()
            .find(|s| s.root.get() == Some(id))
        else {
            if nonnull && self.passive_shell_association(id).is_some() {
                let _ = self.mutate_surfaces(|t| t.retire_passive_shell_root(id));
                return false;
            }
            return true;
        };
        if binding.closed.get() {
            return false;
        }
        if nonnull && !binding.handshake.borrow().configured() {
            if let Some(owner) = binding.passive_shell.as_ref().and_then(Weak::upgrade) {
                owner.mark_retired();
            }
            binding.error(StateError::InvalidState);
            if binding.passive_shell.is_some() {
                let _ = self.mutate_surfaces(|t| t.retire_passive_shell_root(id));
            }
            return false;
        }
        true
    }
    pub(super) fn validate_layer_commit(&self, id: SurfaceId) -> bool {
        let Some(binding) = self
            .layer_surfaces
            .values()
            .find(|s| s.root.get() == Some(id))
        else {
            if self.passive_shell_association(id).is_some() {
                let _ = self.mutate_surfaces(|t| t.retire_passive_shell_root(id));
                return false;
            }
            return true;
        };
        if binding.closed.get() {
            return false;
        }
        let attachment = self
            .surfaces
            .read(|t| t.surface(id).and_then(|s| s.pending_attachment()));
        let result = binding.handshake.borrow_mut().snapshot(attachment);
        match result {
            Ok(commit) => {
                if let Some(restriction) = &binding.passive_shell
                    && !restriction
                        .upgrade()
                        .is_some_and(|role| role.permits_commit(commit))
                {
                    let _ = self.mutate_surfaces(|t| t.retire_passive_shell_root(id));
                    return false;
                }
                binding.requested.set(Some(commit));
                true
            }
            Err(err) => {
                if let Some(owner) = binding.passive_shell.as_ref().and_then(Weak::upgrade) {
                    owner.mark_retired();
                }
                binding.error(err);
                if binding.passive_shell.is_some() {
                    let _ = self.mutate_surfaces(|t| t.retire_passive_shell_root(id));
                }
                false
            }
        }
    }
}

#[cfg(test)]
mod passive_availability_loss_tests {
    use super::*;

    #[test]
    fn terminal_loss_distinguishes_original_registration_from_host_loss() {
        assert_eq!(PassiveAvailabilityLoss::classify(true, true), None);
        assert_eq!(
            PassiveAvailabilityLoss::classify(true, false),
            Some(PassiveAvailabilityLoss::HostUnavailable)
        );
        assert_eq!(
            PassiveAvailabilityLoss::classify(false, true),
            Some(PassiveAvailabilityLoss::OriginalOwnerOrPublisher)
        );
        assert_eq!(
            PassiveAvailabilityLoss::classify(false, false),
            Some(PassiveAvailabilityLoss::OriginalOwnerOrPublisher)
        );
    }
}
