//! Typed passive lifecycle on the existing native session/root owner.
//! This module does not register a global or start a host. The typed
//! observation children reuse the current existing service owners.
//! The manager stays unavailable until the complete host and operation lifecycle is ready.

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

use super::ProtocolState;
use crate::wayland::privileged_client::{PrivilegeGate, ShellComponent, UnifiedHostObservation};
use protocol::{
    lawn_dock_role_v1 as dock, lawn_panel_role_v1 as panel,
    lawn_shell_dock_task_factory_v1 as task_factory, lawn_shell_role_manager_v1 as manager,
};
use std::cell::Cell;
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

/// The resource and actual supervised connection are one lifetime. The
/// observed session epoch never crosses the wire and grants no component
/// operation. A new manager cannot inherit this object's scope.
pub(super) struct ManagerBinding {
    resource: WlWeak<manager::LawnShellRoleManagerV1>,
    host: UnifiedHostObservation,
    scope: Cell<Option<HostScope>>,
}

impl ManagerBinding {
    pub(super) fn new(
        resource: &manager::LawnShellRoleManagerV1,
        host: UnifiedHostObservation,
    ) -> Self {
        Self {
            resource: resource.downgrade(),
            host,
            scope: Cell::new(None),
        }
    }

    pub(super) fn id(&self) -> ObjectId {
        self.resource.id()
    }

    pub(super) fn host_live(&self) -> bool {
        self.host.is_current()
    }

    pub(super) fn live(&self) -> bool {
        self.host_live()
            && self
                .resource
                .upgrade()
                .ok()
                .and_then(|r| r.client())
                .is_some_and(|client| self.host.matches(&client))
            && self.scope.get() != Some(HostScope::Retired)
    }

    pub(super) fn current(&self, client: &Client, epoch: u64) -> bool {
        self.live()
            && self.host.matches(client)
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

impl RoleWire {
    pub(super) fn component(&self) -> ShellComponent {
        match self {
            Self::Panel(_) => ShellComponent::Panel,
            Self::Dock(_) => ShellComponent::Dock,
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

/// No constructor or create_global in this slice. Visibility is restricted
/// to the existing verified host even when a later complete owner registers
/// the actual manager; binding is never a component grant.
pub(super) struct GlobalData(PrivilegeGate);

impl GlobalDispatch<manager::LawnShellRoleManagerV1, GlobalData> for ProtocolState {
    fn can_view(client: Client, data: &GlobalData) -> bool {
        data.0.is_supervised_unified_host(&client)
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
        if !data.0.is_supervised_unified_host(client)
            || !state.bind_passive_shell_manager(client, &resource)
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
        state.retire_passive_shell_role(&resource.id(), ShellComponent::Panel);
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
            dock::Request::GetPreviewManager { .. } => {
                resource.post_error(0u32, "unavailable passive Shell service");
            }
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &dock::LawnDockRoleV1, _: &()) {
        state.retire_passive_shell_role(&resource.id(), ShellComponent::Dock);
    }
}

// The version-3 typed factory exists independently of the legacy task
// global. No global is registered in this slice; binding alone would give
// neither data nor role permission.
pub(super) struct TaskFactoryData(PrivilegeGate);
struct TaskFactoryBinding(Option<UnifiedHostObservation>);

impl GlobalDispatch<task_factory::LawnShellDockTaskFactoryV1, TaskFactoryData> for ProtocolState {
    fn can_view(client: Client, data: &TaskFactoryData) -> bool {
        data.0.is_supervised_unified_host(&client)
    }
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        new: New<task_factory::LawnShellDockTaskFactoryV1>,
        data: &TaskFactoryData,
        init: &mut DataInit<'_, Self>,
    ) {
        let host = data.0.observe_supervised_unified_host(client);
        init.init(new, TaskFactoryBinding(host));
    }
}

impl Dispatch<task_factory::LawnShellDockTaskFactoryV1, TaskFactoryBinding> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &task_factory::LawnShellDockTaskFactoryV1,
        request: task_factory::Request,
        binding: &TaskFactoryBinding,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            task_factory::Request::Destroy => {}
            task_factory::Request::GetTaskManager { role, id } => {
                if resource.version() != 3
                    || !binding.0.as_ref().is_some_and(|host| host.matches(client))
                    || !role.client().is_some_and(|owner| owner.id() == client.id())
                {
                    resource.post_error(0u32, "unavailable scoped Dock task factory");
                    return;
                }
                state.bind_scoped_dock_task_manager(client, &role.id(), id, init);
            }
        }
    }
}
