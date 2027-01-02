//! Narrow, session-owned Dock task extensions to the existing foreign handles.
use super::*;
use crate::wm::desks::DesksObserver;
use std::{collections::HashSet, time::Instant};
use wayland_server::protocol::wl_surface;

#[path = "toplevel_task_application.rs"]
mod application;

#[path = "toplevel_task_roster.rs"]
mod roster;

#[path = "toplevel_task_scoped.rs"]
mod scoped;

#[cfg(test)]
#[path = "toplevel_task_roster_wire_tests.rs"]
mod roster_wire_tests;

pub mod task_protocol {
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
    use wayland_protocols::ext::foreign_toplevel_list::v1::server::*;
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_protocols::ext::foreign_toplevel_list::v1::server::__interfaces::*;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/lawn-toplevel-task-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/lawn-toplevel-task-v1.xml");
}
use task_protocol::{lawn_toplevel_task_manager_v1 as manager, lawn_toplevel_task_v1 as task};

pub(super) fn task_listable(t: &SurfaceHierarchy, w: &Window) -> bool {
    ForeignToplevelList::listable(t, w)
        && !w.is_retired()
        && w.root_surface().is_some_and(|s| t.surface(s).is_some())
        && !protected_family(w)
}
// The WM may apply activation/minimize to a transient group. Never expose
// control through a nominally ordinary member of a protected group.
pub(super) fn protected_family(w: &Window) -> bool {
    if w.is_protected_from_control() {
        return true;
    }
    let mut seen = HashSet::from([w.id()]);
    let mut pending = w.transient_children();
    if let Some(p) = w.transient_parent() {
        pending.push(p);
    }
    while let Some(w) = pending.pop() {
        if !seen.insert(w.id()) {
            continue;
        }
        if w.is_protected_from_control() {
            return true;
        }
        pending.extend(w.transient_children());
        if let Some(p) = w.transient_parent() {
            pending.push(p);
        }
    }
    false
}

// Server-owned metadata lineage; no client-provided role names, permissions,
// input or capture information enter these typed child dispatches.
struct ScopedManagerData(u64);
struct ScopedTaskData(u64);
struct ScopedManager {
    role: Weak<PassiveShellAssociation>,
    list: ObjectId,
}
struct ScopedTask {
    manager: ObjectId,
    list: ObjectId,
}
struct ManagerBinding {
    scope: Option<ScopedManager>,

    resource: WlWeak<manager::LawnToplevelTaskManagerV1>,
    available: Cell<bool>,
    edge: RefCell<Option<Weak<crate::wayland::protocols::layer_shell::LayerSurface>>>,
}
impl ManagerBinding {
    fn release_edge(&self, id: &ObjectId) {
        if let Some(layer) = self.edge.take().and_then(|weak| weak.upgrade()) {
            layer.withdraw_edge(id);
        }
    }
}
#[derive(PartialEq, Eq, Clone)]
struct Snapshot {
    flags: u32,
    desk: u32,
    output: String,
}
// Use the same retained WM metadata for ordinary task notifications and
// snapshot freshness checks. This does not authorize an action.
fn current_snapshot(owner: &ForeignToplevelList, e: &Entry) -> Option<Snapshot> {
    if !e.dock_listed.get() {
        return None;
    }
    let w = e.window.upgrade()?;
    if protected_family(&w) {
        return None;
    }
    let wm = owner.manager.upgrade()?;
    let mut flags = 0;
    if w.is_active() {
        flags |= 1;
    }
    if w.state_type() == WindowStateType::Minimized {
        flags |= 2;
    }
    if w.is_hidden() {
        flags |= 4;
    }
    if w.is_desk_hidden() {
        flags |= 8;
    }
    if wm.desks().is_visible_on_all_desks(&w) {
        flags |= 16;
    }
    if w.state_type() == WindowStateType::Maximized {
        flags |= 32;
    }
    if w.state_type() == WindowStateType::Fullscreen {
        flags |= 64;
    }
    if w.can_gracefully_close() {
        flags |= 128;
    }
    Some(Snapshot {
        flags,
        desk: wm.desks().desk_of(&w).map_or(0, |d| d.id()),
        output: e.source.output_name.borrow().clone(),
    })
}
struct TaskBinding {
    scope: Option<ScopedTask>,
    identity_since: Cell<Instant>,
    application: application::ApplicationBinding,
    resource: WlWeak<task::LawnToplevelTaskV1>,
    handle: ObjectId,
    entry: Weak<Entry>,
    last: RefCell<Option<Snapshot>>,
}
pub(super) struct TaskRuntime {
    grant: Option<Authorize>,
    global: RefCell<Option<GlobalId>>,
    managers: RefCell<HashMap<ObjectId, ManagerBinding>>,
    tasks: RefCell<HashMap<ObjectId, Rc<TaskBinding>>>,
    epoch: Cell<Instant>,
    // Monotonic successful observation receipts, scoped to this owner.
    // This counter is not task identity or action authority.
    roster_revision: Cell<u64>,
}
impl TaskRuntime {
    pub(super) fn new(grant: Option<Authorize>) -> Self {
        Self {
            grant,
            global: Default::default(),
            managers: Default::default(),
            tasks: Default::default(),
            epoch: Cell::new(Instant::now()),
            roster_revision: Cell::new(0),
        }
    }
    pub(super) fn has_handle(&self, id: &ObjectId) -> bool {
        self.tasks
            .borrow()
            .values()
            .any(|b| b.scope.is_none() && &b.handle == id)
    }
    pub(super) fn enabled(&self) -> bool {
        self.grant.is_some()
    }
    pub(super) fn granted(&self, c: &Client) -> bool {
        self.grant.as_ref().is_some_and(|a| a(c))
    }
    pub(super) fn register(
        &self,
        server: &Rc<Server<ProtocolState>>,
        wm: &Rc<WindowManager>,
        owner: &Rc<ForeignToplevelList>,
        grant: Option<Authorize>,
    ) {
        if let Some(authorize) = grant {
            self.global.replace(Some(
                server
                    .handle()
                    .create_global::<ProtocolState, manager::LawnToplevelTaskManagerV1, _>(
                        3,
                        GlobalData {
                            id: owner.id,
                            authorize,
                        },
                    ),
            ));
            let observer: Rc<dyn DesksObserver> = owner.clone();
            wm.desks().add_observer(&observer);
        }
    }
    pub(super) fn shutdown(&self, owner: &ForeignToplevelList) {
        if let Some(global) = self.global.take() {
            if let Some(server) = owner.server.upgrade() {
                server.handle().remove_global::<ProtocolState>(global);
            }
        }
        for (id, b) in self.managers.borrow_mut().drain() {
            b.release_edge(&id);
            if let Ok(r) = b.resource.upgrade() {
                r.available(0);
            }
        }
        self.close_matching(|_| true);
    }
    fn close_matching(&self, f: impl Fn(&TaskBinding) -> bool) {
        let mut tasks = self.tasks.borrow_mut();
        tasks.retain(|_, b| {
            if !f(b) {
                return true;
            }
            if let Ok(r) = b.resource.upgrade() {
                r.closed();
            }
            false
        });
    }
    pub(super) fn close_handle(&self, id: &ObjectId) {
        self.close_matching(|b| &b.handle == id);
    }
    pub(super) fn refresh(&self, owner: &ForeignToplevelList) {
        let scoped: Vec<_> = self
            .managers
            .borrow()
            .iter()
            .filter(|(_, binding)| binding.scope.is_some())
            .map(|(id, binding)| (id.clone(), binding.resource.clone()))
            .collect();
        for (id, resource) in scoped {
            if !resource
                .upgrade()
                .ok()
                .and_then(|r| r.client())
                .is_some_and(|client| self.scoped_manager_current(owner, &id, &client).is_some())
            {
                self.retire_scoped_manager(&id, true);
            }
        }
        for (id, b) in self.managers.borrow().iter() {
            if b.scope.is_some() {
                continue;
            }
            if let Ok(r) = b.resource.upgrade() {
                let available = r.client().is_some_and(|c| owner.dock_authorized(&c));
                if !available {
                    b.release_edge(id);
                }
                if b.available.replace(available) != available {
                    r.available(u32::from(available));
                }
            }
        }
        // Collect stale exact task IDs without holding the task map mutably
        // across the scoped validation (which reads the canonical binding).
        let stale: Vec<_> = self.tasks.borrow().values().cloned().collect();
        for binding in stale {
            if binding.scope.is_none() {
                continue;
            }
            if !binding
                .resource
                .upgrade()
                .ok()
                .and_then(|r| r.client())
                .is_some_and(|client| self.scoped_task_current(owner, &binding, &client).is_some())
            {
                let id = binding.resource.id();
                self.close_matching(|task| task.resource.id() == id);
            }
        }
        self.close_matching(|b| {
            b.scope.is_none()
                && b.resource
                    .upgrade()
                    .ok()
                    .and_then(|r| r.client())
                    .is_none_or(|c| !owner.dock_authorized(&c))
        });
    }
    pub(super) fn session_transition(&self, owner: &ForeignToplevelList) {
        self.epoch.set(Instant::now());
        self.refresh(owner);
    }
    pub(super) fn identity_changed(&self, w: &Window) {
        let now = Instant::now();
        for task in self.tasks.borrow().values() {
            if task
                .entry
                .upgrade()
                .and_then(|e| e.window.upgrade())
                .is_some_and(|member| member.id() == w.id())
            {
                task.identity_since.set(now);
            }
        }
    }
    pub(super) fn send_window(
        &self,
        owner: &ForeignToplevelList,
        w: &Window,
        tree: &SurfaceHierarchy,
    ) {
        if let Some(e) = owner.entry(w) {
            self.send_entry_in(owner, &e, tree);
        }
    }
    /// Desk and pinned state are inherited from the transient root. Changing
    /// a parent may change both for a whole subtree without changing its
    /// visibility or issuing a separate desk-assignment notification.
    pub(super) fn send_transient_subtree(
        &self,
        owner: &ForeignToplevelList,
        root: &Window,
        tree: &SurfaceHierarchy,
    ) {
        if !self.enabled() {
            return;
        }
        self.send_window(owner, root, tree);
        let mut seen = HashSet::from([root.id()]);
        let mut pending = root.transient_children();
        while let Some(w) = pending.pop() {
            if seen.insert(w.id()) {
                self.send_window(owner, &w, tree);
                pending.extend(w.transient_children());
            }
        }
    }
    pub(super) fn send_entry(&self, owner: &ForeignToplevelList, e: &Rc<Entry>) {
        self.send_entry_inner(owner, e, None);
    }
    pub(super) fn send_entry_in(
        &self,
        owner: &ForeignToplevelList,
        e: &Rc<Entry>,
        tree: &SurfaceHierarchy,
    ) {
        self.send_entry_inner(owner, e, Some(tree));
    }
    fn send_entry_inner(
        &self,
        owner: &ForeignToplevelList,
        e: &Rc<Entry>,
        tree: Option<&SurfaceHierarchy>,
    ) {
        let bindings: Vec<_> = self
            .tasks
            .borrow()
            .values()
            .filter(|b| b.entry.ptr_eq(&Rc::downgrade(e)))
            .cloned()
            .collect();
        for b in bindings {
            let Ok(r) = b.resource.upgrade() else {
                continue;
            };
            let Some(client) = r.client() else {
                continue;
            };
            if b.scope.is_some() {
                let Some(tree) = tree else {
                    continue;
                };
                if !self
                    .scoped_task_current(owner, &b, &client)
                    .is_some_and(|entry| {
                        Rc::ptr_eq(&entry, e)
                            && entry.window.upgrade().is_some_and(|w| {
                                owner
                                    .manager
                                    .upgrade()
                                    .is_some_and(|wm| wm.surface_dispatcher().owns_hierarchy(tree))
                                    && task_listable(tree, &w)
                            })
                    })
                {
                    continue;
                }
            } else if !owner.dock_authorized(&client) {
                continue;
            }
            let Some(snapshot) = current_snapshot(owner, e) else {
                continue;
            };
            if b.last.borrow().as_ref() == Some(&snapshot) {
                continue;
            }
            *b.last.borrow_mut() = Some(snapshot.clone());
            r.state(
                task::State::from_bits_truncate(snapshot.flags),
                snapshot.desk,
                snapshot.output.clone(),
            );
            r.done();
        }
    }
}
impl DesksObserver for ForeignToplevelList {
    fn on_window_desk_changed(&self, _: &Window) {
        // A transient family may follow its root to another inactive desk
        // without a separate child notification. Refresh the existing
        // tracked task snapshots; send_entry suppresses unchanged events.
        let entries: Vec<_> = self.entries.borrow().values().cloned().collect();
        for entry in &entries {
            self.tasks.send_entry(self, entry);
        }
        // This existing observer does not carry the hierarchy. Replay only
        // through its native owner boundary; the deferred pass rereads the
        // canonical window/task maps instead of retaining old state.
        if self
            .tasks
            .tasks
            .borrow()
            .values()
            .any(|binding| binding.scope.is_some())
            && let Some(wm) = self.manager.upgrade()
        {
            let owner = self.this.clone();
            wm.surface_dispatcher().mutate_when_idle(move |tree| {
                if let Some(owner) = owner.upgrade() {
                    let entries: Vec<_> = owner.entries.borrow().values().cloned().collect();
                    for entry in entries {
                        owner.tasks.send_entry_in(&owner, &entry, tree);
                    }
                }
            });
        }
    }
}
fn owner_from(s: &ProtocolState, id: &u64) -> Option<Rc<ForeignToplevelList>> {
    s.foreign_toplevel_lists.get(id).and_then(Weak::upgrade)
}
impl GlobalDispatch<manager::LawnToplevelTaskManagerV1, GlobalData> for ProtocolState {
    fn can_view(client: Client, data: &GlobalData) -> bool {
        (data.authorize)(&client)
    }
    fn bind(
        s: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        n: New<manager::LawnToplevelTaskManagerV1>,
        data: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        let r = init.init(n, data.id);
        let Some(owner) = owner_from(s, &data.id).filter(|o| o.tasks.granted(client)) else {
            r.post_error(manager::Error::Unauthorized, "Dock task authority required");
            return;
        };
        let available = owner.dock_authorized(client);
        owner.tasks.managers.borrow_mut().insert(
            r.id(),
            ManagerBinding {
                scope: None,
                resource: r.downgrade(),
                available: Cell::new(available),
                edge: Default::default(),
            },
        );
        r.available(u32::from(available));
    }
}
impl Dispatch<manager::LawnToplevelTaskManagerV1, u64> for ProtocolState {
    fn request(
        s: &mut Self,
        client: &Client,
        resource: &manager::LawnToplevelTaskManagerV1,
        request: manager::Request,
        id: &u64,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::SnapshotRoster { list, cookie } = &request {
            roster::observe(s, client, resource, id, list, *cookie);
            return;
        }
        if let manager::Request::SetEdgePolicy {
            surface,
            mode,
            rest_thickness,
            edge_reach,
            hold_open,
        } = &request
        {
            use crate::wm::dock_layout_manager::DockAutoHideBehavior;
            let Some(owner) = owner_from(s, id).filter(|o| o.dock_authorized(client)) else {
                return;
            };
            if !surface.client().is_some_and(|c| c.id() == client.id())
                || !(1..=4096).contains(rest_thickness)
                || *edge_reach > 4096
                || *hold_open > 1
            {
                return;
            }
            let behavior = match mode {
                0 => DockAutoHideBehavior::Never,
                1 => DockAutoHideBehavior::Always,
                2 => DockAutoHideBehavior::WhenObstructed,
                _ => return,
            };
            let Some(root) = s.surface_resources.surface_from_resource(surface) else {
                return;
            };
            let Some(layer) = s.layer_surfaces.values().find(|l| l.is_root(root)).cloned() else {
                return;
            };
            let key = resource.id();
            // One live target per manager. A client must not leave another
            // output's old policy hanging when its physical role is replaced.
            let prior = owner
                .tasks
                .managers
                .borrow()
                .get(&key)
                .and_then(|b| b.edge.borrow().as_ref().and_then(Weak::upgrade));
            if s.mutate_surfaces(|t| {
                layer.set_edge_policy(
                    t,
                    key.clone(),
                    behavior,
                    *rest_thickness as i32,
                    *edge_reach as i32,
                    *hold_open != 0,
                )
            }) == Some(true)
            {
                if let Some(old) = prior.filter(|l| !Rc::ptr_eq(l, &layer)) {
                    old.withdraw_edge(&key);
                }
                if let Some(b) = owner.tasks.managers.borrow().get(&key) {
                    b.edge.replace(Some(Rc::downgrade(&layer)));
                }
            }
            return;
        }
        if let manager::Request::GetTask { id: new, toplevel } = request {
            let r = init.init(new, *id);
            let Some(owner) = owner_from(s, id).filter(|o| o.dock_authorized(client)) else {
                r.closed();
                return;
            };
            if toplevel.data::<u64>() != Some(id)
                || !toplevel.client().is_some_and(|c| c.id() == client.id())
            {
                r.closed();
                return;
            }
            let entry = owner
                .handles
                .borrow()
                .get(&toplevel.id())
                .and_then(Weak::upgrade);
            let Some(e) = entry
                .filter(|e| {
                    e.dock_listed.get()
                        && e.handles
                            .borrow()
                            .iter()
                            .any(|issued| !issued.scoped && issued.resource.id() == toplevel.id())
                })
                .filter(|e| {
                    e.window
                        .upgrade()
                        .is_some_and(|w| s.surfaces.read(|t| task_listable(t, &w)))
                })
            else {
                r.closed();
                return;
            };
            let binding = Rc::new(TaskBinding {
                scope: None,
                identity_since: Cell::new(Instant::now()),
                application: Default::default(),
                resource: r.downgrade(),
                handle: toplevel.id(),
                entry: Rc::downgrade(&e),
                last: Default::default(),
            });
            owner
                .tasks
                .tasks
                .borrow_mut()
                .insert(r.id(), binding.clone());
            application::attach(s, &owner, &binding, &e);
            owner.tasks.send_entry(&owner, &e);
        }
    }
    fn destroyed(s: &mut Self, _: ClientId, r: &manager::LawnToplevelTaskManagerV1, id: &u64) {
        if let Some(owner) = owner_from(s, id) {
            let binding = owner.tasks.managers.borrow_mut().remove(&r.id());
            if let Some(b) = binding {
                b.release_edge(&r.id());
            }
        }
    }
}
enum Action {
    Activate,
    Minimize,
    Restore,
    Close,
    CloseGroup(Vec<u8>),
    AppMenu(Option<(u32, i32)>),
}
fn apply_action(
    s: &ProtocolState,
    owner: &ForeignToplevelList,
    client: &Client,
    b: &TaskBinding,
    action: Action,
    serial: u32,
) -> bool {
    if b.scope.is_some() || !owner.dock_authorized(client) {
        return false;
    }
    let Some(w) = b
        .entry
        .upgrade()
        .filter(|e| e.dock_listed.get())
        .and_then(|e| e.window.upgrade())
    else {
        return false;
    };
    let Some(wm) = owner.manager.upgrade() else {
        return false;
    };
    let Some(server) = owner.server.upgrade() else {
        return false;
    };
    let tracker = server.serial_tracker();
    let Some(interaction) = tracker.task_interaction_since(serial, client, owner.tasks.epoch.get())
    else {
        return false;
    };
    let Ok(resource) = wl_surface::WlSurface::from_id(&server.handle(), interaction.surface) else {
        return false;
    };
    let Some(origin) = s.surface_resources.surface_from_resource(&resource) else {
        return false;
    };
    s.mutate_surfaces(|t| {
        if !wm.has_window(&w) || !task_listable(t, &w) {
            return false;
        }
        if !wm.window_for_surface(t, origin).is_some_and(|w| {
            w.role() == WindowRole::Layer
                && w.is_visible()
                && !w.is_presentation_hidden()
                && (w.native_dock_policy().is_none()
                    || wm.dock_layout().auto_hide_state(&w)
                        != crate::wm::dock_layout_manager::DockAutoHideState::Hidden)
        }) {
            return false;
        }
        if !tracker.consume_activation_serial(serial, client) {
            return false;
        }
        match action {
            Action::Activate => {
                if w.is_hidden() {
                    w.set_hidden(t, false);
                }
                if w.state_type() == WindowStateType::Minimized {
                    w.restore(t);
                }
                let Some(target) = wm.activation().activatable_for(&w) else {
                    return false;
                };
                if protected_family(&target) {
                    return false;
                }
                wm.activation().activate(t, Some(&w));
                wm.activation()
                    .active_window()
                    .is_some_and(|a| a.id() == target.id())
            }
            Action::Minimize => {
                if w.state_type() != WindowStateType::Minimized {
                    w.minimize(t);
                }
                w.state_type() == WindowStateType::Minimized
            }
            Action::Restore => {
                if w.state_type() != WindowStateType::Minimized {
                    return false;
                }
                w.restore(t);
                w.state_type() != WindowStateType::Minimized
            }
            Action::Close => w.request_graceful_close(),
            Action::CloseGroup(ref ids) => {
                application::close_group(s, owner, client, &w, t, ids, serial)
            }
            Action::AppMenu(payload) => application::menu_action(b, &w, t, payload),
        }
    })
    .unwrap_or(false)
}
impl Dispatch<task::LawnToplevelTaskV1, u64> for ProtocolState {
    fn request(
        s: &mut Self,
        client: &Client,
        r: &task::LawnToplevelTaskV1,
        request: task::Request,
        id: &u64,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let (action, serial, cookie) = match request {
            task::Request::Activate { serial, cookie } => (Action::Activate, serial, cookie),
            task::Request::Minimize { serial, cookie } => (Action::Minimize, serial, cookie),
            task::Request::Restore { serial, cookie } => (Action::Restore, serial, cookie),
            task::Request::CloseGroup {
                serial,
                cookie,
                members,
            } => (Action::CloseGroup(members), serial, cookie),
            task::Request::ActivateMenu {
                serial,
                cookie,
                revision,
                item,
            } => (Action::AppMenu(Some((revision, item))), serial, cookie),
            task::Request::PrepareMenu { serial, cookie } => {
                (Action::AppMenu(None), serial, cookie)
            }
            task::Request::Close { serial, cookie } => (Action::Close, serial, cookie),
            _ => return,
        };
        let Some(owner) = owner_from(s, id) else {
            return;
        };
        owner.refresh_authorization();
        let binding = owner.tasks.tasks.borrow().get(&r.id()).cloned();
        let Some(b) = binding else {
            return;
        };
        let accepted = apply_action(s, &owner, client, &b, action, serial);
        if owner.tasks.tasks.borrow().contains_key(&r.id()) {
            r.result(
                cookie,
                if accepted {
                    task::ActionResult::Accepted
                } else {
                    task::ActionResult::Denied
                },
            );
            if let Some(e) = b.entry.upgrade() {
                owner.tasks.send_entry(&owner, &e);
            }
        }
    }
    fn destroyed(s: &mut Self, _: ClientId, r: &task::LawnToplevelTaskV1, id: &u64) {
        if let Some(owner) = owner_from(s, id) {
            if let Some(b) = owner.tasks.tasks.borrow_mut().remove(&r.id()) {
                owner.previews.close_handle(&b.handle);
            }
        }
    }
}
