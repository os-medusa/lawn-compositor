//! Typed passive lifecycle on the existing native session/root owner.
//! The typed observation children reuse the current existing service owners.
//! Availability belongs solely to an already verified original native host
//! and its current passive session owner, not to an ordinary client or action grant.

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
    use crate::wayland::protocols::{
        foreign_toplevel_list::{dock_preview_protocol::*, task_protocol::*},
        global_menu::protocol::*,
        panel_appearance::protocol::*,
        status_host::protocol::*,
    };
    use wayland_protocols::ext::foreign_toplevel_list::v1::server::*;
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use crate::wayland::protocols::{
            foreign_toplevel_list::{
                dock_preview_protocol::__interfaces::*, task_protocol::__interfaces::*,
            },
            global_menu::protocol::__interfaces::*,
            panel_appearance::protocol::__interfaces::*,
            status_host::protocol::__interfaces::*,
        };
        use wayland_protocols::ext::foreign_toplevel_list::v1::server::__interfaces::*;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/lawn-shell-role-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/lawn-shell-role-v1.xml");
}

use super::{
    ProtocolState, layer_shell::PassiveAvailabilityLoss, shell_surface_policy::SurfaceProfile,
};
use crate::wayland::privileged_client::UnifiedHostObservation;
use protocol::{
    lawn_dock_role_v1 as dock, lawn_panel_role_v1 as panel,
    lawn_shell_dock_task_factory_v1 as task_factory,
    lawn_shell_panel_observation_factory_v1 as panel_factory,
    lawn_shell_role_manager_v1 as manager,
};
use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, ObjectId},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HostScope {
    Inactive,
    Current(u64),
    Retired,
}

/// A negative lifetime fence, independent of the native host proof.
/// It can only retire an existing registration, never make a host trusted.
#[derive(Default)]
struct RegistrationRetirement(AtomicU8);
impl RegistrationRetirement {
    // The first irreversible disposition wins. No later native sample or
    // voluntary teardown can reclassify the original terminal observation.
    const LIVE: u8 = 0;
    const VOLUNTARY: u8 = 1;
    const ORIGINAL_UNAVAILABLE: u8 = 2;
    const HOST_UNAVAILABLE: u8 = 3;

    fn retire(&self, loss: Option<PassiveAvailabilityLoss>) {
        let disposition = match loss {
            None => Self::VOLUNTARY,
            Some(PassiveAvailabilityLoss::OriginalOwnerOrPublisher) => Self::ORIGINAL_UNAVAILABLE,
            Some(PassiveAvailabilityLoss::HostUnavailable) => Self::HOST_UNAVAILABLE,
        };
        let _ =
            self.0
                .compare_exchange(Self::LIVE, disposition, Ordering::AcqRel, Ordering::Acquire);
    }

    fn retired(&self) -> bool {
        self.0.load(Ordering::Acquire) != Self::LIVE
    }

    fn loss(&self) -> Option<PassiveAvailabilityLoss> {
        match self.0.load(Ordering::Acquire) {
            Self::ORIGINAL_UNAVAILABLE => Some(PassiveAvailabilityLoss::OriginalOwnerOrPublisher),
            Self::HOST_UNAVAILABLE => Some(PassiveAvailabilityLoss::HostUnavailable),
            _ => None,
        }
    }
}

/// The original verified connection, observed without retaining its lease.
/// Registration retirement narrows that existing proof and never replaces it.
pub(super) struct PassiveHostAvailability {
    host: UnifiedHostObservation,
    retirement: RegistrationRetirement,
}
impl PassiveHostAvailability {
    pub(super) fn new(host: UnifiedHostObservation) -> Self {
        Self {
            host,
            retirement: Default::default(),
        }
    }
    pub(super) fn host_live(&self) -> bool {
        self.host.is_current()
    }
    pub(super) fn retired(&self) -> bool {
        self.retirement.retired()
    }
    /// Sample the original owner/publisher and actual host observation once.
    /// An unavailable proof is terminal, not evidence that the process died.
    pub(super) fn current_with_original(&self, original_current: bool) -> bool {
        if self.retired() {
            return false;
        }
        if let Some(loss) = PassiveAvailabilityLoss::classify(
            original_current,
            original_current && self.host_live(),
        ) {
            self.retirement.retire(Some(loss));
            return false;
        }
        !self.retired()
    }

    pub(super) fn matches(&self, client: &Client) -> bool {
        !self.retired() && self.host.matches(client) && !self.retired()
    }

    /// Only used with the stored, already admitted manager's actual native
    /// resource client, not an arbitrary registry view or request client.
    fn matches_bound_resource(&self, client: &Client) -> bool {
        if self.retired() {
            return false;
        }
        if !self.host.matches(client) {
            self.retirement
                .retire(Some(PassiveAvailabilityLoss::HostUnavailable));
            return false;
        }
        !self.retired()
    }

    pub(super) fn terminal_loss(&self) -> Option<PassiveAvailabilityLoss> {
        self.retirement.loss()
    }

    pub(super) fn retire(&self) {
        self.retirement.retire(None);
    }
}

/// The resource and original exact registration are one lifetime. The
/// observed session epoch never crosses the wire and grants no component
/// operation. A replacement manager cannot inherit this object's scope.
pub(super) struct ManagerBinding {
    resource: WlWeak<manager::LawnShellRoleManagerV1>,
    availability: Arc<PassiveHostAvailability>,
    scope: Cell<Option<HostScope>>,
}

impl ManagerBinding {
    pub(super) fn new(
        resource: &manager::LawnShellRoleManagerV1,
        availability: Arc<PassiveHostAvailability>,
    ) -> Self {
        Self {
            resource: resource.downgrade(),
            availability,
            scope: Cell::new(None),
        }
    }

    pub(super) fn id(&self) -> ObjectId {
        self.resource.id()
    }

    pub(super) fn host_live(&self) -> bool {
        self.availability.host_live()
    }

    pub(super) fn availability(&self) -> &Arc<PassiveHostAvailability> {
        &self.availability
    }

    pub(super) fn live(&self) -> bool {
        self.scope.get() != Some(HostScope::Retired)
            && self
                .resource
                .upgrade()
                .ok()
                .and_then(|r| r.client())
                .is_some_and(|client| self.availability.matches_bound_resource(&client))
    }

    pub(super) fn current(&self, client: &Client, epoch: u64) -> bool {
        self.live()
            && self.availability.matches(client)
            && self.scope.get() == Some(HostScope::Current(epoch))
    }

    /// The resource destructor has no live peer to notify. Mark its
    /// scope terminal before its owner withdraws all associations.
    pub(super) fn mark_destroyed(&self) {
        self.scope.set(Some(HostScope::Retired));
    }

    /// The session owner has already marked every superseded role stale
    /// before calling this. There is no scope resurrection on this resource.
    pub(super) fn publish(&self, next: HostScope) {
        let old = self.scope.get();
        if old == Some(next) || old == Some(HostScope::Retired) {
            return;
        }
        self.scope.set(Some(next));
        let Ok(resource) = self.resource.upgrade() else {
            self.scope.set(Some(HostScope::Retired));
            return;
        };
        match next {
            HostScope::Retired => resource.retired(),
            HostScope::Inactive => resource.host_inactive(),
            HostScope::Current(_) => {
                // Even if several actual session changes were observed in
                // one turn, delimit the replacement scope explicitly.
                if matches!(old, Some(HostScope::Current(_))) {
                    resource.host_inactive();
                }
                resource.host_current();
            }
        }
    }
}

/// A restricted role observation; these weak resources are neither the
/// existing service transports nor permissions to create them.
#[derive(Clone)]
pub(super) enum RoleWire {
    Panel(WlWeak<panel::LawnPanelRoleV1>),
    Dock(WlWeak<dock::LawnDockRoleV1>),
}

/// Data scope of the existing typed observation wire. It does not
/// describe or select a native surface's placement or commit policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DataScope {
    PanelObservations,
    DockInventory,
}

impl RoleWire {
    pub(super) fn data_scope(&self) -> DataScope {
        match self {
            Self::Panel(_) => DataScope::PanelObservations,
            Self::Dock(_) => DataScope::DockInventory,
        }
    }

    pub(super) fn id(&self) -> ObjectId {
        match self {
            Self::Panel(role) => role.id(),
            Self::Dock(role) => role.id(),
        }
    }

    pub(super) fn live(&self, client: &Client) -> bool {
        let actual = match self {
            Self::Panel(role) => role.upgrade().ok().and_then(|r| r.client()),
            Self::Dock(role) => role.upgrade().ok().and_then(|r| r.client()),
        };
        actual.is_some_and(|actual| actual.id() == client.id())
    }

    pub(super) fn accepted(&self) {
        match self {
            Self::Panel(role) => {
                if let Ok(role) = role.upgrade() {
                    role.accepted();
                }
            }
            Self::Dock(role) => {
                if let Ok(role) = role.upgrade() {
                    role.accepted();
                }
            }
        }
    }

    pub(super) fn revoked(&self) {
        match self {
            Self::Panel(role) => {
                if let Ok(role) = role.upgrade() {
                    role.revoked();
                }
            }
            Self::Dock(role) => {
                if let Ok(role) = role.upgrade() {
                    role.revoked();
                }
            }
        }
    }
}

/// Visibility is restricted to the one original verified host registration,
/// not merely a later host sharing the same native session gate.
pub(super) struct GlobalData(pub(super) Arc<PassiveHostAvailability>);

impl GlobalDispatch<manager::LawnShellRoleManagerV1, GlobalData> for ProtocolState {
    fn can_view(client: Client, data: &GlobalData) -> bool {
        data.0.matches(&client)
    }

    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        new: New<manager::LawnShellRoleManagerV1>,
        data: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        let resource = init.init(new, ());
        if !data.0.matches(client) || !state.bind_passive_shell_manager(client, &resource, &data.0)
        {
            resource.retired();
        }
    }
}

impl Dispatch<manager::LawnShellRoleManagerV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &manager::LawnShellRoleManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::PreparePanelRole { id, root, output } => {
                let role = init.init(id, ());
                state.prepare_passive_shell_root(
                    client,
                    resource,
                    RoleWire::Panel(role.downgrade()),
                    SurfaceProfile::SelectedTopOverlay,
                    &root,
                    &output,
                );
            }
            manager::Request::PrepareDockRole { id, root, output } => {
                let role = init.init(id, ());
                state.prepare_passive_shell_root(
                    client,
                    resource,
                    RoleWire::Dock(role.downgrade()),
                    SurfaceProfile::PrimaryEdgeOverlay,
                    &root,
                    &output,
                );
            }
            manager::Request::Destroy => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _: ClientId,
        resource: &manager::LawnShellRoleManagerV1,
        _: &(),
    ) {
        state.retire_passive_shell_manager(&resource.id());
    }
}

// Fixed-interface new_id inherits the parent's negotiated version. Keep
// the existing manager, Panel, Dock and unrelated fixed children at v1.
// Only this typed scoped factory can request the two optional v2 readers.
pub(super) const LEGACY_PANEL_OBSERVATION_VERSION: u32 = 1;
pub(super) const OPTIONAL_PANEL_OBSERVATION_VERSION: u32 = 2;

pub(super) fn optional_panel_observation(version: u32) -> bool {
    version == OPTIONAL_PANEL_OBSERVATION_VERSION
}

/// A factory binding is valid only for the registration that advertised it.
struct ObservationFactoryBinding(Option<Arc<PassiveHostAvailability>>);

impl ObservationFactoryBinding {
    fn new(state: &ProtocolState, data: &GlobalData, client: &Client) -> Self {
        Self(
            (data.0.matches(client) && state.passive_availability_current(&data.0))
                .then(|| data.0.clone()),
        )
    }

    fn current(&self, state: &ProtocolState, client: &Client) -> bool {
        self.0.as_ref().is_some_and(|original| {
            original.matches(client) && state.passive_availability_current(original)
        })
    }
}

impl GlobalDispatch<panel_factory::LawnShellPanelObservationFactoryV1, GlobalData>
    for ProtocolState
{
    fn can_view(client: Client, data: &GlobalData) -> bool {
        data.0.matches(&client)
    }

    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        new: New<panel_factory::LawnShellPanelObservationFactoryV1>,
        data: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        // No data or role effect at bind. A retired registration cannot be
        // exchanged for a successor, even when the client identity repeats.
        init.init(new, ObservationFactoryBinding::new(state, data, client));
    }
}

impl Dispatch<panel_factory::LawnShellPanelObservationFactoryV1, ObservationFactoryBinding>
    for ProtocolState
{
    fn request(
        state: &mut Self,
        client: &Client,
        factory: &panel_factory::LawnShellPanelObservationFactoryV1,
        request: panel_factory::Request,
        binding: &ObservationFactoryBinding,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        // The exact existing role consumer still checks accepted mapping,
        // actual root/output/session and runtime owner. An invalid or stale
        // request is only an inert unavailable child, never an observation.
        let role_for = |role: &panel::LawnPanelRoleV1| {
            (optional_panel_observation(factory.version())
                && binding.current(state, client)
                && role.client().is_some_and(|owner| owner.id() == client.id()))
            .then(|| state.panel_appearance_role(&role.id()))
            .flatten()
        };
        match request {
            panel_factory::Request::Destroy => {}
            panel_factory::Request::GetAppearance { role, id } => {
                let role = role_for(&role);
                super::panel_appearance::bind_optional_role(state, client, role, id, init);
            }
            panel_factory::Request::GetGlobalMenu { role, id } => {
                let role = role_for(&role);
                super::global_menu::bind_optional_role(state, client, role, id, init);
            }
        }
    }
}

// Unimplemented child constructors must not create a service. Posting a
// terminal protocol error on the parent consumes an unsupported new_id
// without ever dispatching or creating an existing service child. The
// pinned wayland-backend accepts no object data after protocol error in
// both its Rust and libwayland server backends.
impl Dispatch<panel::LawnPanelRoleV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &panel::LawnPanelRoleV1,
        request: panel::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            panel::Request::Destroy => {}
            panel::Request::GetAppearance { id } => {
                let bound = state
                    .panel_appearance
                    .upgrade()
                    .zip(state.panel_appearance_role(&resource.id()))
                    .is_some_and(|(runtime, role)| runtime.bind_role(client, &role, id, init));
                if !bound {
                    resource.post_error(
                        0u32,
                        "Panel appearance requires a current mapped Panel role",
                    );
                }
            }
            panel::Request::GetGlobalMenu { id } => {
                let bound = state
                    .global_menu
                    .upgrade()
                    .zip(state.panel_appearance_role(&resource.id()))
                    .is_some_and(|(runtime, role)| {
                        runtime.bind_role(client, &role, id, &state.surfaces, init)
                    });
                if !bound {
                    resource.post_error(
                        0u32,
                        "Panel menu requires a current mapped Panel role and available service",
                    );
                }
            }
            panel::Request::GetStatusHost { id } => {
                let child = init.init(id, ());
                let role = state.panel_appearance_role(&resource.id());
                state.bind_passive_status_host(client, role, &child);
            }
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &panel::LawnPanelRoleV1, _: &()) {
        state.retire_passive_shell_role(&resource.id(), DataScope::PanelObservations);
    }
}

impl Dispatch<dock::LawnDockRoleV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &dock::LawnDockRoleV1,
        request: dock::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            dock::Request::Destroy => {}
            dock::Request::GetToplevelList { id } => {
                state.bind_scoped_dock_list(client, &resource.id(), id, init);
            }
            dock::Request::GetPreviewManager { id } => {
                // Construct an unavailable reader; a missing optional feature must not disconnect Shell.
                Self::bind_unavailable_preview(id, init);
            }
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &dock::LawnDockRoleV1, _: &()) {
        state.retire_passive_shell_role(&resource.id(), DataScope::DockInventory);
    }
}

// Keep the legacy task global separate. A new scoped manager extends only
// the original accepted Dock's existing list and has read-only dispatch.
pub(super) const DOCK_ROSTER_VERSION: u32 = 3;

impl GlobalDispatch<task_factory::LawnShellDockTaskFactoryV1, GlobalData> for ProtocolState {
    fn can_view(client: Client, data: &GlobalData) -> bool {
        data.0.matches(&client)
    }
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        new: New<task_factory::LawnShellDockTaskFactoryV1>,
        data: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(new, ObservationFactoryBinding::new(state, data, client));
    }
}

impl Dispatch<task_factory::LawnShellDockTaskFactoryV1, ObservationFactoryBinding>
    for ProtocolState
{
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &task_factory::LawnShellDockTaskFactoryV1,
        request: task_factory::Request,
        binding: &ObservationFactoryBinding,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            task_factory::Request::Destroy => {}
            task_factory::Request::GetTaskManager { role, id } => {
                let role_id = (resource.version() == DOCK_ROSTER_VERSION
                    && binding.current(state, client)
                    && role.client().is_some_and(|owner| owner.id() == client.id()))
                .then(|| role.id());
                state.bind_scoped_dock_task_manager(client, role_id.as_ref(), id, init);
            }
        }
    }
}

#[cfg(test)]
mod passive_availability_tests {
    use super::*;

    #[test]
    fn optional_panel_factory_negotiates_only_the_two_existing_readers() {
        use crate::wayland::protocols::{
            global_menu::protocol::cutefish_global_menu_v1::CutefishGlobalMenuV1,
            panel_appearance::protocol::cutefish_panel_appearance_v1::CutefishPanelAppearanceV1,
        };
        let factory = panel_factory::LawnShellPanelObservationFactoryV1::interface();
        assert_eq!(factory.version, OPTIONAL_PANEL_OBSERVATION_VERSION);
        assert!(factory.events.is_empty());
        assert_eq!(factory.requests.len(), 3);
        assert_eq!(factory.requests[0].name, "destroy");
        assert!(factory.requests[0].is_destructor);
        assert_eq!(factory.requests[0].since, LEGACY_PANEL_OBSERVATION_VERSION);
        for (request, name, child) in [
            (
                &factory.requests[1],
                "get_appearance",
                CutefishPanelAppearanceV1::interface(),
            ),
            (
                &factory.requests[2],
                "get_global_menu",
                CutefishGlobalMenuV1::interface(),
            ),
        ] {
            assert_eq!(request.name, name);
            assert_eq!(request.since, OPTIONAL_PANEL_OBSERVATION_VERSION);
            assert_eq!(request.signature.len(), 2);
            assert_eq!(request.arg_interfaces.len(), 1);
            assert_eq!(
                request.arg_interfaces[0].name,
                panel::LawnPanelRoleV1::interface().name
            );
            assert_eq!(request.child_interface.map(|i| i.name), Some(child.name));
            assert_eq!(child.version, OPTIONAL_PANEL_OBSERVATION_VERSION);
        }
        // The fixed-v1 manager and both role objects do not propagate a
        // new version into unrelated inventory, preview or status children.
        assert_eq!(manager::LawnShellRoleManagerV1::interface().version, 1);
        assert_eq!(panel::LawnPanelRoleV1::interface().version, 1);
        assert_eq!(dock::LawnDockRoleV1::interface().version, 1);
        assert!(!optional_panel_observation(
            LEGACY_PANEL_OBSERVATION_VERSION
        ));
        assert!(optional_panel_observation(
            OPTIONAL_PANEL_OBSERVATION_VERSION
        ));
        assert!(!optional_panel_observation(3));
    }

    #[test]
    fn optional_panel_unavailable_is_appended_without_changing_legacy_wire() {
        use crate::wayland::protocols::{
            global_menu::protocol::cutefish_global_menu_v1::CutefishGlobalMenuV1,
            panel_appearance::protocol::cutefish_panel_appearance_v1::CutefishPanelAppearanceV1,
        };
        for (interface, names) in [
            (
                CutefishPanelAppearanceV1::interface(),
                &["state", "done"][..],
            ),
            (
                CutefishGlobalMenuV1::interface(),
                &["begin", "item", "done", "activation_requested"][..],
            ),
        ] {
            assert_eq!(interface.events.len(), names.len() + 1);
            assert!(
                interface.events[..names.len()]
                    .iter()
                    .zip(names)
                    .all(|(event, name)| {
                        event.name == *name && event.since == LEGACY_PANEL_OBSERVATION_VERSION
                    })
            );
            let unavailable = &interface.events[names.len()];
            assert_eq!(unavailable.name, "unavailable");
            assert_eq!(unavailable.since, OPTIONAL_PANEL_OBSERVATION_VERSION);
            assert!(unavailable.signature.is_empty() && unavailable.child_interface.is_none());
            assert!(
                interface
                    .requests
                    .iter()
                    .all(|request| request.since == LEGACY_PANEL_OBSERVATION_VERSION)
            );
        }
        // No new scoped actions are introduced by either interface.
        assert_eq!(CutefishPanelAppearanceV1::interface().requests.len(), 1);
        assert_eq!(
            CutefishGlobalMenuV1::interface()
                .requests
                .iter()
                .map(|r| r.name)
                .collect::<Vec<_>>(),
            ["destroy", "open", "close", "activate"]
        );
    }

    #[test]
    fn registration_retirement_is_terminal_and_local_to_its_owner() {
        let original = RegistrationRetirement::default();
        let replacement = RegistrationRetirement::default();
        original.retire(None);
        original.retire(Some(PassiveAvailabilityLoss::HostUnavailable));
        assert!(original.retired());
        assert_eq!(original.loss(), None);
        assert!(!replacement.retired());
    }

    #[test]
    fn first_native_unavailability_disposition_is_never_reclassified() {
        let host_unavailable = RegistrationRetirement::default();
        host_unavailable.retire(Some(PassiveAvailabilityLoss::HostUnavailable));
        // A later owner sample or voluntary drop cannot discard the exact
        // first terminal reason, even if a later native read is available.
        host_unavailable.retire(Some(PassiveAvailabilityLoss::OriginalOwnerOrPublisher));
        host_unavailable.retire(None);
        assert!(host_unavailable.retired());
        assert_eq!(
            host_unavailable.loss(),
            Some(PassiveAvailabilityLoss::HostUnavailable)
        );

        let owner_unavailable = RegistrationRetirement::default();
        owner_unavailable.retire(Some(PassiveAvailabilityLoss::OriginalOwnerOrPublisher));
        owner_unavailable.retire(Some(PassiveAvailabilityLoss::HostUnavailable));
        assert_eq!(
            owner_unavailable.loss(),
            Some(PassiveAvailabilityLoss::OriginalOwnerOrPublisher)
        );
    }
}
