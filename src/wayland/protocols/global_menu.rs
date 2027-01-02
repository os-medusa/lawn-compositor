//! Privilege-scoped consumer of the existing application menu and WM data.
//! The Panel draws the UI. Application menu models remain the only action owners.
use super::{
    ProtocolState,
    layer_shell::PassiveShellAssociation,
    unified_shell_role::{LEGACY_PANEL_OBSERVATION_VERSION, optional_panel_observation},
};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        menu_model::{MenuItem, MenuModel, MenuRole, MenuToggle},
    },
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
    shell::{
        common::{
            applications::{Applications, RegistryApplications},
            task_manager::TaskManager,
            task_windows::{APPLICATION_MENU_CHANGE, SKIP_TASKBAR_CHANGE, TaskWindows},
            wm_task_windows::WmTaskWindows,
        },
        menubar::{app_menu_registrar::AppMenuRegistrar, application_menu::ApplicationMenu},
    },
    wayland::{
        privileged_client::{PrivilegeGate, ShellComponent},
        server::Server,
    },
    wm::{types::WindowRole, window_manager::WindowManager},
};
use lawn_toolkit::base::{dbus::Connection, event_loop::EventLoop, signal::Subscription};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    io,
    rc::{Rc, Weak},
    time::Instant,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId, ObjectId},
    protocol::wl_surface,
};

pub mod protocol {
    #![allow(
        dead_code,
        non_camel_case_types,
        non_snake_case,
        unused_unsafe,
        unused_variables,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/cutefish-global-menu-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/cutefish-global-menu-v1.xml");
}
use protocol::cutefish_global_menu_v1 as wire;
const MAX_ITEMS: usize = 512;
const MAX_DEPTH: usize = 32;
const MAX_STRINGS: usize = 128 * 1024;
const MAX_STRING: usize = 4096;
fn flags(item: &MenuItem) -> u32 {
    u32::from(item.enabled)
        | (u32::from(item.visible) << 1)
        | (u32::from(item.separator) << 2)
        | (u32::from(item.has_submenu) << 3)
        | (u32::from(item.children_loaded) << 4)
}
fn role(item: &MenuItem) -> u32 {
    match item.role {
        MenuRole::None => 0,
        MenuRole::Application => 1,
        MenuRole::Windows => 2,
        MenuRole::Help => 3,
        MenuRole::Services => 4,
    }
}
fn toggle(item: &MenuItem) -> u32 {
    match item.toggle {
        MenuToggle::None => 0,
        MenuToggle::Checkmark => 1,
        MenuToggle::Radio => 2,
    }
}
#[derive(Clone)]
struct Row {
    item: MenuItem,
    position: u32,
    shortcut: String,
    actionable: bool,
}
#[derive(Default)]
struct Snapshot {
    title: String,
    window: u64,
    model: Option<Rc<dyn MenuModel>>,
    rows: Vec<Row>,
    limited: bool,
}
impl Snapshot {
    fn collect(title: String, window: u64, model: Option<Rc<dyn MenuModel>>) -> Self {
        let mut snapshot = Self {
            title,
            window,
            model,
            ..Default::default()
        };
        if snapshot.title.len() > MAX_STRING || snapshot.title.contains('\0') {
            snapshot.title.clear();
            snapshot.limited = true;
        }
        if let Some(model) = snapshot.model.as_ref() {
            let mut remaining = MAX_STRINGS.saturating_sub(snapshot.title.len());
            let mut visited = BTreeSet::from([0]);
            if !snapshot.limited
                && let Some(root) = model.item(0)
            {
                if !Self::children(
                    model,
                    &root,
                    0,
                    true,
                    &mut visited,
                    &mut remaining,
                    &mut snapshot.rows,
                ) {
                    snapshot.limited = true;
                }
            } else {
                snapshot.limited = true;
            }
        }
        if snapshot.limited {
            snapshot.rows.clear();
            snapshot.model.take();
        }
        snapshot
    }
    fn children(
        model: &Rc<dyn MenuModel>,
        parent: &MenuItem,
        depth: usize,
        parents_enabled: bool,
        seen: &mut BTreeSet<i32>,
        remaining: &mut usize,
        rows: &mut Vec<Row>,
    ) -> bool {
        if parent.children.is_empty() {
            return true;
        }
        if depth >= MAX_DEPTH || parent.children.len() > MAX_ITEMS.saturating_sub(rows.len()) {
            return false;
        }
        for (position, id) in parent.children.iter().copied().enumerate() {
            // Native RootModel's registry also contains items in unrelated menus.
            // Only the exact reachable parent/child edges are ever exported.
            if rows.len() >= MAX_ITEMS || !seen.insert(id) {
                return false;
            }
            let Some(mut item) = model
                .item(id)
                .filter(|i| i.id == id && i.parent == parent.id)
            else {
                return false;
            };
            let mut shortcut = String::new();
            for keys in &item.shortcut {
                for key in keys {
                    if key.len() > MAX_STRING.saturating_sub(shortcut.len()) || key.contains('\0') {
                        return false;
                    }
                    if !shortcut.is_empty() {
                        shortcut.push('+');
                    }
                    shortcut.push_str(key);
                    if shortcut.len() > MAX_STRING {
                        return false;
                    }
                }
            }
            for text in [&item.label, &item.icon_name, &shortcut] {
                if text.len() > MAX_STRING || text.len() > *remaining || text.contains('\0') {
                    return false;
                }
                *remaining -= text.len();
            }
            let actionable = parents_enabled && item.visible && item.enabled && !item.separator;
            item.icon = None;
            rows.push(Row {
                item: item.clone(),
                position: position as u32,
                shortcut,
                actionable,
            });
            if item.has_submenu
                && !Self::children(model, &item, depth + 1, actionable, seen, remaining, rows)
            {
                return false;
            }
        }
        true
    }
    fn permits(&self, id: i32, submenu: bool) -> bool {
        self.rows
            .iter()
            .any(|r| r.item.id == id && r.actionable && r.item.has_submenu == submenu)
    }
}
struct Source {
    windows: Rc<dyn TaskWindows>,
    application: Rc<ApplicationMenu>,
    _subscriptions: Vec<Subscription>,
    _registrar: Option<Rc<AppMenuRegistrar>>,
}
/// A scoped child only consumes the focused snapshot. Its native role does
/// not yet authorize submenu lifecycle or application actions.
enum BindingScope {
    Legacy,
    Scoped {
        role: Weak<PassiveShellAssociation>,
        optional: bool,
        _retirement: Subscription,
    },
}
impl BindingScope {
    fn legacy_actions(&self) -> bool {
        matches!(self, Self::Legacy)
    }
    fn optional_observation(&self) -> bool {
        matches!(self, Self::Scoped { optional: true, .. })
    }
}
struct Binding {
    scope: BindingScope,
    resource: WlWeak<wire::CutefishGlobalMenuV1>,
    // Preserve source model when scope changes so outstanding opens close on the correct app.
    opened: BTreeMap<i32, Rc<dyn MenuModel>>,
}
// Keep the child dispatch independent of the legacy global's action path.
struct ScopedMenuData;
impl ScopedMenuData {
    fn destroy_only(request: &wire::Request) -> bool {
        matches!(request, wire::Request::Destroy)
    }
}
struct BindingAttempt<'a>(&'a Cell<bool>);
impl Drop for BindingAttempt<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}
#[derive(Clone)]
pub struct GlobalData {
    gate: PrivilegeGate,
}
pub struct GlobalMenuRuntime {
    this: Weak<Self>,
    server: Weak<Server<ProtocolState>>,
    ev: Rc<EventLoop>,
    manager: Rc<WindowManager>,
    session: Rc<SessionController>,
    gate: PrivilegeGate,
    bus: Option<Connection>,
    global: RefCell<Option<GlobalId>>,
    observer: Cell<Option<SessionObserverId>>,
    source: RefCell<Option<Source>>,
    model_subs: RefCell<Vec<Subscription>>,
    observed_model: RefCell<Option<Rc<dyn MenuModel>>>,
    binding: RefCell<Option<Binding>>,
    binding_in_progress: Cell<bool>,
    published: RefCell<Snapshot>,
    revision: Cell<u32>,
    activation_since: Cell<Instant>,
    dirty: Cell<bool>,
    queued: Cell<bool>,
    stopped: Cell<bool>,
}
impl GlobalMenuRuntime {
    pub fn register(
        server: &Rc<Server<ProtocolState>>,
        ev: &Rc<EventLoop>,
        manager: &Rc<WindowManager>,
        session: &Rc<SessionController>,
        gate: PrivilegeGate,
        bus: Option<Connection>,
    ) -> io::Result<Rc<Self>> {
        let runtime = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            server: Rc::downgrade(server),
            ev: ev.clone(),
            manager: manager.clone(),
            session: session.clone(),
            gate: gate.clone(),
            bus,
            global: Default::default(),
            observer: Cell::new(None),
            source: Default::default(),
            model_subs: Default::default(),
            observed_model: Default::default(),
            binding: Default::default(),
            binding_in_progress: Cell::new(false),
            published: Default::default(),
            revision: Cell::new(0),
            activation_since: Cell::new(Instant::now()),
            dirty: Cell::new(true),
            queued: Cell::new(false),
            stopped: Cell::new(false),
        });
        server.with_state_mut(|s| -> io::Result<()> {
            if s.global_menu.upgrade().is_some() {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            s.global_menu = Rc::downgrade(&runtime);
            Ok(())
        })??;
        runtime.global.replace(Some(
            server
                .handle()
                .create_global::<ProtocolState, wire::CutefishGlobalMenuV1, _>(
                    LEGACY_PANEL_OBSERVATION_VERSION,
                    GlobalData { gate },
                ),
        ));
        let observer: Rc<dyn SessionObserver> = runtime.clone();
        runtime.observer.set(Some(session.add_observer(&observer)));
        Ok(runtime)
    }
    /// Don't scan/import application menus or claim the canonical registrar
    /// when the optional external Panel is absent.
    fn ensure_source(&self, tree: &SurfaceDispatcher) -> io::Result<()> {
        if self.source.borrow().is_some() {
            return Ok(());
        }
        self.ensure_source_with(tree, RegistryApplications::new(&self.ev))
    }
    fn ensure_source_with(
        &self,
        tree: &SurfaceDispatcher,
        applications: Rc<dyn Applications>,
    ) -> io::Result<()> {
        if self.source.borrow().is_some() {
            return Ok(());
        }
        let windows: Rc<dyn TaskWindows> =
            tree.mutate(|t| WmTaskWindows::new(t, self.manager.clone()))?;
        let tasks = TaskManager::new(windows.clone(), applications, None, None);
        let application = ApplicationMenu::new(&self.ev, tasks);
        let registrar = self
            .bus
            .as_ref()
            .map(|b| AppMenuRegistrar::new(&self.ev, b))
            .filter(|r| r.register_service());
        application.set_session_bus(self.bus.clone(), registrar.clone());
        let mut subscriptions = Vec::new();
        let weak = self.this.clone();
        subscriptions.push(application.selection_changed.connect(move |_| {
            if let Some(owner) = weak.upgrade() {
                owner.invalidate(false);
            }
        }));
        let weak = self.this.clone();
        subscriptions.push(application.switched.connect(move |_| {
            if let Some(owner) = weak.upgrade() {
                owner.invalidate(true);
            }
        }));
        let weak = self.this.clone();
        subscriptions.push(application.title_changed.connect(move |_| {
            if let Some(owner) = weak.upgrade() {
                owner.invalidate(false);
            }
        }));
        let weak = self.this.clone();
        subscriptions.push(windows.signals().active_window_changed.connect(move |_| {
            if let Some(owner) = weak.upgrade() {
                owner.invalidate(true);
            }
        }));
        let weak = self.this.clone();
        subscriptions.push(
            windows
                .signals()
                .window_changed
                .connect(move |(id, changes)| {
                    if let Some(owner) = weak.upgrade()
                        && changes & (APPLICATION_MENU_CHANGE | SKIP_TASKBAR_CHANGE) != 0
                        && owner.active_window() == id
                    {
                        owner.invalidate(true);
                    }
                }),
        );
        let weak = self.this.clone();
        subscriptions.push(application.activation_requested.connect(move |id| {
            if let Some(owner) = weak.upgrade() {
                owner.activation_requested(id);
            }
        }));
        self.source.replace(Some(Source {
            windows,
            application,
            _subscriptions: subscriptions,
            _registrar: registrar,
        }));
        Ok(())
    }
    fn active_window(&self) -> u64 {
        self.source
            .borrow()
            .as_ref()
            .map_or(0, |s| s.windows.active_window())
    }
    fn admitted(&self) -> bool {
        !self.stopped.get() && self.session.allows_supervised_shell()
    }
    fn authorized(&self, client: &Client) -> bool {
        self.gate.is_supervised_shell(client, ShellComponent::Panel)
    }
    fn scoped_current(&self, role: &PassiveShellAssociation, client: &Client) -> bool {
        self.admitted()
            && role
                .panel_appearance_context(client, &self.session)
                .is_some_and(|(_, manager)| Rc::ptr_eq(&self.manager, &manager))
    }
    fn resource(&self) -> Option<wire::CutefishGlobalMenuV1> {
        let binding = self.binding.borrow();
        let binding = binding.as_ref()?;
        let resource = binding.resource.upgrade().ok()?;
        let client = resource.client()?;
        match &binding.scope {
            BindingScope::Legacy if self.authorized(&client) => Some(resource),
            BindingScope::Scoped { role, .. }
                if role
                    .upgrade()
                    .is_some_and(|role| self.scoped_current(&role, &client)) =>
            {
                Some(resource)
            }
            _ => None,
        }
    }
    fn legacy_actions_allowed(&self) -> bool {
        self.binding
            .borrow()
            .as_ref()
            .is_some_and(|binding| binding.scope.legacy_actions())
    }
    fn current(&self) -> (String, u64, Option<Rc<dyn MenuModel>>) {
        if !self.admitted() {
            return (String::new(), 0, None);
        }
        let source = self.source.borrow();
        let Some(s) = source.as_ref() else {
            return (String::new(), 0, None);
        };
        let window = s.windows.active_window();
        if s.application.settled_window() != Some(window) {
            return (String::new(), 0, None);
        }
        (s.application.title(), window, s.application.menu())
    }
    fn close_all(&self) {
        let opened = self
            .binding
            .borrow_mut()
            .as_mut()
            .map(|b| std::mem::take(&mut b.opened))
            .unwrap_or_default();
        for (id, model) in opened.into_iter().rev() {
            model.closed(id);
        }
    }
    fn invalidate(&self, close: bool) {
        if self.stopped.get() {
            return;
        }
        self.dirty.set(true);
        if close {
            self.activation_since.set(Instant::now());
            self.close_all();
        }
        let optional = self.optional_scoped_id();
        if self.resource().is_none() {
            if let Some(id) = optional {
                self.remove_scoped(&id, true);
            }
            return;
        }
        if self.queued.replace(true) {
            return;
        }
        let weak = self.this.clone();
        self.ev.post(move |_| {
            if let Some(owner) = weak.upgrade() {
                owner.queued.set(false);
                owner.publish();
            }
        });
    }
    fn update_observed(&self, model: &Option<Rc<dyn MenuModel>>) {
        let same = match (self.observed_model.borrow().as_ref(), model.as_ref()) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.model_subs.borrow_mut().clear();
        self.observed_model.replace(model.clone());
        if let Some(model) = model {
            let weak = self.this.clone();
            let a = model.signals().menu_updated.connect(move |_| {
                if let Some(owner) = weak.upgrade() {
                    owner.invalidate(false);
                }
            });
            let weak = self.this.clone();
            let b = model.signals().item_changed.connect(move |_| {
                if let Some(owner) = weak.upgrade() {
                    owner.invalidate(false);
                }
            });
            self.model_subs.replace(vec![a, b]);
        }
    }
    fn publish(&self) {
        let optional = self.optional_scoped_id();
        let Some(resource) = self.resource() else {
            if let Some(id) = optional {
                self.remove_scoped(&id, true);
            }
            self.close_all();
            return;
        };
        if self.stopped.get() || !self.dirty.replace(false) {
            return;
        }
        let previous_revision = self.revision.get();
        let Some(revision) = previous_revision.checked_add(1) else {
            self.shutdown();
            return;
        };
        let lifecycle = self.session.last_lifecycle_transition();
        let (title, window, model) = self.current();
        let title_valid = title.len() <= MAX_STRING && !title.contains('\0');
        self.update_observed(&model);
        let snapshot = Snapshot::collect(title, window, model.clone());

        // MenuModel collection and its later close callbacks belong to the
        // retained model, not necessarily to the still-current publication
        // owner. Recheck the original binding, source and session before
        // mutating its opened set and again before any wire egress. An
        // inactive session may still publish its genuine empty snapshot.
        let still_current = || {
            let (title, current_window, current_model) = self.current();
            let same_model = match (&model, &current_model) {
                (Some(old), Some(current)) => Rc::ptr_eq(old, current),
                (None, None) => true,
                _ => false,
            };
            let current_title_valid = title.len() <= MAX_STRING && !title.contains('\0');
            let same_title =
                title_valid == current_title_valid && (!title_valid || snapshot.title == title);
            if !(same_model
                && same_title
                && current_window == window
                && !self.stopped.get()
                && !self.dirty.get()
                && self.revision.get() == previous_revision
                && self.session.last_lifecycle_transition() == lifecycle)
            {
                return false;
            }
            let live = self.resource();
            // Preserve this first failed scope observation for the exact
            // optional binding. Never resample to reclassify terminal loss.
            if live.is_none() && optional_panel_observation(resource.version()) {
                self.remove_scoped(&resource.id(), true);
            }
            live.is_some_and(|current| current.id() == resource.id())
        };
        let retry = || {
            // Do not disturb a replacement binding or a nested publication
            // that already owns a newer revision. The existing coalescing
            // queue handles a genuine invalidation of this exact binding.
            if self.revision.get() != previous_revision {
                return;
            }
            let live = self.resource();
            if live
                .as_ref()
                .is_some_and(|current| current.id() == resource.id())
            {
                self.invalidate(false);
            } else if live.is_none() && optional_panel_observation(resource.version()) {
                self.remove_scoped(&resource.id(), true);
            }
        };
        if !still_current() {
            retry();
            return;
        }

        // If an opened submenu is removed or becomes inaccessible, close it
        // against its retained source even when the application reused an id.
        let removed = {
            let mut binding = self.binding.borrow_mut();
            let Some(binding) = binding.as_mut() else {
                return;
            };
            let ids: Vec<_> = binding
                .opened
                .iter()
                .filter(|(id, old)| {
                    !snapshot.permits(**id, true)
                        || snapshot
                            .model
                            .as_ref()
                            .is_none_or(|new| !Rc::ptr_eq(old, new))
                })
                .map(|(id, _)| *id)
                .collect();
            ids.into_iter()
                .filter_map(|id| binding.opened.remove(&id).map(|m| (id, m)))
                .collect::<Vec<_>>()
        };
        for (id, old) in removed {
            old.closed(id);
        }
        if !still_current() {
            retry();
            return;
        }
        resource.begin(
            revision,
            snapshot.title.clone(),
            u32::from(snapshot.model.is_some()),
            u32::from(snapshot.limited),
        );
        for row in &snapshot.rows {
            let i = &row.item;
            resource.item(
                i.id,
                i.parent,
                row.position,
                i.label.clone(),
                i.icon_name.clone(),
                row.shortcut.clone(),
                flags(i),
                role(i),
                toggle(i),
                i.toggle_state,
            );
        }
        resource.done(revision);
        self.published.replace(snapshot);
        self.revision.set(revision);
        self.activation_since.set(Instant::now());
        if let (Some(server), Some(client)) = (self.server.upgrade(), resource.client()) {
            let _ = server.flush_client(&client.id());
        }
    }
    fn bind(
        &self,
        resource: wire::CutefishGlobalMenuV1,
        tree: &SurfaceDispatcher,
    ) -> io::Result<()> {
        if self.stopped.get() || self.resource().is_some() || self.binding_in_progress.replace(true)
        {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let _attempt = BindingAttempt(&self.binding_in_progress);
        self.close_all();
        self.ensure_source(tree)?;
        if self.stopped.get() {
            return Err(io::ErrorKind::NotConnected.into());
        }
        self.binding.replace(Some(Binding {
            scope: BindingScope::Legacy,
            resource: resource.downgrade(),
            opened: BTreeMap::new(),
        }));
        self.dirty.set(true);
        self.publish();
        Ok(())
    }
    /// Use the existing singleton importer/registrar. A current incumbent
    /// belongs to its own resource and is never replaced by a scoped request.
    pub(super) fn bind_role(
        self: &Rc<Self>,
        client: &Client,
        role: &Rc<PassiveShellAssociation>,
        id: New<wire::CutefishGlobalMenuV1>,
        tree: &SurfaceDispatcher,
        init: &mut DataInit<'_, ProtocolState>,
    ) -> bool {
        self.bind_role_with(client, role, tree, || init.init(id, ScopedMenuData))
    }

    fn bind_role_with(
        self: &Rc<Self>,
        client: &Client,
        role: &Rc<PassiveShellAssociation>,
        tree: &SurfaceDispatcher,
        create: impl FnOnce() -> wire::CutefishGlobalMenuV1,
    ) -> bool {
        if self.global.borrow().is_none()
            || self.binding.borrow().is_some()
            || !self.scoped_current(role, client)
            || self.binding_in_progress.replace(true)
        {
            return false;
        }
        let _attempt = BindingAttempt(&self.binding_in_progress);
        // Source setup may run retained callbacks. Recheck the role and
        // singleton before creating a child; no stale source lends authority.
        if self.ensure_source(tree).is_err()
            || self.global.borrow().is_none()
            || self.binding.borrow().is_some()
            || !self.scoped_current(role, client)
        {
            return false;
        }
        let resource = create();
        let object = resource.id();
        let weak = self.this.clone();
        let retirement = role.on_role_retired(move |_| {
            if let Some(owner) = weak.upgrade() {
                owner.remove_scoped(&object, true);
            }
        });
        self.binding.replace(Some(Binding {
            resource: resource.downgrade(),
            scope: BindingScope::Scoped {
                role: Rc::downgrade(role),
                optional: optional_panel_observation(resource.version()),
                _retirement: retirement,
            },
            opened: BTreeMap::new(),
        }));
        self.dirty.set(true);
        self.publish();
        true
    }

    /// The scoped path cannot have opened any menus. Drop precisely the
    /// old binding and its observed-model subscriptions, never the source or
    /// a replacement/legacy binding. Existing registrar lifetime is unchanged.
    fn remove_scoped(&self, id: &ObjectId, notify: bool) {
        let retired = {
            let mut binding = self.binding.borrow_mut();
            if !binding.as_ref().is_some_and(|binding| {
                binding.resource.id() == *id && !binding.scope.legacy_actions()
            }) {
                return;
            }
            binding.take()
        };
        let resource = retired
            .as_ref()
            .and_then(|binding| binding.resource.upgrade().ok());
        drop(retired);
        self.published.replace(Snapshot::default());
        self.model_subs.borrow_mut().clear();
        self.observed_model.take();
        self.dirty.set(true);
        // Only the exact detached optional resource receives terminal loss.
        // Legacy v1 clients see precisely their previous wire contract.
        if notify
            && let Some(resource) = resource
            && optional_panel_observation(resource.version())
        {
            resource.unavailable();
            if let Some((server, client)) = self.server.upgrade().zip(resource.client()) {
                let _ = server.flush_client(&client.id());
            }
        }
    }

    // Capture the exact optional identity *before* sampling current native
    // owner proof. Its first failure retires that resource only, even when
    // a later sample could be positive.
    fn optional_scoped_id(&self) -> Option<ObjectId> {
        self.binding
            .borrow()
            .as_ref()
            .filter(|binding| binding.scope.optional_observation())
            .map(|binding| binding.resource.id())
    }

    fn is_binding(&self, resource: &wire::CutefishGlobalMenuV1) -> bool {
        self.binding
            .borrow()
            .as_ref()
            .and_then(|b| b.resource.upgrade().ok())
            .is_some_and(|bound| bound.id() == resource.id())
    }
    fn unbind(&self, resource: &wire::CutefishGlobalMenuV1) {
        // `destroyed` may arrive after resource liveness has ended. Weak ids
        // still identify that binding; a stale destroy cannot clear a new one.
        if self
            .binding
            .borrow()
            .as_ref()
            .is_some_and(|b| b.resource.id() == resource.id())
        {
            self.close_all();
            self.binding.take();
            self.published.replace(Snapshot::default());
            self.dirty.set(true);
        }
    }
    fn model_for(&self, revision: u32, id: i32, submenu: bool) -> Option<Rc<dyn MenuModel>> {
        if !self.admitted()
            || !self.legacy_actions_allowed()
            || self.dirty.get()
            || revision != self.revision.get()
            || self.resource().is_none()
        {
            return None;
        }
        let action_resource = self.resource()?;
        let snapshot = self.published.borrow();
        if !snapshot.permits(id, submenu) {
            return None;
        }
        let (_, window, current) = self.current();
        let model = snapshot.model.as_ref()?;
        if window == 0
            || window != snapshot.window
            || current.as_ref().is_none_or(|new| !Rc::ptr_eq(new, model))
        {
            return None;
        }
        // Recheck the live item's state as well as snapshot reachability.
        let mut current_id = id;
        loop {
            let row = snapshot.rows.iter().find(|r| r.item.id == current_id)?;
            let live = model.item(current_id)?;
            if live.id != row.item.id
                || live.parent != row.item.parent
                || !live.visible
                || !live.enabled
                || live.separator
                || live.has_submenu != row.item.has_submenu
            {
                return None;
            }
            let parent = model.item(live.parent)?;
            if !parent.children.contains(&current_id) {
                return None;
            }
            if live.parent == 0 {
                break;
            }
            current_id = live.parent;
        }
        let model = model.clone();
        drop(snapshot);
        if self.legacy_actions_allowed()
            && self.admitted()
            && !self.dirty.get()
            && self.revision.get() == revision
            && self
                .resource()
                .is_some_and(|current| current.id() == action_resource.id())
        {
            Some(model)
        } else {
            None
        }
    }
    fn open(&self, revision: u32, id: i32) {
        let Some(model) = self.model_for(revision, id, true) else {
            return;
        };
        let fresh = self.binding.borrow_mut().as_mut().is_some_and(|b| {
            if !b.scope.legacy_actions() || b.opened.contains_key(&id) {
                false
            } else {
                b.opened.insert(id, model.clone());
                true
            }
        });
        if fresh {
            model.prepare(id);
            model.opened(id);
        }
    }
    fn close(&self, revision: u32, id: i32) {
        if self.model_for(revision, id, true).is_none() {
            return;
        }
        let snapshot = self.published.borrow();
        let mut scope = BTreeSet::from([id]);
        // Rows are preorder; parent is visited before every descendant.
        for row in &snapshot.rows {
            if scope.contains(&row.item.parent) {
                scope.insert(row.item.id);
            }
        }
        drop(snapshot);
        let closed = {
            let mut binding = self.binding.borrow_mut();
            let Some(b) = binding
                .as_mut()
                .filter(|binding| binding.scope.legacy_actions())
            else {
                return;
            };
            scope
                .into_iter()
                .rev()
                .filter_map(|id| b.opened.remove(&id).map(|m| (id, m)))
                .collect::<Vec<_>>()
        };
        for (id, model) in closed {
            model.closed(id);
        }
    }
    fn activate(
        &self,
        state: &ProtocolState,
        client: &Client,
        revision: u32,
        id: i32,
        serial: u32,
    ) {
        if self.model_for(revision, id, false).is_none() {
            return;
        }
        let Some(server) = self.server.upgrade() else {
            return;
        };
        let tracker = server.serial_tracker();
        let Some(interaction) =
            tracker.task_interaction_since(serial, client, self.activation_since.get())
        else {
            return;
        };
        let Ok(resource) = wl_surface::WlSurface::from_id(&server.handle(), interaction.surface)
        else {
            return;
        };
        let Some(origin) = state.surface_resources.surface_from_resource(&resource) else {
            return;
        };
        // A same-connection event on an arbitrary toplevel is not Panel UI
        // permission. Resolve the live hit surface through the actual WM;
        // a popup must have a visible, same-client layer ancestor.
        let valid_origin = state.mutate_surfaces(|tree| {
            let Some(mut window) = self.manager.window_for_surface(tree, origin) else {
                return false;
            };
            let mut seen = BTreeSet::new();
            loop {
                if !seen.insert(window.id())
                    || !self.manager.has_window(&window)
                    || !window.is_visible()
                {
                    return false;
                }
                if !window
                    .root_surface()
                    .and_then(|id| state.surface_resources.resource_for_surface(id))
                    .and_then(|r| r.client())
                    .is_some_and(|owner| owner.id() == client.id())
                {
                    return false;
                }
                if window.role() == WindowRole::Layer && !window.is_popup() {
                    return true;
                }
                if !window.is_popup() {
                    return false;
                }
                let Some(parent) = window.transient_parent() else {
                    return false;
                };
                window = parent;
            }
        }) == Some(true);
        if !valid_origin || !self.authorized(client) {
            return;
        }
        // Dispatcher may drain deferred focus changes on return. Re-check
        // the current revision/model before consuming this one-use token.
        let Some(model) = self.model_for(revision, id, false) else {
            return;
        };
        if tracker
            .task_interaction_since(serial, client, self.activation_since.get())
            .is_none()
            || !tracker.consume_activation_serial(serial, client)
        {
            return;
        }
        model.activate(id);
    }
    fn activation_requested(&self, id: i32) {
        let revision = self.revision.get();
        if self.model_for(revision, id, true).is_some()
            && self
                .published
                .borrow()
                .rows
                .iter()
                .any(|r| r.item.id == id && r.item.parent == 0)
        {
            if self.legacy_actions_allowed()
                && let Some(resource) = self.resource()
            {
                resource.activation_requested(revision, id);
                if let (Some(server), Some(client)) = (self.server.upgrade(), resource.client()) {
                    let _ = server.flush_client(&client.id());
                }
            }
        }
    }
    pub fn shutdown(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.close_all();
        let scoped = self
            .binding
            .borrow()
            .as_ref()
            .filter(|binding| !binding.scope.legacy_actions())
            .map(|binding| binding.resource.id());
        if let Some(id) = scoped {
            self.remove_scoped(&id, true);
        } else {
            self.binding.take();
        }
        self.published.replace(Snapshot::default());
        self.model_subs.borrow_mut().clear();
        self.observed_model.take();
        self.source.take();
        if let Some(id) = self.observer.take() {
            self.session.remove_observer(id);
        }
        if let (Some(server), Some(global)) = (self.server.upgrade(), self.global.take()) {
            server
                .handle()
                .disable_global::<ProtocolState>(global.clone());
            server.handle().remove_global::<ProtocolState>(global);
        }
    }
}
/// The typed optional factory creates the exact new_id with the existing
/// destroy-only scoped dispatch. Failed source/role/singleton preflight
/// deliberately leaves this child inert, without an empty publication.
pub(super) fn bind_optional_role(
    state: &ProtocolState,
    client: &Client,
    role: Option<Rc<PassiveShellAssociation>>,
    id: New<wire::CutefishGlobalMenuV1>,
    init: &mut DataInit<'_, ProtocolState>,
) {
    let resource = init.init(id, ScopedMenuData);
    if !optional_panel_observation(resource.version()) {
        resource.post_error(0u32, "invalid optional Panel menu version");
        return;
    }
    let bound = state
        .global_menu
        .upgrade()
        .zip(role)
        .is_some_and(|(runtime, role)| {
            runtime.bind_role_with(client, &role, &state.surfaces, || resource.clone())
        });
    if !bound {
        resource.unavailable();
    }
}

impl SessionObserver for GlobalMenuRuntime {
    fn on_session_state_changed(&self, _: SessionState) {
        self.invalidate(true);
    }
    fn on_session_sleeping_changed(&self, _: bool) {
        self.invalidate(true);
    }
    fn on_session_seat_active_changed(&self, _: bool) {
        self.invalidate(true);
    }
}
impl Drop for GlobalMenuRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}
impl GlobalDispatch<wire::CutefishGlobalMenuV1, GlobalData> for ProtocolState {
    fn can_view(client: Client, data: &GlobalData) -> bool {
        data.gate
            .is_supervised_shell(&client, ShellComponent::Panel)
    }
    fn bind(
        state: &mut Self,
        display: &DisplayHandle,
        client: &Client,
        r: New<wire::CutefishGlobalMenuV1>,
        data: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        let native = init.init(r, data.clone());
        if data.gate.is_supervised_shell(client, ShellComponent::Panel)
            && let Some(owner) = state.global_menu.upgrade()
            && owner.bind(native, &state.surfaces).is_ok()
        {
            return;
        }
        client.kill(
            display,
            wayland_backend::protocol::ProtocolError {
                code: 3,
                object_id: 1,
                object_interface: "wl_display".into(),
                message: "Global menu binding unavailable".into(),
            },
        );
    }
}
impl Dispatch<wire::CutefishGlobalMenuV1, GlobalData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &wire::CutefishGlobalMenuV1,
        request: wire::Request,
        data: &GlobalData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(owner) = state.global_menu.upgrade() else {
            return;
        };
        if !data.gate.is_supervised_shell(client, ShellComponent::Panel)
            || !owner.is_binding(resource)
            || !owner.legacy_actions_allowed()
        {
            return;
        }
        match request {
            wire::Request::Open { revision, id } => owner.open(revision, id),
            wire::Request::Close { revision, id } => owner.close(revision, id),
            wire::Request::Activate {
                revision,
                id,
                serial,
            } => owner.activate(state, client, revision, id, serial),
            wire::Request::Destroy => owner.unbind(resource),
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        resource: &wire::CutefishGlobalMenuV1,
        _: &GlobalData,
    ) {
        if let Some(owner) = state.global_menu.upgrade() {
            owner.unbind(resource);
        }
    }
}

impl Dispatch<wire::CutefishGlobalMenuV1, ScopedMenuData> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        resource: &wire::CutefishGlobalMenuV1,
        request: wire::Request,
        _: &ScopedMenuData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // The current passive Panel is observation-only. Submenu preparation,
        // close and activation must wait for their own proven scoped
        // operation/serial contract, rather than inherit the legacy gate.
        if ScopedMenuData::destroy_only(&request)
            && let Some(owner) = state.global_menu.upgrade()
        {
            owner.remove_scoped(&resource.id(), false);
        }
    }

    fn destroyed(
        state: &mut Self,
        _: ClientId,
        resource: &wire::CutefishGlobalMenuV1,
        _: &ScopedMenuData,
    ) {
        if let Some(owner) = state.global_menu.upgrade() {
            owner.remove_scoped(&resource.id(), false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    mod registrar_lifecycle;
    use crate::compositor::menu_model::MenuSignals;
    #[derive(Default)]
    struct Model {
        items: BTreeMap<i32, MenuItem>,
        signals: MenuSignals,
        actions: RefCell<Vec<(i32, &'static str)>>,
    }
    impl MenuModel for Model {
        fn item(&self, id: i32) -> Option<MenuItem> {
            self.items.get(&id).cloned()
        }
        fn refresh(&self, _: i32) {}
        fn prepare(&self, id: i32) {
            self.actions.borrow_mut().push((id, "prepare"));
        }
        fn opened(&self, id: i32) {
            self.actions.borrow_mut().push((id, "open"));
        }
        fn closed(&self, id: i32) {
            self.actions.borrow_mut().push((id, "close"));
        }
        fn activate(&self, id: i32) {
            self.actions.borrow_mut().push((id, "activate"));
        }
        fn signals(&self) -> &MenuSignals {
            &self.signals
        }
    }
    fn item(id: i32, parent: i32, children: Vec<i32>) -> MenuItem {
        MenuItem {
            id,
            parent,
            has_submenu: !children.is_empty(),
            children,
            label: format!("Item {id}"),
            ..Default::default()
        }
    }
    fn snapshot(items: Vec<MenuItem>) -> Snapshot {
        Snapshot::collect(
            "App".into(),
            1,
            Some(Rc::new(Model {
                items: items.into_iter().map(|i| (i.id, i)).collect(),
                ..Default::default()
            })),
        )
    }
    #[test]
    fn scoped_menu_scope_never_enters_legacy_action_path() {
        for optional in [false, true] {
            let scoped = BindingScope::Scoped {
                role: Weak::new(),
                optional,
                _retirement: Subscription::default(),
            };
            assert_eq!(scoped.optional_observation(), optional);
            assert!(!scoped.legacy_actions());
        }
        assert!(BindingScope::Legacy.legacy_actions());
        assert!(!BindingScope::Legacy.optional_observation());
        assert!(ScopedMenuData::destroy_only(&wire::Request::Destroy));
        for request in [
            wire::Request::Open { revision: 1, id: 1 },
            wire::Request::Close { revision: 1, id: 1 },
            wire::Request::Activate {
                revision: 1,
                id: 1,
                serial: 1,
            },
        ] {
            assert!(!ScopedMenuData::destroy_only(&request));
        }
    }
    #[test]
    fn snapshot_actions_only_use_reachable_enabled_leaves_and_submenus() {
        let mut disabled = item(4, 0, vec![5]);
        disabled.enabled = false;
        let mut hidden = item(6, 0, vec![]);
        hidden.visible = false;
        let mut separator = item(7, 0, vec![]);
        separator.separator = true;
        let s = snapshot(vec![
            item(0, -1, vec![1, 4, 6, 7]),
            item(1, 0, vec![2]),
            item(2, 1, vec![]),
            item(3, 0, vec![]),
            disabled,
            item(5, 4, vec![]),
            hidden,
            separator,
        ]);
        assert!(s.permits(1, true) && s.permits(2, false));
        assert!(
            !s.permits(1, false)
                && !s.permits(3, false)
                && !s.permits(4, true)
                && !s.permits(5, false)
                && !s.permits(6, false)
                && !s.permits(7, false)
        );
    }
    #[test]
    fn snapshot_rejects_foreign_parent_cycles_and_excessive_data() {
        let wrong = snapshot(vec![item(0, -1, vec![1]), item(1, 7, vec![])]);
        assert!(wrong.limited && wrong.rows.is_empty() && !wrong.permits(1, false));
        let cyclic = snapshot(vec![item(0, -1, vec![1]), item(1, 0, vec![1])]);
        assert!(cyclic.limited && cyclic.model.is_none());
        let mut huge = item(1, 0, vec![]);
        huge.label = "x".repeat(MAX_STRING + 1);
        let long = snapshot(vec![item(0, -1, vec![1]), huge]);
        assert!(long.limited && long.rows.is_empty());
    }
    // Actual Wayland registry, scoped socketpair identities and WM-backed
    // ApplicationMenu, without user's filesystem registry or host D-Bus.
    mod client_wire {
        #![allow(
            dead_code,
            non_camel_case_types,
            non_snake_case,
            unused_unsafe,
            unused_variables,
            unused_imports,
            missing_docs,
            clippy::all
        )]
        use wayland_client;
        use wayland_client::protocol::*;
        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/cutefish-global-menu-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/cutefish-global-menu-v1.xml");
    }
    mod layer_wire {
        #![allow(
            dead_code,
            non_camel_case_types,
            non_snake_case,
            unused_unsafe,
            unused_variables,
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
    use client_wire::cutefish_global_menu_v1 as cw;
    use layer_wire::{zwlr_layer_shell_v1 as layer_shell, zwlr_layer_surface_v1 as layer};
    use std::{
        os::unix::net::UnixStream,
        sync::mpsc::{self, Receiver},
        thread,
        time::{Duration, Instant},
    };
    use wayland_client::{
        Connection as ClientConnection, QueueHandle,
        globals::{GlobalListContents, registry_queue_init},
        protocol::{
            wl_buffer, wl_compositor, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm,
            wl_shm_pool, wl_surface,
        },
    };
    #[derive(Default)]
    struct PeerState {
        revision: u32,
        rows: Vec<i32>,
        title: String,
        configure: Option<(u32, u32, u32)>,
        press: Option<u32>,
    }
    macro_rules! no_peer_events {
        ($module:ident, $ty:ident) => {
            impl wayland_client::Dispatch<$module::$ty, ()> for PeerState {
                fn event(
                    _: &mut Self,
                    _: &$module::$ty,
                    _: $module::Event,
                    _: &(),
                    _: &ClientConnection,
                    _: &QueueHandle<Self>,
                ) {
                }
            }
        };
    }
    no_peer_events!(wl_buffer, WlBuffer);
    no_peer_events!(wl_compositor, WlCompositor);
    no_peer_events!(wl_output, WlOutput);
    no_peer_events!(wl_seat, WlSeat);
    no_peer_events!(wl_shm, WlShm);
    no_peer_events!(wl_shm_pool, WlShmPool);
    no_peer_events!(wl_surface, WlSurface);
    no_peer_events!(layer_shell, ZwlrLayerShellV1);
    impl wayland_client::Dispatch<layer::ZwlrLayerSurfaceV1, ()> for PeerState {
        fn event(
            s: &mut Self,
            _: &layer::ZwlrLayerSurfaceV1,
            e: layer::Event,
            _: &(),
            _: &ClientConnection,
            _: &QueueHandle<Self>,
        ) {
            if let layer::Event::Configure {
                serial,
                width,
                height,
            } = e
            {
                s.configure = Some((serial, width, height));
            }
        }
    }
    impl wayland_client::Dispatch<wl_pointer::WlPointer, ()> for PeerState {
        fn event(
            s: &mut Self,
            _: &wl_pointer::WlPointer,
            e: wl_pointer::Event,
            _: &(),
            _: &ClientConnection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_pointer::Event::Button {
                serial,
                state: wayland_client::WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } = e
            {
                s.press = Some(serial);
            }
        }
    }
    impl wayland_client::Dispatch<wl_registry::WlRegistry, GlobalListContents> for PeerState {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &ClientConnection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl wayland_client::Dispatch<cw::CutefishGlobalMenuV1, ()> for PeerState {
        fn event(
            s: &mut Self,
            _: &cw::CutefishGlobalMenuV1,
            event: cw::Event,
            _: &(),
            _: &ClientConnection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                cw::Event::Begin {
                    revision, title, ..
                } => {
                    s.revision = revision;
                    s.title = title;
                    s.rows.clear();
                }
                cw::Event::Item { id, .. } => s.rows.push(id),
                cw::Event::Done { revision } => assert_eq!(s.revision, revision),
                cw::Event::ActivationRequested { .. } => {}
                cw::Event::Unavailable => panic!("legacy v1 received v2 event"),
            }
        }
    }
    fn receive<T>(server: &Rc<Server<ProtocolState>>, ev: &Rc<EventLoop>, rx: &Receiver<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match rx.try_recv() {
                Ok(v) => return v,
                Err(mpsc::TryRecvError::Disconnected) => panic!("global-menu peer disconnected"),
                _ => {}
            }
            assert!(Instant::now() < deadline, "global-menu peer timed out");
            server.dispatch(Duration::ZERO).unwrap();
            server.flush().unwrap();
            ev.dispatch().unwrap();
            thread::yield_now();
        }
    }
    #[test]
    fn real_consumer_wire_focus_revision_and_secure_scope() {
        use crate::{
            compositor::output::Output,
            core::main_loop::MainLoop,
            input::{evdev_codes as evdev, seat::Seat},
            scene::scene::Scene,
            wayland::{
                privileged_client::PrivilegedClients,
                protocols::{
                    layer_shell::create_layer_shell_global,
                    wl_compositor::create_compositor_global, wl_seat::create_seat_global,
                    wl_shm::create_shm_global,
                },
            },
            wm::window_manager::WindowInit,
        };
        use lawn_toolkit::base::{
            application_registry::ApplicationRegistry,
            geometry::{PointF, Rect, Size},
        };
        let main = MainLoop::new().unwrap();
        let ev = main.event_loop();
        let scene = Scene::default();
        let tree = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
        let seat = Seat::new();
        let manager = WindowManager::new(tree.clone(), ev.clone(), Some(seat.clone()));
        tree.mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 900, 600)))
            .unwrap();
        let session = SessionController::new(None, None, SessionState::Active);
        let server = ProtocolState::create_server(tree.clone(), false).unwrap();
        create_compositor_global(&server.handle());
        create_shm_global(&server.handle());
        create_seat_global(&server, seat.clone()).unwrap();
        create_layer_shell_global(&server, &manager).unwrap();
        let outputs = server.with_state(|s| s.outputs.clone()).unwrap();
        let _output = outputs.create(
            &server.handle(),
            Output {
                pixel_size: Size::new(900, 600),
                logical_extent: Size::new(900, 600),
                refresh_milli_hz: 60000,
                ..Default::default()
            },
            ev,
        );
        let privileges = PrivilegedClients::new(&server);
        let runtime =
            GlobalMenuRuntime::register(&server, ev, &manager, &session, privileges.gate(), None)
                .unwrap();
        let apps = RegistryApplications::with_registry(
            ev,
            ApplicationRegistry::create(ev, vec![], vec![]),
            vec![],
        );
        runtime.ensure_source_with(&tree, apps).unwrap();
        let model = Rc::new(Model {
            items: [
                item(0, -1, vec![1]),
                item(1, 0, vec![2]),
                item(2, 1, vec![]),
                item(99, 0, vec![]),
            ]
            .into_iter()
            .map(|i| (i.id, i))
            .collect(),
            ..Default::default()
        });
        let window = tree
            .mutate(|t| {
                let surface = t.create_surface();
                let w = manager
                    .create_window(
                        t,
                        Some(surface),
                        WindowInit {
                            requested_size: Size::new(200, 100),
                            title: "Fixture global menu".into(),
                            application_id: "org.lawn.FixtureMenu".into(),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                t.set_main_menu(surface, Some(model.clone()));
                runtime
                    .source
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .windows
                    .activate(t, w.id());
                w
            })
            .unwrap();
        for _ in 0..5 {
            ev.dispatch().unwrap();
        }
        assert_eq!(runtime.active_window(), window.id());
        let factory = privileges.supervised_shell_connections();
        let (panel, panel_lease) = factory.create(ShellComponent::Panel).unwrap();
        panel_lease.activate(std::process::id()).unwrap();
        let (dock, dock_lease) = factory.create(ShellComponent::Dock).unwrap();
        dock_lease.activate(std::process::id()).unwrap();
        let (accepted, public) = UnixStream::pair().unwrap();
        server.insert_client(accepted).unwrap();
        for peer in [dock, public] {
            let (tx, rx) = mpsc::channel();
            let th = thread::spawn(move || {
                let conn = ClientConnection::from_socket(peer).unwrap();
                let (g, _) = registry_queue_init::<PeerState>(&conn).unwrap();
                tx.send(
                    g.contents()
                        .clone_list()
                        .iter()
                        .all(|g| g.interface != "cutefish_global_menu_v1"),
                )
                .unwrap();
            });
            assert!(receive(&server, ev, &rx));
            th.join().unwrap();
        }
        let (tx, rx) = mpsc::channel();
        let (go, run) = mpsc::channel();
        let th = thread::spawn(move || {
            let conn = ClientConnection::from_socket(panel).unwrap();
            let (g, mut q) = registry_queue_init::<PeerState>(&conn).unwrap();
            let mut s = PeerState::default();
            let qh = q.handle();
            let compositor: wl_compositor::WlCompositor = g.bind(&qh, 4..=4, ()).unwrap();
            let shm: wl_shm::WlShm = g.bind(&qh, 1..=1, ()).unwrap();
            let seat: wl_seat::WlSeat = g.bind(&qh, 5..=5, ()).unwrap();
            let _pointer = seat.get_pointer(&qh, ());
            let output: wl_output::WlOutput = g.bind(&qh, 4..=4, ()).unwrap();
            let layer_shell: layer_shell::ZwlrLayerShellV1 = g.bind(&qh, 1..=1, ()).unwrap();
            let surface = compositor.create_surface(&qh, ());
            let layer = layer_shell.get_layer_surface(
                &surface,
                Some(&output),
                layer_shell::Layer::Top,
                "global-menu-test".into(),
                &qh,
                (),
            );
            layer.set_size(0, 32);
            layer.set_anchor(layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right);
            surface.commit();
            q.roundtrip(&mut s).unwrap();
            let (serial, width, height) = s.configure.unwrap();
            assert_eq!((width, height), (900, 32));
            layer.ack_configure(serial);
            use std::{fs::File, os::fd::AsFd};
            let len = width as i32 * height as i32 * 4;
            let file = File::from(
                rustix::fs::memfd_create(
                    "panel-global-menu-fixture",
                    rustix::fs::MemfdFlags::CLOEXEC,
                )
                .unwrap(),
            );
            file.set_len(len as u64).unwrap();
            let pool = shm.create_pool(file.as_fd(), len, &qh, ());
            let pixels = pool.create_buffer(
                0,
                width as i32,
                height as i32,
                width as i32 * 4,
                wl_shm::Format::Argb8888,
                &qh,
                (),
            );
            pool.destroy();
            surface.attach(Some(&pixels), 0, 0);
            surface.commit();
            q.roundtrip(&mut s).unwrap();
            let menu: cw::CutefishGlobalMenuV1 = g.bind(&q.handle(), 1..=1, ()).unwrap();
            q.roundtrip(&mut s).unwrap();
            let first = s.revision;
            assert_ne!(first, 0);
            assert_eq!(s.rows, vec![1, 2]);
            menu.open(first, 1);
            // A privileged Panel is still not proof of user interaction.
            // No pointer/touch press was delivered on this connection.
            menu.activate(first, 2, 0);
            menu.activate(first, 99, 1);
            menu.activate(first, 1, 1);
            q.roundtrip(&mut s).unwrap();
            tx.send(s.revision).unwrap();
            run.recv().unwrap();
            q.roundtrip(&mut s).unwrap();
            let press = s.press.take().expect("actual Panel pointer press serial");
            assert_eq!(s.revision, first);
            menu.activate(first, 2, press);
            menu.activate(first, 2, press); // replay must not activate twice
            q.roundtrip(&mut s).unwrap();
            tx.send(s.revision).unwrap();
            run.recv().unwrap();
            q.roundtrip(&mut s).unwrap();
            let stale_press = s
                .press
                .take()
                .expect("second actual press before focus transition");
            assert_ne!(stale_press, press);
            assert_ne!(s.revision, first);
            assert_eq!(s.rows, vec![1, 2]);
            menu.activate(first, 2, stale_press); // old revision
            menu.activate(s.revision, 2, stale_press); // newer revision cannot launder old input
            q.roundtrip(&mut s).unwrap();
            tx.send(s.revision).unwrap();
            run.recv().unwrap();
            q.roundtrip(&mut s).unwrap();
            assert!(s.rows.is_empty() && s.title.is_empty());
            menu.activate(s.revision, 2, stale_press);
            q.roundtrip(&mut s).unwrap();
            tx.send(s.revision).unwrap();
        });
        let first = receive(&server, ev, &rx);
        assert_eq!(*model.actions.borrow(), vec![(1, "prepare"), (1, "open")]);
        assert!(
            manager
                .windows()
                .iter()
                .any(|w| w.role() == WindowRole::Layer && w.is_visible())
        );
        let click = |time| {
            tree.mutate(|t| {
                seat.on_pointer_motion(t, time, PointF::new(20., 10.), None);
                seat.on_pointer_button(
                    t,
                    time + 1000,
                    PointF::new(20., 10.),
                    evdev::BTN_LEFT,
                    true,
                );
                seat.on_pointer_button(
                    t,
                    time + 2000,
                    PointF::new(20., 10.),
                    evdev::BTN_LEFT,
                    false,
                );
            })
            .unwrap()
        };
        click(100000);
        go.send(()).unwrap();
        assert_eq!(receive(&server, ev, &rx), first);
        assert_eq!(
            *model.actions.borrow(),
            vec![(1, "prepare"), (1, "open"), (2, "activate")]
        );
        // Deliver another real press while the first menu owns focus, then
        // change the focused WM owner before releasing the peer's request.
        click(200000);
        let other = Rc::new(Model {
            items: model.items.clone(),
            ..Default::default()
        });
        let other_window = tree
            .mutate(|t| {
                let surface = t.create_surface();
                let w = manager
                    .create_window(
                        t,
                        Some(surface),
                        WindowInit {
                            requested_size: Size::new(200, 100),
                            title: "Second global menu".into(),
                            application_id: "org.lawn.OtherFixtureMenu".into(),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                t.set_main_menu(surface, Some(other.clone()));
                runtime
                    .source
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .windows
                    .activate(t, w.id());
                w
            })
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        while runtime.published.borrow().window != other_window.id() || runtime.dirty.get() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < deadline, "focus snapshot deadline");
            thread::yield_now();
        }
        go.send(()).unwrap();
        let second = receive(&server, ev, &rx);
        assert_ne!(first, second);
        assert_eq!(
            model
                .actions
                .borrow()
                .iter()
                .filter(|(_, a)| *a == "activate")
                .count(),
            1
        );
        assert!(model.actions.borrow().contains(&(1, "close")));
        assert!(other.actions.borrow().is_empty());
        session.set_sleeping(true);
        ev.dispatch().unwrap();
        go.send(()).unwrap();
        let third = receive(&server, ev, &rx);
        assert_ne!(second, third);
        assert!(other.actions.borrow().is_empty());
        th.join().unwrap();
        runtime.shutdown();
        drop(panel_lease);
    }
}
