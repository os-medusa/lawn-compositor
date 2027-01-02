//! Trusted external Panel consumer. Producer protocol and surface ownership
//! remain untouched. No app-id, namespace or caller-provided surface IDs.
use super::{
    ProtocolState,
    layer_shell::{LayerSurface, PassiveShellAssociation},
    wl_output::OutputId,
};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceId},
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
    wayland::{
        privileged_client::{PrivilegeGate, ShellComponent},
        server::Server,
    },
    wm::status_items::StatusItems,
};
use lawn_toolkit::base::{geometry::Rect, signal::Subscription};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    rc::{Rc, Weak},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId},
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
    use super::super::layer_shell::protocol::*;
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use super::super::super::layer_shell::protocol::__interfaces::*;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/lawn-status-host-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/lawn-status-host-v1.xml");
}
use protocol::{lawn_status_host_manager_v1 as manager, lawn_status_host_v1 as host};
#[derive(Clone)]
pub struct GlobalData(PrivilegeGate);
pub struct StatusHostRegistry {
    this: Weak<Self>,
    gate: PrivilegeGate,
    items: Rc<StatusItems>,
    dispatcher: SurfaceDispatcher,
    session: Rc<SessionController>,
    server: Weak<Server<ProtocolState>>,
    active: RefCell<Weak<StatusHost>>,
    observer: Cell<Option<SessionObserverId>>,
    appearance: RefCell<Weak<crate::core::wallpaper_runtime::WallpaperRuntime>>,
    appearance_subscription: RefCell<Option<Subscription>>,
    stopped: Cell<bool>,
}
impl StatusHostRegistry {
    fn allowed(&self, client: &Client, epoch: Option<u64>) -> bool {
        !self.stopped.get()
            && self.session.allows_supervised_shell()
            && epoch.is_none_or(|v| v == self.session.transition_epoch())
            && self.gate.is_supervised_shell(client, ShellComponent::Panel)
    }
    /// The canonical registry's actual WM/session and the original accepted
    /// Panel role must agree. A Unified connection alone is not a status SDK
    /// client or permission to place compositor-owned status items.
    fn scoped_output(&self, role: &PassiveShellAssociation, client: &Client) -> Option<OutputId> {
        if self.stopped.get() {
            return None;
        }
        let (output, windows) = role.panel_appearance_context(client, &self.session)?;
        Rc::ptr_eq(&windows, &self.items.manager()?).then_some(output)
    }

    pub fn follow_appearance(
        self: &Rc<Self>,
        owner: &Rc<crate::core::wallpaper_runtime::WallpaperRuntime>,
    ) {
        self.appearance.replace(Rc::downgrade(owner));
        let weak = Rc::downgrade(self);
        self.appearance_subscription
            .replace(Some(owner.panel_appearance_changed.connect(move |_| {
                if let Some(registry) = weak.upgrade() {
                    registry.sync_appearance();
                }
            })));
        self.sync_appearance();
    }
    fn sync_appearance(&self) {
        let Some(host) = self.active.borrow().upgrade().filter(|host| host.allowed()) else {
            return;
        };
        // The scoped passive metadata reader never changes producer
        // appearance, configure extent, bar ownership or layout.
        let Some((layer, _, _)) = host.scope.legacy() else {
            return;
        };
        let Some(name) = layer.upgrade().and_then(|l| l.status_host_output()) else {
            return;
        };
        if let Some((_, appearance)) = self
            .appearance
            .borrow()
            .upgrade()
            .and_then(|owner| owner.panel_appearance(&name))
        {
            self.items.set_appearance(
                appearance.look.light_contents,
                crate::shell::menubar::bar_item::text_color(appearance.look.light_contents).argb(),
            );
        }
    }
    pub fn shutdown(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.appearance_subscription.borrow_mut().take();
        let active = self.active.borrow().upgrade();
        if let Some(active) = active {
            active.revoke();
        }
        if let Some(id) = self.observer.take() {
            self.session.remove_observer(id);
        }
    }
    fn check_epoch(&self) {
        let active = self.active.borrow().upgrade();
        if let Some(active) = active {
            if !active.allowed() {
                active.revoke_admission();
            }
        }
    }
    fn refresh_admission(&self, epoch: u64) {
        if self.stopped.get()
            || !self.session.allows_supervised_shell()
            || epoch != self.session.transition_epoch()
        {
            return;
        }
        let appearance = self.appearance.borrow().upgrade();
        if let Some(appearance) = appearance {
            appearance.refresh_panel_admission(epoch);
        }
    }
}
impl SessionObserver for StatusHostRegistry {
    fn on_session_state_changed(&self, _: SessionState) {
        self.check_epoch();
    }
    fn on_session_sleeping_changed(&self, _: bool) {
        self.check_epoch();
    }
    fn on_session_seat_active_changed(&self, _: bool) {
        self.check_epoch();
    }
    fn on_session_outputs_changed(&self) {
        self.check_epoch();
        // A legitimate output/admission change also permits a previous
        // denied host to retry. Wait behind any old lease's queued detach,
        // including retirement already triggered by the layer unmapping.
        let weak = self.this.clone();
        self.dispatcher.mutate_when_idle(move |_| {
            if let Some(registry) = weak.upgrade()
                && registry.active.borrow().ptr_eq(&Weak::new())
            {
                registry.refresh_admission(registry.session.transition_epoch());
            }
        });
    }
}
#[derive(Clone, Debug, PartialEq)]
struct Row {
    id: u32,
    desired_width: i32,
    rect: Rect,
    highlighted: bool,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HostAccess {
    Legacy,
    Passive,
}
impl HostAccess {
    fn permits_area(self) -> bool {
        self == Self::Legacy
    }

    fn project(self, id: u32, desired_width: i32, rect: Rect, highlighted: bool) -> Row {
        let rect = if self.permits_area() {
            rect
        } else {
            Rect::default()
        };
        Row {
            id,
            desired_width,
            rect,
            highlighted: !rect.is_empty() && highlighted,
        }
    }
}

enum HostScope {
    Legacy {
        layer: Weak<LayerSurface>,
        root: SurfaceId,
        epoch: u64,
    },
    Passive {
        role: Weak<PassiveShellAssociation>,
        output: OutputId,
    },
}
impl HostScope {
    fn access(&self) -> HostAccess {
        match self {
            Self::Legacy { .. } => HostAccess::Legacy,
            Self::Passive { .. } => HostAccess::Passive,
        }
    }

    fn legacy(&self) -> Option<(&Weak<LayerSurface>, SurfaceId, u64)> {
        match self {
            Self::Legacy { layer, root, epoch } => Some((layer, *root, *epoch)),
            Self::Passive { .. } => None,
        }
    }
}

pub struct StatusHost {
    this: Weak<Self>,
    registry: Weak<StatusHostRegistry>,
    scope: HostScope,
    resource: WlWeak<host::LawnStatusHostV1>,
    retired: Cell<bool>,
    has_area: Cell<bool>,
    ids: RefCell<BTreeMap<SurfaceId, u32>>,
    next_id: Cell<u32>,
    revision: Cell<u32>,
    last: RefCell<Option<Vec<Row>>>,
    subscriptions: RefCell<Vec<Subscription>>,
}
impl StatusHost {
    fn new(
        registry: &Rc<StatusHostRegistry>,
        layer: &Rc<LayerSurface>,
        root: SurfaceId,
        resource: &host::LawnStatusHostV1,
    ) -> Rc<Self> {
        Self::new_with_scope(
            registry,
            HostScope::Legacy {
                layer: Rc::downgrade(layer),
                root,
                epoch: registry.session.transition_epoch(),
            },
            resource,
        )
    }

    fn new_passive(
        registry: &Rc<StatusHostRegistry>,
        role: &Rc<PassiveShellAssociation>,
        output: OutputId,
        resource: &host::LawnStatusHostV1,
    ) -> Rc<Self> {
        Self::new_with_scope(
            registry,
            HostScope::Passive {
                role: Rc::downgrade(role),
                output,
            },
            resource,
        )
    }

    fn new_with_scope(
        registry: &Rc<StatusHostRegistry>,
        scope: HostScope,
        resource: &host::LawnStatusHostV1,
    ) -> Rc<Self> {
        let this = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            registry: Rc::downgrade(registry),
            scope,
            resource: resource.downgrade(),
            retired: Cell::new(false),
            has_area: Cell::new(false),
            ids: Default::default(),
            next_id: Cell::new(0),
            revision: Cell::new(0),
            last: Default::default(),
            subscriptions: Default::default(),
        });
        let weak = Rc::downgrade(&this);
        this.subscriptions
            .borrow_mut()
            .push(registry.items.changed.connect(move |_| {
                if let Some(this) = weak.upgrade().filter(|host| !host.has_area.get()) {
                    this.snapshot();
                }
            }));
        let weak = Rc::downgrade(&this);
        this.subscriptions
            .borrow_mut()
            .push(registry.items.external_layout_changed.connect(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.snapshot();
                }
            }));
        let weak = Rc::downgrade(&this);
        let retired = move |_| {
            if let Some(this) = weak.upgrade() {
                this.revoke();
            }
        };
        let retirement = match &this.scope {
            HostScope::Legacy { layer, .. } => layer
                .upgrade()
                .map(|layer| layer.status_host_invalidated.connect(retired)),
            HostScope::Passive { role, .. } => {
                role.upgrade().map(|role| role.on_role_retired(retired))
            }
        };
        if let Some(retirement) = retirement {
            this.subscriptions.borrow_mut().push(retirement);
        } else {
            this.revoke();
        }
        this
    }

    fn allowed(&self) -> bool {
        if self.retired.get() {
            return false;
        }
        let Some((registry, client)) = self
            .registry
            .upgrade()
            .zip(self.resource.upgrade().ok().and_then(|r| r.client()))
        else {
            return false;
        };
        match &self.scope {
            HostScope::Legacy { layer, root, epoch } => {
                layer
                    .upgrade()
                    .and_then(|layer| layer.status_host_shell())
                    .is_some_and(|shell| shell.root_surface() == Some(*root))
                    && registry.allowed(&client, Some(*epoch))
            }
            HostScope::Passive { role, output } => {
                registry.active.borrow().ptr_eq(&self.this)
                    && role
                        .upgrade()
                        .is_some_and(|role| registry.scoped_output(&role, &client) == Some(*output))
            }
        }
    }
    fn flush(&self, resource: &host::LawnStatusHostV1) {
        if let Some((server, client)) = self
            .registry
            .upgrade()
            .and_then(|registry| registry.server.upgrade())
            .zip(resource.client())
        {
            let _ = server.flush_client(&client.id());
        }
    }
    fn snapshot(&self) {
        if !self.allowed() {
            self.revoke_admission();
            return;
        }
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        if let Some((_, root, _)) = self.scope.legacy()
            && (registry.items.external_host_surface() != Some(root)
                || self.has_area.get() && registry.items.external_bar_surface() != Some(root))
        {
            self.revoke();
            return;
        }
        let Ok(resource) = self.resource.upgrade() else {
            self.revoke();
            return;
        };
        let items = registry.items.items();
        // Assign only host-local IDs; never reuse one after item destruction.
        let mut rows = Vec::with_capacity(items.len());
        let mut ids = self.ids.borrow_mut();
        ids.retain(|id, _| items.iter().any(|item| item.surface() == Some(*id)));
        for item in items {
            let Some(surface) = item.surface() else {
                continue;
            };
            let id = if let Some(id) = ids.get(&surface) {
                *id
            } else {
                let Some(id) = self.next_id.get().checked_add(1) else {
                    drop(ids);
                    self.revoke();
                    return;
                };
                self.next_id.set(id);
                ids.insert(surface, id);
                id
            };
            let rect = if self.scope.access().permits_area()
                && self.has_area.get()
                && item.is_placed()
                && item.is_shown()
            {
                let p = item.position();
                Rect::new(p.x, p.y, item.width(), registry.items.height())
            } else {
                Rect::default()
            };
            // Passive consumers receive the owner's actual current desired
            // width, even zero before producer configuration. No fake slots.
            rows.push(self.scope.access().project(
                id,
                item.width(),
                rect,
                self.scope.access().permits_area() && item.is_highlighted(),
            ));
        }
        drop(ids);
        if self.last.borrow().as_ref() == Some(&rows) {
            return;
        }
        let Some(revision) = self.revision.get().checked_add(1) else {
            self.revoke();
            return;
        };
        self.revision.set(revision);
        resource.begin(revision);
        for row in &rows {
            let r = row.rect;
            resource.item(
                row.id,
                row.desired_width,
                r.x(),
                r.y(),
                r.width(),
                r.height(),
                u32::from(row.highlighted),
            );
        }
        resource.done(revision);
        self.last.replace(Some(rows));
        self.flush(&resource);
    }
    fn revoke(&self) {
        self.retire(None);
    }
    /// Only an otherwise authorized live host whose admission epoch changed
    /// can receive a fresh attempt revision. Invalid areas, dead connections
    /// and ordinary destruction do not schedule retries.
    fn revoke_admission(&self) {
        let Some((layer, root, old_epoch)) = self.scope.legacy() else {
            self.revoke();
            return;
        };
        let rebind = self.registry.upgrade().and_then(|registry| {
            let epoch = registry.session.transition_epoch();
            let client = self.resource.upgrade().ok()?.client()?;
            (epoch != old_epoch
                && registry.allowed(&client, Some(epoch))
                && layer
                    .upgrade()
                    .and_then(|layer| layer.status_host_shell())
                    .is_some_and(|shell| shell.root_surface() == Some(root)))
            .then_some(client)
        });
        self.retire(rebind);
    }
    fn retire(&self, rebind: Option<Client>) {
        if self.retired.replace(true) {
            return;
        }
        self.last.replace(None);
        self.ids.borrow_mut().clear();
        self.subscriptions.borrow_mut().clear();
        if let Ok(resource) = self.resource.upgrade() {
            resource.revoked();
            self.flush(&resource);
        }
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        let owner = self.this.clone();
        let Some((layer, root, old_epoch)) = self.scope.legacy() else {
            // A passive reader never owned the native bar. Release only
            // this exact metadata lease; no status scene or producer writes.
            if registry.active.borrow().ptr_eq(&owner) {
                registry.active.replace(Weak::new());
            }
            return;
        };
        let weak = Rc::downgrade(&registry);
        let layer = layer.clone();
        // Retain exclusive ownership through deferred teardown. A stale
        // destroy cannot clear a new lease for the same live layer surface.
        registry.dispatcher.mutate_when_idle(move |t| {
            if let Some(registry) = weak.upgrade() {
                if registry.active.borrow().ptr_eq(&owner) {
                    registry.items.detach_external_bar(t, root);
                    registry.active.replace(Weak::new());
                    // Publish only after the exact old lease releases its
                    // ownership. A second topology edge may have advanced
                    // the admission since revocation was queued. Read the
                    // latest live epoch, never revive an intermediate one.
                    let epoch = registry.session.transition_epoch();
                    if let Some(client) = rebind
                        && epoch != old_epoch
                        && registry.allowed(&client, Some(epoch))
                        && layer
                            .upgrade()
                            .and_then(|layer| layer.status_host_shell())
                            .is_some_and(|shell| shell.root_surface() == Some(root))
                    {
                        registry.refresh_admission(epoch);
                    }
                }
            }
        });
    }
}
pub fn create_status_host_global(
    server: &Rc<Server<ProtocolState>>,
    items: &Rc<StatusItems>,
    session: &Rc<SessionController>,
    gate: PrivilegeGate,
) -> io::Result<GlobalId> {
    let dispatcher = items
        .manager()
        .ok_or(io::ErrorKind::NotConnected)?
        .surface_dispatcher();
    let registry = Rc::new_cyclic(|weak| StatusHostRegistry {
        this: weak.clone(),
        gate: gate.clone(),
        items: items.clone(),
        dispatcher,
        session: session.clone(),
        server: Rc::downgrade(server),
        active: Default::default(),
        observer: Cell::new(None),
        appearance: RefCell::default(),
        appearance_subscription: RefCell::default(),
        stopped: Cell::new(false),
    });
    server.with_state_mut(|state| {
        if state.status_host_global.is_some() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        state.status_host_global = Some(registry.clone());
        Ok::<_, io::Error>(())
    })??;
    let observer: Rc<dyn SessionObserver> = registry.clone();
    registry.observer.set(Some(session.add_observer(&observer)));
    Ok(server
        .handle()
        .create_global::<ProtocolState, manager::LawnStatusHostManagerV1, _>(1, GlobalData(gate)))
}
impl GlobalDispatch<manager::LawnStatusHostManagerV1, GlobalData> for ProtocolState {
    fn can_view(client: Client, data: &GlobalData) -> bool {
        data.0.is_supervised_shell(&client, ShellComponent::Panel)
    }
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<manager::LawnStatusHostManagerV1>,
        data: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(new, data.clone());
    }
}
impl Dispatch<manager::LawnStatusHostManagerV1, GlobalData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &manager::LawnStatusHostManagerV1,
        request: manager::Request,
        _: &GlobalData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetHost { id, layer } = request {
            let resource = init.init(id, ());
            let Some(registry) = state
                .status_host_global
                .clone()
                .filter(|r| r.allowed(client, None) && r.active.borrow().ptr_eq(&Weak::new()))
            else {
                resource.revoked();
                return;
            };
            let Some(layer_binding) = state
                .layer_surfaces
                .get(&layer.id())
                .filter(|_| layer.client().is_some_and(|c| c.id() == client.id()))
                .cloned()
            else {
                resource.revoked();
                return;
            };
            let Some(shell) = layer_binding.status_host_shell() else {
                resource.revoked();
                return;
            };
            let Some(root) = shell.root_surface() else {
                resource.revoked();
                return;
            };
            let binding = StatusHost::new(&registry, &layer_binding, root, &resource);
            registry.active.replace(Rc::downgrade(&binding));
            registry.sync_appearance();
            state
                .status_host_bindings
                .insert(resource.id(), binding.clone());
            if state.mutate_surfaces(|tree| registry.items.prepare_external_host(tree, &shell))
                != Some(true)
            {
                binding.revoke();
                return;
            }
            // An empty snapshot is significant: later producer commits publish
            // their real desired widths before the consumer reserves any area.
            binding.snapshot();
        }
    }
}
impl ProtocolState {
    /// Bind only the current accepted, exact Panel role to the existing
    /// sole status metadata owner. Never call prepare_external_host here:
    /// that would set a native bar and configure producer surfaces.
    pub(super) fn bind_passive_status_host(
        &mut self,
        client: &Client,
        role: Option<Rc<PassiveShellAssociation>>,
        resource: &host::LawnStatusHostV1,
    ) {
        let Some((registry, role)) = self.status_host_global.clone().zip(role) else {
            resource.revoked();
            return;
        };
        let Some(output) = registry.scoped_output(&role, client) else {
            resource.revoked();
            return;
        };
        if !registry.active.borrow().ptr_eq(&Weak::new())
            || !resource
                .client()
                .is_some_and(|actual| actual.id() == client.id())
        {
            resource.revoked();
            return;
        }
        let binding = StatusHost::new_passive(&registry, &role, output, resource);
        if binding.retired.get() {
            return;
        }
        registry.active.replace(Rc::downgrade(&binding));
        self.status_host_bindings
            .insert(resource.id(), binding.clone());
        // Only actual current producer rows; no producer configure,
        // appearance change, placement or fake visible item geometry.
        binding.snapshot();
    }
}

impl Dispatch<host::LawnStatusHostV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &host::LawnStatusHostV1,
        request: host::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(binding) = state.status_host_bindings.get(&resource.id()).cloned() else {
            return;
        };
        if let host::Request::SetArea {
            x,
            y,
            width,
            height,
        } = request
        {
            // An accepted passive Panel has no area, input or native
            // placement authority. Keep the legacy action route separate.
            let Some((layer, _, _)) = binding.scope.legacy() else {
                binding.revoke();
                return;
            };
            if !binding.allowed() {
                binding.revoke_admission();
                return;
            }
            let Some((registry, shell)) = binding
                .registry
                .upgrade()
                .zip(layer.upgrade().and_then(|l| l.status_host_shell()))
            else {
                binding.revoke();
                return;
            };
            if width <= 0
                || height <= 0
                || x < 0
                || y < 0
                || x.checked_add(width).is_none()
                || y.checked_add(height).is_none()
            {
                binding.revoke();
                return;
            }
            // The layout signal may fire synchronously during bind; set the
            // intent first, then require successful exact host association.
            binding.has_area.set(true);
            if state.mutate_surfaces(|t| {
                registry
                    .items
                    .bind_external_bar(t, &shell, Rect::new(x, y, width, height))
            }) != Some(true)
            {
                binding.revoke();
                return;
            }
            registry.sync_appearance();
            binding.snapshot();
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &host::LawnStatusHostV1, _: &()) {
        if let Some(binding) = state.status_host_bindings.remove(&resource.id()) {
            binding.revoke();
        }
    }
}

#[cfg(test)]
mod passive_metadata_tests {
    use super::*;

    #[test]
    fn passive_projection_keeps_real_width_but_never_placement_or_highlight() {
        let placed = Rect::new(8, 1, 32, 24);
        let passive = HostAccess::Passive.project(1, 32, placed, true);
        assert_eq!(passive.id, 1);
        assert_eq!(passive.desired_width, 32);
        assert_eq!(passive.rect, Rect::default());
        assert!(!passive.highlighted);
        let unknown_width = HostAccess::Passive.project(2, 0, placed, true);
        assert_eq!(unknown_width.desired_width, 0);
        assert_eq!(unknown_width.rect, Rect::default());
        assert!(!unknown_width.highlighted);
    }

    #[test]
    fn legacy_area_projection_stays_separate_from_passive_metadata() {
        let placed = Rect::new(8, 1, 32, 24);
        assert!(HostAccess::Legacy.permits_area());
        assert!(!HostAccess::Passive.permits_area());
        let legacy = HostAccess::Legacy.project(1, 32, placed, true);
        assert_eq!(legacy.rect, placed);
        assert!(legacy.highlighted);
        assert!(
            !HostAccess::Legacy
                .project(1, 32, Rect::default(), true)
                .highlighted
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compositor::{fence_watch::SurfaceDispatcher, output::Output},
        core::main_loop::MainLoop,
        input::seat::Seat,
        scene::scene::Scene,
        wayland::{
            protocols::{
                ProtocolState,
                layer_shell::create_layer_shell_global,
                wl_compositor::create_compositor_global,
                wl_output::{OutputId, OutputRegistry},
                wl_shm::create_shm_global,
                xdg_shell::create_xdg_shell_global,
            },
            server::Server,
        },
        wm::window_manager::WindowManager,
    };
    use lawn_toolkit::base::geometry::{Rect, Size};
    use std::{
        fs::File,
        os::fd::AsFd,
        os::unix::net::UnixStream,
        rc::Rc,
        sync::mpsc::{self, Receiver},
        thread,
        time::{Duration, Instant},
    };
    use wayland_client::{
        Connection, Dispatch, Proxy, QueueHandle,
        globals::{GlobalListContents, registry_queue_init},
        protocol::{
            wl_buffer, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool, wl_surface,
        },
    };
    mod wire {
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
        use wayland_client;
        use wayland_client::protocol::*;
        use wayland_protocols::xdg::shell::client::*;
        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            use wayland_protocols::xdg::shell::client::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/wlr-layer-shell-unstable-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/wlr-layer-shell-unstable-v1.xml");
    }
    use wayland_protocols::xdg::shell::client::{
        xdg_popup, xdg_positioner, xdg_surface, xdg_wm_base,
    };
    use wire::{zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer};
    #[derive(Default)]
    struct State {
        configs: Vec<(u32, u32, u32, u32)>,
        closed: Vec<u32>,
        xdg_serials: Vec<u32>,
        popup_bounds: Vec<(i32, i32, i32, i32)>,
        status_items: Vec<(u32, i32, i32, i32, i32, i32, u32)>,
        status_done: Vec<u32>,
        revoked: u32,
        appearance_pending: Vec<(String, u32, u32, u32)>,
        appearance: Vec<(String, u32, u32, u32)>,
        appearance_revision: u64,
    }
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    macro_rules! no_events {
        ($m:ident,$t:ident) => {
            impl Dispatch<$m::$t, ()> for State {
                fn event(
                    _: &mut Self,
                    _: &$m::$t,
                    _: $m::Event,
                    _: &(),
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {
                }
            }
        };
    }
    no_events!(wl_compositor, WlCompositor);
    no_events!(wl_surface, WlSurface);
    no_events!(wl_output, WlOutput);
    no_events!(wl_shm, WlShm);
    no_events!(wl_shm_pool, WlShmPool);
    no_events!(wl_buffer, WlBuffer);
    no_events!(shell, ZwlrLayerShellV1);
    no_events!(xdg_positioner, XdgPositioner);
    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
        fn event(
            _: &mut Self,
            r: &xdg_wm_base::XdgWmBase,
            e: xdg_wm_base::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = e {
                r.pong(serial);
            }
        }
    }
    impl Dispatch<xdg_surface::XdgSurface, ()> for State {
        fn event(
            s: &mut Self,
            _: &xdg_surface::XdgSurface,
            e: xdg_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = e {
                s.xdg_serials.push(serial);
            }
        }
    }
    impl Dispatch<xdg_popup::XdgPopup, ()> for State {
        fn event(
            s: &mut Self,
            _: &xdg_popup::XdgPopup,
            e: xdg_popup::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } = e
            {
                s.popup_bounds.push((x, y, width, height));
            }
        }
    }
    impl Dispatch<layer::ZwlrLayerSurfaceV1, ()> for State {
        fn event(
            state: &mut Self,
            resource: &layer::ZwlrLayerSurfaceV1,
            event: layer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                layer::Event::Configure {
                    serial,
                    width,
                    height,
                } => state
                    .configs
                    .push((resource.id().protocol_id(), serial, width, height)),
                layer::Event::Closed => state.closed.push(resource.id().protocol_id()),
            }
        }
    }
    struct Fixture {
        _main: MainLoop,
        _scene: Scene,
        dispatcher: SurfaceDispatcher,
        manager: Rc<WindowManager>,
        server: Rc<Server<ProtocolState>>,
        outputs: OutputRegistry,
        output: OutputId,
    }
    impl Fixture {
        fn new() -> Self {
            let main = MainLoop::new().unwrap();
            let scene = Scene::default();
            let dispatcher =
                SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
            let manager = WindowManager::new(
                dispatcher.clone(),
                main.event_loop().clone(),
                Some(Seat::new()),
            );
            dispatcher
                .mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 1000, 800)))
                .unwrap();
            let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
            create_compositor_global(&server.handle());
            create_shm_global(&server.handle());
            create_layer_shell_global(&server, &manager).unwrap();
            create_xdg_shell_global(&server, &manager, Duration::from_millis(5000)).unwrap();
            let outputs = server.with_state(|state| state.outputs.clone()).unwrap();
            let metrics = Output {
                pixel_size: Size::new(1000, 800),
                logical_extent: Size::new(1000, 800),
                refresh_milli_hz: 60000,
                ..Default::default()
            };
            let output = outputs.create(&server.handle(), metrics, main.event_loop());
            Self {
                _main: main,
                _scene: scene,
                dispatcher,
                manager,
                server,
                outputs,
                output,
            }
        }
        fn peer(&self) -> UnixStream {
            let (s, c) = UnixStream::pair().unwrap();
            self.server.insert_client(s).unwrap();
            c
        }
        fn recv<T>(&self, rx: &Receiver<T>) -> T {
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                match rx.try_recv() {
                    Ok(v) => return v,
                    Err(mpsc::TryRecvError::Disconnected) => panic!("layer-shell peer failed"),
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                assert!(Instant::now() < until, "layer-shell peer deadline");
                self.server.dispatch(Duration::ZERO).unwrap();
                self.server.flush().unwrap();
                thread::yield_now();
            }
        }
    }
    fn buffer(shm: &wl_shm::WlShm, qh: &QueueHandle<State>, w: i32, h: i32) -> wl_buffer::WlBuffer {
        let f = File::from(
            rustix::fs::memfd_create("layer-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
        );
        let len = w * h * 4;
        f.set_len(len as u64).unwrap();
        let pool = shm.create_pool(f.as_fd(), len, qh, ());
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, qh, ());
        pool.destroy();
        buffer
    }
    fn init_panel(role: &layer::ZwlrLayerSurfaceV1, surface: &wl_surface::WlSurface) {
        role.set_size(0, 32);
        role.set_anchor(layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right);
        role.set_exclusive_zone(32);
        role.set_keyboard_interactivity(layer::KeyboardInteractivity::None);
        surface.commit();
    }

    mod status_wire {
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
        use super::wire::*;
        use wayland_client;
        use wayland_client::protocol::*;
        pub mod __interfaces {
            use super::super::wire::__interfaces::*;
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/lawn-status-host-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/lawn-status-host-v1.xml");
    }
    use status_wire::{lawn_status_host_manager_v1 as sm, lawn_status_host_v1 as sh};
    no_events!(sm, LawnStatusHostManagerV1);
    impl Dispatch<sh::LawnStatusHostV1, ()> for State {
        fn event(
            s: &mut Self,
            _: &sh::LawnStatusHostV1,
            e: sh::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match e {
                sh::Event::Begin { .. } => s.status_items.clear(),
                sh::Event::Item {
                    id,
                    desired_width,
                    x,
                    y,
                    width,
                    height,
                    highlighted,
                } => s
                    .status_items
                    .push((id, desired_width, x, y, width, height, highlighted)),
                sh::Event::Done { revision } => s.status_done.push(revision),
                sh::Event::Revoked => {
                    s.revoked += 1;
                    s.status_items.clear();
                }
            }
        }
    }
    mod appearance_wire {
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
        use wayland_client;
        use wayland_client::protocol::*;
        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/cutefish-panel-appearance-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/cutefish-panel-appearance-v1.xml");
    }
    use appearance_wire::cutefish_panel_appearance_v1 as ap;
    impl Dispatch<ap::CutefishPanelAppearanceV1, ()> for State {
        fn event(
            state: &mut Self,
            _: &ap::CutefishPanelAppearanceV1,
            event: ap::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                ap::Event::State {
                    output,
                    flags,
                    fill_argb,
                    gradient_argb,
                } => {
                    state
                        .appearance_pending
                        .push((output, flags.into(), fill_argb, gradient_argb));
                }
                ap::Event::Done {
                    revision_hi,
                    revision_lo,
                } => {
                    state.appearance_revision =
                        (u64::from(revision_hi) << 32) | u64::from(revision_lo);
                    state.appearance = std::mem::take(&mut state.appearance_pending);
                }
                ap::Event::Unavailable => panic!("legacy v1 received v2 event"),
            }
        }
    }
    #[test]
    fn supervised_status_host_rebinds_after_unchanged_visual_admission_revision() {
        use crate::{
            compositor::output_scale::OutputScale,
            core::wallpaper_runtime::{WallpaperDependencies, WallpaperRuntime},
            decoration::decoration_theme::Theme,
            display::display_manager::DisplayManager,
            scene::node::Node,
            session::secure_container::{SecureContainer, SecureOutput},
            wayland::{
                privileged_client::PrivilegedClients,
                protocols::panel_appearance::PanelAppearanceRuntime,
            },
        };
        let f = Fixture::new();
        let tmp = std::env::temp_dir().join(format!(
            "lawn-status-admission-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        ));
        std::fs::create_dir(&tmp).unwrap();
        let secure_root = f
            ._scene
            .root()
            .add_child(Node::new("secure-fixture"))
            .unwrap();
        let secure =
            SecureContainer::with_settings(secure_root, f._main.event_loop(), tmp.join("services"));
        let session = SessionController::new(Some(secure), None, SessionState::Active);
        let mut output = SecureOutput {
            name: Output::default().name,
            bounds: Rect::new(0, 0, 1000, 800),
            primary: true,
            pixel_size: Size::new(1000, 800),
            ..Default::default()
        };
        session.set_outputs(vec![output.clone()]);
        let theme = Rc::new(Theme::default());
        let display = Rc::new(DisplayManager::default());
        let wallpaper = WallpaperRuntime::attach(WallpaperDependencies {
            event_loop: f._main.event_loop(),
            compositor: f.dispatcher.clone(),
            windows: f.manager.clone(),
            display: display.clone(),
            session: session.clone(),
            theme: theme.clone(),
            appearance_bus: None,
            cache_directory: tmp.join("cache"),
            services_settings: tmp.join("services"),
            shell_settings: tmp.join("shell"),
            managed_root: tmp.join("heic"),
            location_settings: tmp.join("wallpaper"),
        })
        .unwrap();
        let privileges = PrivilegedClients::new(&f.server);
        let appearance =
            PanelAppearanceRuntime::register(&f.server, &wallpaper, &session, privileges.gate())
                .unwrap();
        create_status_host_global(
            &f.server,
            f.manager.status_items(),
            &session,
            privileges.gate(),
        )
        .unwrap();
        f.server
            .with_state(|state| state.status_host_global.clone().unwrap())
            .unwrap()
            .follow_appearance(&wallpaper);
        let (peer, lease) = privileges
            .supervised_shell_connections()
            .create(ShellComponent::Panel)
            .unwrap();
        lease.activate(std::process::id()).unwrap();
        let (tx, rx) = mpsc::channel();
        let (go, run) = mpsc::channel();
        let panel = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
            let qh = q.handle();
            let mut state = State::default();
            let co: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
            let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
            let ls: shell::ZwlrLayerShellV1 = globals.bind(&qh, 1..=1, ()).unwrap();
            let output: wl_output::WlOutput = globals.bind(&qh, 4..=4, ()).unwrap();
            let manager: sm::LawnStatusHostManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();
            let _appearance: ap::CutefishPanelAppearanceV1 = globals.bind(&qh, 1..=1, ()).unwrap();
            let bar = co.create_surface(&qh, ());
            let layer = ls.get_layer_surface(
                &bar,
                Some(&output),
                shell::Layer::Top,
                "Panel".into(),
                &qh,
                (),
            );
            init_panel(&layer, &bar);
            q.roundtrip(&mut state).unwrap();
            layer.ack_configure(state.configs.pop().unwrap().1);
            let image = buffer(&shm, &qh, 1000, 32);
            bar.attach(Some(&image), 0, 0);
            bar.commit();
            q.roundtrip(&mut state).unwrap();
            let host = manager.get_host(&layer, &qh, ());
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.status_done.len(), 1);
            assert_eq!(state.revoked, 0);
            let visual = state.appearance.clone();
            assert!(!visual.is_empty());
            let revision = state.appearance_revision;
            tx.send(1).unwrap();
            run.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.revoked, 1);
            assert_eq!(state.appearance, visual);
            assert!(state.appearance_revision > revision);
            host.destroy();
            q.roundtrip(&mut state).unwrap();
            let fresh = manager.get_host(&layer, &qh, ());
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.revoked, 1);
            assert_eq!(state.status_done.len(), 2);
            let revision = state.appearance_revision;
            tx.send(2).unwrap();
            run.recv().unwrap();
            // A same-name native route withdrawal has no output-geometry
            // event; an old resource operation notices the new admission.
            fresh.set_area(800, 0, 100, 32);
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.revoked, 2);
            assert_eq!(state.appearance, visual);
            assert!(state.appearance_revision > revision);
            fresh.destroy();
            q.roundtrip(&mut state).unwrap();
            let host = manager.get_host(&layer, &qh, ());
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.status_done.len(), 3);
            assert_eq!(state.revoked, 2);
            let revision = state.appearance_revision;
            host.set_area(-1, 0, 100, 32);
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.revoked, 3);
            assert_eq!(
                state.appearance_revision, revision,
                "invalid same-epoch area never enables a retry"
            );
            host.destroy();
            layer.destroy();
            bar.destroy();
            q.roundtrip(&mut state).unwrap();
            tx.send(3).unwrap();
        });
        assert_eq!(f.recv(&rx), 1);
        let before = wallpaper.panel_appearance_snapshot();
        let root = f.manager.status_items().external_host_surface().unwrap();
        // Actual WM scale + secure output update, same output name and
        // identical theme fallback. Retire while the source tree is borrowed.
        output.scale = 1.5;
        f.dispatcher
            .mutate(|tree| {
                f.manager
                    .set_output_scale(tree, OutputScale::from_numerator(180).unwrap());
                session.set_outputs_in_tree(tree, vec![output]);
                // The old host's retirement is still queued. Another silent
                // route invalidation before detach must not strand its retry
                // at the intermediate epoch.
                session.withdraw_route_presentations();
            })
            .unwrap();
        let after = wallpaper.panel_appearance_snapshot();
        assert_eq!(before.1, after.1);
        assert!(after.0 > before.0);
        assert_eq!(f.manager.status_items().external_host_surface(), None);
        go.send(()).unwrap();
        assert_eq!(f.recv(&rx), 2);
        assert_eq!(f.manager.status_items().external_host_surface(), Some(root));
        session.withdraw_route_presentations();
        assert_eq!(
            wallpaper.panel_appearance_snapshot(),
            after,
            "no invented visual/output event"
        );
        go.send(()).unwrap();
        assert_eq!(f.recv(&rx), 3);
        assert_eq!(f.manager.status_items().external_host_surface(), None);
        panel.join().unwrap();
        appearance.shutdown();
        wallpaper.shutdown();
        drop(lease);
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn supervised_status_host_confines_slots_and_revokes_on_seat_loss() {
        use crate::{
            compositor::{shm_pool::ShmPool, surface::SurfaceBuffer},
            render::texture::PixelFormat,
            wayland::privileged_client::PrivilegedClients,
            wm::status_items::{StatusItem, StatusItemClient},
        };
        use lawn_toolkit::base::geometry::Point;
        let f = Fixture::new();
        let session = SessionController::new(None, None, SessionState::Active);
        let privileges = PrivilegedClients::new(&f.server);
        create_status_host_global(
            &f.server,
            f.manager.status_items(),
            &session,
            privileges.gate(),
        )
        .unwrap();
        let roles = || {
            f.server
                .with_state(|s| s.supervised_layer_windows(&privileges.gate(), &session))
                .unwrap()
        };
        let (done, wait) = mpsc::channel();
        let (close, released) = mpsc::channel();
        let peer = f.peer();
        let ordinary = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
            let qh = q.handle();
            assert!(
                globals
                    .bind::<sm::LawnStatusHostManagerV1, _, _>(&qh, 1..=1, ())
                    .is_err()
            );
            // A real mapped ordinary layer, even using the Panel's
            // namespace, must never appear as a supervised component.
            let co: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
            let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
            let ls: shell::ZwlrLayerShellV1 = globals.bind(&qh, 1..=1, ()).unwrap();
            let output: wl_output::WlOutput = globals.bind(&qh, 4..=4, ()).unwrap();
            let mut state = State::default();
            let bar = co.create_surface(&qh, ());
            let layer = ls.get_layer_surface(
                &bar,
                Some(&output),
                shell::Layer::Top,
                "ru.medusium.lawn.Panel".into(),
                &qh,
                (),
            );
            init_panel(&layer, &bar);
            q.roundtrip(&mut state).unwrap();
            layer.ack_configure(state.configs.pop().unwrap().1);
            let image = buffer(&shm, &qh, 1000, 32);
            bar.attach(Some(&image), 0, 0);
            bar.commit();
            q.roundtrip(&mut state).unwrap();
            done.send(()).unwrap();
            released.recv().unwrap();
            layer.destroy();
            bar.destroy();
            q.roundtrip(&mut state).unwrap();
            done.send(()).unwrap();
        });
        f.recv(&wait);
        let mapped = f
            .manager
            .windows()
            .into_iter()
            .find(|w| w.role() == crate::wm::types::WindowRole::Layer)
            .unwrap();
        let root = mapped.root_surface().unwrap();
        let binding = f
            .server
            .with_state(|s| s.layer_surfaces.values().find(|l| l.is_root(root)).cloned())
            .unwrap()
            .unwrap();
        // Mapping is a fact, not supervised Panel admission.
        assert!(Rc::ptr_eq(
            &binding.current_mapped_window(root).unwrap(),
            &mapped
        ));
        drop(mapped);
        assert!(roles().is_empty());
        close.send(()).unwrap();
        f.recv(&wait);
        // Holding the old binding for inspection cannot keep its mapping
        // current after the actual role has been destroyed.
        assert!(binding.current_mapped_window(root).is_none());
        drop(binding);
        ordinary.join().unwrap();
        let (peer, lease) = privileges
            .supervised_shell_connections()
            .create(ShellComponent::Panel)
            .unwrap();
        lease.activate(std::process::id()).unwrap();
        let (tx, rx) = mpsc::channel();
        let (go, run) = mpsc::channel();
        let panel = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
            let qh = q.handle();
            let mut state = State::default();
            let co: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
            let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
            let ls: shell::ZwlrLayerShellV1 = globals.bind(&qh, 1..=1, ()).unwrap();
            let output: wl_output::WlOutput = globals.bind(&qh, 4..=4, ()).unwrap();
            let manager: sm::LawnStatusHostManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();
            let bar = co.create_surface(&qh, ());
            let layer = ls.get_layer_surface(
                &bar,
                Some(&output),
                shell::Layer::Top,
                "anything".into(),
                &qh,
                (),
            );
            init_panel(&layer, &bar);
            q.roundtrip(&mut state).unwrap();
            let denied = manager.get_host(&layer, &qh, ());
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.revoked, 1);
            denied.destroy();
            let config = state.configs.pop().unwrap();
            layer.ack_configure(config.1);
            let image = buffer(&shm, &qh, 1000, 32);
            bar.attach(Some(&image), 0, 0);
            bar.commit();
            q.roundtrip(&mut state).unwrap();
            let host = manager.get_host(&layer, &qh, ());
            q.roundtrip(&mut state).unwrap();
            assert_eq!(
                state.status_done.len(),
                1,
                "configuration-only host publishes empty snapshot"
            );
            assert!(state.status_items.is_empty());
            assert_eq!(state.revoked, 1);
            tx.send(1).unwrap();
            run.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.status_items.len(), 1);
            let unplaced = state.status_items[0];
            assert_eq!(
                (
                    unplaced.1, unplaced.2, unplaced.3, unplaced.4, unplaced.5, unplaced.6
                ),
                (40, 0, 0, 0, 0, 0)
            );
            host.set_area(800, 0, 100, 32);
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.status_items.len(), 1);
            let row = state.status_items[0];
            assert_eq!(
                row.0, unplaced.0,
                "opaque producer ID remains stable across negotiation"
            );
            assert_eq!((row.1, row.2, row.3, row.4, row.5), (40, 860, 0, 40, 32));
            let revisions = state.status_done.len();
            tx.send(2).unwrap();
            run.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.status_items.as_slice(), &[row]);
            assert_eq!(state.status_done.len(), revisions, "content-only redraw");
            tx.send(20).unwrap();
            run.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            assert_eq!(
                state.status_items.as_slice(),
                &[(row.0, 60, 840, 0, 60, 32, 0)]
            );
            tx.send(21).unwrap();
            run.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.status_items.as_slice(), &[(row.0, 0, 0, 0, 0, 0, 0)]);
            tx.send(22).unwrap();
            run.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.revoked, 2);
            assert!(state.status_items.is_empty());
            // A previously authorized resource cannot revive after seat loss.
            host.set_area(800, 0, 100, 32);
            q.roundtrip(&mut state).unwrap();
            assert!(state.status_items.is_empty());
            host.destroy();
            q.roundtrip(&mut state).unwrap();
            tx.send(3).unwrap();
            run.recv().unwrap();
            let fresh = manager.get_host(&layer, &qh, ());
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.revoked, 2);
            assert_eq!(state.status_items.len(), 1);
            let row = state.status_items[0];
            assert_eq!(
                (row.1, row.2, row.3, row.4, row.5, row.6),
                (40, 0, 0, 0, 0, 0)
            );
            fresh.destroy();
            layer.destroy();
            bar.destroy();
            q.roundtrip(&mut state).unwrap();
            tx.send(4).unwrap();
        });
        assert_eq!(f.recv(&rx), 1);
        let reported = roles();
        assert_eq!(
            reported.values().copied().collect::<Vec<_>>(),
            vec![ShellComponent::Panel]
        );
        let id = *reported.keys().next().unwrap();
        assert!(f.manager.window_by_id(id).is_some());
        let debug = crate::session::window_debug_service::WindowDebugService::new(
            f._main.event_loop(),
            f.manager.clone(),
            None,
        );
        let server = f.server.clone();
        let gate = privileges.gate();
        let diagnostic_session = session.clone();
        debug.set_supervised_layers(Rc::new(move || {
            server
                .with_state(|s| s.supervised_layer_windows(&gate, &diagnostic_session))
                .unwrap()
        }));
        assert!(debug.list_windows().contains("\"supervisedShell\":"));
        let file = File::from(
            rustix::fs::memfd_create("status-host-wire", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
        );
        file.set_len(60 * 32 * 4).unwrap();
        let pool = ShmPool::create(file.into(), 60 * 32 * 4).unwrap();
        let status = f
            .dispatcher
            .mutate(|t| {
                let root = t.create_surface();
                let item = StatusItem::new(
                    t,
                    f.manager.status_items(),
                    root,
                    "fixture".into(),
                    StatusItemClient {
                        configure: Some(Rc::new(|h, w| {
                            assert_eq!(h, 32);
                            match w {
                                1000 => 1, // exact mapped layer extent, no area
                                100 => 2,  // actual negotiated slot area
                                _ => panic!("unexpected status configure width {w}"),
                            }
                        })),
                        ..Default::default()
                    },
                )
                .unwrap();
                assert!(item.acknowledge_configure(1));
                let image: Rc<dyn SurfaceBuffer> = Rc::new(
                    pool.create_buffer(Size::new(40, 32), 0, 160, PixelFormat::Bgrx8888)
                        .unwrap(),
                );
                t.surface_mut(root)
                    .unwrap()
                    .attach(Some(&image), Point::default());
                t.commit(root);
                item
            })
            .unwrap();
        assert!(
            !status.is_placed(),
            "metadata configuration must not place the producer"
        );
        go.send(()).unwrap();
        assert_eq!(f.recv(&rx), 2);
        assert!(status.is_placed());
        let root = status.surface().unwrap();
        let redraw = |width| {
            let image: Rc<dyn SurfaceBuffer> = Rc::new(
                pool.create_buffer(Size::new(width, 32), 0, width * 4, PixelFormat::Bgrx8888)
                    .unwrap(),
            );
            f.dispatcher
                .mutate(|t| {
                    t.surface_mut(root)
                        .unwrap()
                        .attach(Some(&image), Point::default());
                    t.commit(root);
                })
                .unwrap();
        };
        // A normal producer redraws without requiring a Panel buffer commit.
        redraw(40);
        f.dispatcher
            .mutate(|t| {
                t.surface_mut(root).unwrap().damage(Rect::new(0, 0, 4, 4));
                t.commit(root);
                assert!(t.is_mapped(root));
            })
            .unwrap();
        go.send(()).unwrap();
        assert_eq!(f.recv(&rx), 20);
        redraw(60);
        go.send(()).unwrap();
        assert_eq!(f.recv(&rx), 21);
        f.dispatcher
            .mutate(|t| {
                t.surface_mut(root).unwrap().attach(None, Point::default());
                t.commit(root);
                assert!(!t.is_mapped(root));
            })
            .unwrap();
        go.send(()).unwrap();
        assert_eq!(f.recv(&rx), 22);
        redraw(40);
        assert!(status.is_placed());
        session.set_seat_active(false);
        assert!(roles().is_empty());
        assert!(!debug.list_windows().contains("\"supervisedShell\":"));
        assert!(!status.is_placed());
        go.send(()).unwrap();
        assert_eq!(f.recv(&rx), 3);
        assert!(!status.is_placed());
        session.set_seat_active(true);
        assert_eq!(roles().get(&id), Some(&ShellComponent::Panel));
        go.send(()).unwrap();
        assert_eq!(f.recv(&rx), 4);
        assert!(roles().is_empty());
        assert!(!debug.list_windows().contains("\"supervisedShell\":"));
        assert!(!status.is_placed());
        assert_eq!(f.manager.status_items().external_host_surface(), None);
        panel.join().unwrap();
        drop(lease);
        f.dispatcher.mutate(|t| status.shutdown(t)).unwrap();
    }
}
