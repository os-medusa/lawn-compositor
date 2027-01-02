use super::{ProtocolState, layer_shell::PassiveShellAssociation};
#[path = "dock_preview.rs"]
mod dock_preview;
#[path = "toplevel_task.rs"]
mod tasks;
use crate::{
    compositor::{
        capture_source::{CaptureKind, CaptureSource},
        sub_surface::{OutputViewsObserver, SurfaceHierarchy},
    },
    wayland::server::Server,
    wm::{
        types::{WindowRole, WindowStateType},
        window::{Window, WindowObserverId},
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
        window_observer::WindowObserver,
    },
};
pub(crate) use dock_preview::wire as dock_preview_protocol;
use lawn_toolkit::base::{geometry::Rect, signal::Subscription};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    io,
    rc::{Rc, Weak},
    sync::Arc,
};
use tasks::TaskRuntime;
pub use tasks::task_protocol;
use wayland_protocols::ext::foreign_toplevel_list::v1::server::{
    ext_foreign_toplevel_handle_v1 as handle, ext_foreign_toplevel_list_v1 as list,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId, ObjectId},
};
pub type Authorize = Arc<dyn Fn(&Client) -> bool + Send + Sync>;
pub type ShadowBounds = Rc<dyn Fn(&Window) -> Rect>;
#[derive(Clone)]
pub struct GlobalData {
    id: u64,
    authorize: Authorize,
}
struct ClientBinding {
    resource: WlWeak<list::ExtForeignToplevelListV1>,
    stopped: Cell<bool>,
    // A scoped Dock list is not a legacy Dock or capture binding.
    scope: Option<ScopedDockList>,
}
struct ScopedDockList {
    role: Weak<PassiveShellAssociation>,
    _retirement: Subscription,
}
// The issued handle keeps the exact list identity that announced it.
// Scoped metadata handles terminate with that list and never resolve
// to capture. Legacy task/preview/list lineage remains unchanged.
struct AnnouncedHandle {
    resource: WlWeak<handle::ExtForeignToplevelHandleV1>,
    list_id: ObjectId,
    scoped: bool,
}
struct Entry {
    window: Weak<Window>,
    identifier: String,
    source: Rc<CaptureSource>,
    shadowed: Rc<CaptureSource>,
    output_view_id: RefCell<Option<String>>,
    listed: Cell<bool>,
    dock_listed: Cell<bool>,
    observer: Cell<Option<WindowObserverId>>,
    handles: RefCell<Vec<AnnouncedHandle>>,
}
pub struct ForeignToplevelList {
    this: Weak<Self>,
    authorize: Authorize,
    tasks: TaskRuntime,
    previews: dock_preview::Previews,
    session: RefCell<
        Option<(
            Rc<crate::session::session_controller::SessionController>,
            crate::session::session_controller::SessionObserverId,
        )>,
    >,
    id: u64,
    server: Weak<Server<ProtocolState>>,
    manager: Weak<WindowManager>,
    global: RefCell<Option<GlobalId>>,
    observer: Cell<Option<ManagerObserverId>>,
    output_observer: RefCell<Option<Rc<OutputViewsObserver>>>,
    output_visibility: RefCell<Option<Subscription>>,
    shadow_bounds: RefCell<Option<ShadowBounds>>,
    clients: RefCell<HashMap<ObjectId, Rc<ClientBinding>>>,
    entries: RefCell<BTreeMap<u64, Rc<Entry>>>,
    handles: RefCell<HashMap<ObjectId, Weak<Entry>>>,
}
impl ForeignToplevelList {
    fn capture_authorized(&self, c: &Client) -> bool {
        (self.authorize)(c)
            && self
                .session
                .borrow()
                .as_ref()
                // Preserve the existing foreign-list metadata contract.
                // Pixel capture has the stronger independent seat/sleep gate.
                .is_none_or(|(s, _)| !s.is_blocked())
    }
    fn authorized(&self, c: &Client) -> bool {
        self.capture_authorized(c) || self.dock_authorized(c)
    }
    fn dock_authorized(&self, c: &Client) -> bool {
        self.tasks.granted(c)
            && self
                .session
                .borrow()
                .as_ref()
                .is_some_and(|(s, _)| s.allows_supervised_shell())
    }
    fn allowed_entry(&self, c: &Client, e: &Entry) -> bool {
        if self.tasks.granted(c) {
            self.dock_authorized(c) && Self::dock_entry(e)
        } else {
            self.capture_authorized(c) && e.listed.get()
        }
    }
    fn scoped_role_current(&self, client: &Client, role: &PassiveShellAssociation) -> bool {
        if self.global.borrow().is_none() || !self.tasks.enabled() {
            return false;
        }
        let Some(manager) = self.manager.upgrade() else {
            return false;
        };
        let session = self
            .session
            .borrow()
            .as_ref()
            .map(|(session, _)| session.clone());
        session.is_some_and(|session| role.dock_inventory_current(client, &session, &manager))
    }

    fn scoped_binding_current(&self, binding: &ClientBinding, client: &Client) -> bool {
        !binding.stopped.get()
            && binding
                .resource
                .upgrade()
                .ok()
                .and_then(|resource| resource.client())
                .is_some_and(|actual| actual.id() == client.id())
            && binding
                .scope
                .as_ref()
                .and_then(|scope| scope.role.upgrade())
                .is_some_and(|role| self.scoped_role_current(client, &role))
    }

    fn binding_is_dock(&self, binding: &ClientBinding, client: &Client) -> bool {
        binding.scope.is_some() || self.tasks.granted(client)
    }

    fn dock_entry(e: &Entry) -> bool {
        e.dock_listed.get()
            && e.window
                .upgrade()
                .is_some_and(|w| !tasks::protected_family(&w))
    }

    fn scoped_entry(e: &Entry) -> bool {
        Self::dock_entry(e) && e.window.upgrade().is_some_and(|w| !w.is_retired())
    }

    fn admitted_binding_entry(
        &self,
        binding: &ClientBinding,
        client: &Client,
        entry: &Entry,
    ) -> bool {
        if binding.scope.is_some() {
            self.scoped_binding_current(binding, client) && Self::scoped_entry(entry)
        } else {
            self.allowed_entry(client, entry)
        }
    }

    fn admitted_scoped_handle(&self, list_id: &ObjectId, client: &Client, entry: &Entry) -> bool {
        let binding = self.clients.borrow().get(list_id).cloned();
        binding.is_some_and(|binding| {
            binding.scope.is_some()
                && self.scoped_binding_current(&binding, client)
                && Self::scoped_entry(entry)
        })
    }

    /// Resolve only the original issued metadata handle, not a handle on
    /// another list, a previous incarnation or a capture list.
    fn scoped_task_entry(
        &self,
        client: &Client,
        list_id: &ObjectId,
        handle_id: &ObjectId,
    ) -> Option<Rc<Entry>> {
        let binding = self.clients.borrow().get(list_id).cloned()?;
        if binding.resource.id() != *list_id
            || binding
                .resource
                .upgrade()
                .ok()
                .and_then(|resource| resource.data::<u64>().copied())
                != Some(self.id)
            || !self.scoped_binding_current(&binding, client)
        {
            return None;
        }
        let entry = self.handles.borrow().get(handle_id)?.upgrade()?;
        let window = entry.window.upgrade()?;
        if !Self::scoped_entry(&entry) || !self.manager.upgrade()?.has_window(&window) {
            return None;
        }
        let valid = entry
            .handles
            .borrow()
            .iter()
            .filter(|issued| {
                issued.scoped
                    && issued.list_id == *list_id
                    && issued.resource.id() == *handle_id
                    && issued.resource.upgrade().ok().is_some_and(|resource| {
                        resource.data::<u64>() == Some(&self.id)
                            && resource
                                .client()
                                .is_some_and(|actual| actual.id() == client.id())
                    })
            })
            .count()
            == 1;
        valid.then_some(entry)
    }

    fn current_scoped_list(
        &self,
        client: &Client,
        role: &Rc<PassiveShellAssociation>,
    ) -> Option<ObjectId> {
        let clients = self.clients.borrow();
        let mut lists = clients.iter().filter(|(_, binding)| {
            binding
                .scope
                .as_ref()
                .and_then(|scope| scope.role.upgrade())
                .is_some_and(|actual| Rc::ptr_eq(&actual, role))
                && self.scoped_binding_current(binding, client)
        });
        let (id, binding) = lists.next()?;
        (binding.resource.id() == *id
            && binding
                .resource
                .upgrade()
                .ok()
                .and_then(|resource| resource.data::<u64>().copied())
                == Some(self.id)
            && lists.next().is_none())
        .then(|| id.clone())
    }

    /// Withdraw the entire scoped lineage before notifying its peer. The
    /// original capture list and ordinary Dock resources are not affected.
    fn retire_scoped_list(&self, list_id: &ObjectId, notify_finished: bool) {
        let binding = self
            .clients
            .borrow()
            .get(list_id)
            .filter(|binding| binding.scope.is_some())
            .cloned();
        let Some(binding) = binding else { return };
        let first = !binding.stopped.replace(true);
        self.clients.borrow_mut().remove(list_id);
        self.tasks.retire_scoped_list(list_id);
        let entries: Vec<_> = self.entries.borrow().values().cloned().collect();
        let mut handles = Vec::new();
        for entry in entries {
            entry.handles.borrow_mut().retain(|issued| {
                if issued.scoped && issued.list_id == *list_id {
                    self.handles.borrow_mut().remove(&issued.resource.id());
                    if let Ok(resource) = issued.resource.upgrade() {
                        handles.push(resource);
                    }
                    false
                } else {
                    true
                }
            });
        }
        for handle in handles {
            self.previews.close_handle(&handle.id());
            self.tasks.close_handle(&handle.id());
            handle.closed();
        }
        if first
            && notify_finished
            && let Ok(list) = binding.resource.upgrade()
        {
            list.finished();
        }
    }

    fn refresh_scoped_lists(&self) {
        let bindings: Vec<_> = self
            .clients
            .borrow()
            .iter()
            .filter(|(_, binding)| binding.scope.is_some())
            .map(|(id, binding)| (id.clone(), binding.clone()))
            .collect();
        for (id, binding) in bindings {
            if !binding
                .resource
                .upgrade()
                .ok()
                .and_then(|r| r.client())
                .is_some_and(|client| self.scoped_binding_current(&binding, &client))
            {
                self.retire_scoped_list(&id, true);
            }
        }
    }

    fn can_attach_scoped_list(&self, client: &Client, role: &Rc<PassiveShellAssociation>) -> bool {
        self.scoped_role_current(client, role)
            && !self.clients.borrow().values().any(|binding| {
                binding
                    .scope
                    .as_ref()
                    .and_then(|scope| scope.role.upgrade())
                    .is_some_and(|existing| Rc::ptr_eq(role, &existing))
            })
    }

    fn attach_scoped_list(
        &self,
        client: &Client,
        resource: &list::ExtForeignToplevelListV1,
        role: &Rc<PassiveShellAssociation>,
    ) {
        self.refresh_scoped_lists();
        if !self.can_attach_scoped_list(client, role) {
            resource.finished();
            return;
        }
        let weak = self.this.clone();
        let id = resource.id();
        let list_id = id.clone();
        let retirement = role.on_role_retired(move |()| {
            if let Some(owner) = weak.upgrade() {
                owner.retire_scoped_list(&list_id, true);
            }
        });
        let binding = Rc::new(ClientBinding {
            resource: resource.downgrade(),
            stopped: Cell::new(false),
            scope: Some(ScopedDockList {
                role: Rc::downgrade(role),
                _retirement: retirement,
            }),
        });
        self.clients.borrow_mut().insert(id, binding.clone());
        let entries: Vec<_> = self
            .entries
            .borrow()
            .values()
            .filter(|entry| entry.dock_listed.get())
            .cloned()
            .collect();
        for entry in entries {
            self.announce(&binding, &entry);
        }
    }

    /// Stop existing subscriptions as soon as the owner learns a grant is
    /// revoked, rather than relying on a client to destroy its resources.
    pub fn refresh_authorization(&self) {
        self.tasks.refresh(self);
        self.previews.revoke_unauthorized(self);
        self.refresh_scoped_lists();
        self.revoke_matching(|client| !self.authorized(client));
    }
    fn revoke_matching(&self, revoked: impl Fn(&Client) -> bool) {
        let clients: Vec<_> = self.clients.borrow().values().cloned().collect();
        for binding in clients {
            if binding.scope.is_some() {
                continue;
            }
            if let Ok(resource) = binding.resource.upgrade() {
                if resource.client().is_some_and(|client| revoked(&client)) {
                    if !binding.stopped.replace(true) {
                        resource.finished();
                    }
                }
            }
        }
        let entries: Vec<_> = self.entries.borrow().values().cloned().collect();
        for entry in entries {
            entry.handles.borrow_mut().retain(|issued| {
                if issued.scoped {
                    return true;
                }
                if let Ok(resource) = issued.resource.upgrade() {
                    if resource.client().is_some_and(|client| revoked(&client)) {
                        self.handles.borrow_mut().remove(&resource.id());
                        self.previews.close_handle(&resource.id());
                        self.tasks.close_handle(&resource.id());
                        resource.closed();
                        return false;
                    }
                }
                true
            });
        }
    }
    pub fn observe_session(
        self: &Rc<Self>,
        session: Rc<crate::session::session_controller::SessionController>,
    ) {
        if let Some((old, id)) = self.session.take() {
            old.remove_observer(id);
        }
        let observer: Rc<dyn crate::session::session_state::SessionObserver> = self.clone();
        let id = session.add_observer(&observer);
        self.session.replace(Some((session, id)));
        crate::scene::preview_privacy::invalidate();
        self.previews.clear();
        self.tasks.session_transition(self);
        self.refresh_authorization();
    }
    fn listable(t: &SurfaceHierarchy, w: &Window) -> bool {
        !w.is_popup() && w.role() == WindowRole::Normal && !w.skip_taskbar(t)
    }
    fn entry_for(&self, t: &SurfaceHierarchy, w: &Rc<Window>) -> Rc<Entry> {
        if let Some(e) = self.entries.borrow().get(&w.id()) {
            return e.clone();
        }
        let make = || {
            Rc::new(CaptureSource {
                kind: CaptureKind::Window,
                node: RefCell::new(w.node()),
                ..Default::default()
            })
        };
        let entry = Rc::new(Entry {
            window: Rc::downgrade(w),
            identifier: format!("cutefish-{}", w.id()),
            source: make(),
            shadowed: make(),
            output_view_id: RefCell::default(),
            listed: Cell::new(false),
            dock_listed: Cell::new(false),
            observer: Cell::new(None),
            handles: RefCell::default(),
        });
        self.entries.borrow_mut().insert(w.id(), entry.clone());
        self.update_geometry(t, &entry);
        if let Some(this) = self.this.upgrade() {
            let obs: Rc<dyn WindowObserver> = this;
            entry.observer.set(Some(w.add_observer(&obs)));
        }
        entry
    }
    fn add(&self, t: &SurfaceHierarchy, w: &Rc<Window>) {
        let listed = Self::listable(t, w);
        if !listed && !self.tasks.enabled() {
            return;
        }
        let entry = self.entry_for(t, w);
        let capture_added = listed && !entry.listed.replace(listed);
        let dock_added =
            self.tasks.enabled() && tasks::task_listable(t, w) && !entry.dock_listed.replace(true);
        let clients: Vec<_> = self.clients.borrow().values().cloned().collect();
        for c in clients {
            if c.resource
                .upgrade()
                .ok()
                .and_then(|r| r.client())
                .is_some_and(|client| {
                    if self.binding_is_dock(&c, &client) {
                        dock_added
                    } else {
                        capture_added
                    }
                })
            {
                self.announce(&c, &entry);
            }
        }
    }
    fn reconcile_all_dock(&self, t: &SurfaceHierarchy) {
        if self.tasks.enabled() {
            let windows: Vec<_> = self
                .entries
                .borrow()
                .values()
                .filter_map(|e| e.window.upgrade())
                .collect();
            for w in windows {
                self.reconcile_dock(t, &w);
            }
        }
    }
    fn reconcile_dock(&self, t: &SurfaceHierarchy, w: &Window) {
        if !self.tasks.enabled() {
            return;
        }
        let Some(e) = self.entry(w) else {
            return;
        };
        let eligible = tasks::task_listable(t, w);
        if eligible == e.dock_listed.replace(eligible) {
            return;
        }
        if eligible {
            let clients: Vec<_> = self.clients.borrow().values().cloned().collect();
            for c in clients {
                if c.resource
                    .upgrade()
                    .ok()
                    .and_then(|r| r.client())
                    .is_some_and(|client| self.binding_is_dock(&c, &client))
                {
                    self.announce(&c, &e);
                }
            }
        } else {
            e.handles.borrow_mut().retain(|issued| {
                let Ok(r) = issued.resource.upgrade() else {
                    return false;
                };
                if issued.scoped || r.client().is_some_and(|c| self.tasks.granted(&c)) {
                    self.handles.borrow_mut().remove(&r.id());
                    self.previews.close_handle(&r.id());
                    self.tasks.close_handle(&r.id());
                    r.closed();
                    false
                } else {
                    true
                }
            });
        }
    }
    fn remove(&self, id: u64) {
        let Some(entry) = self.entries.borrow_mut().remove(&id) else {
            return;
        };
        if let (Some(w), Some(obs)) = (entry.window.upgrade(), entry.observer.take()) {
            w.remove_observer(obs);
        }
        for s in [&entry.source, &entry.shadowed] {
            s.node.borrow_mut().take();
            s.active.set(false);
            s.changed.emit(());
        }
        for issued in entry.handles.borrow_mut().drain(..) {
            if let Ok(r) = issued.resource.upgrade() {
                self.handles.borrow_mut().remove(&r.id());
                self.previews.close_handle(&r.id());
                self.tasks.close_handle(&r.id());
                r.closed();
            }
        }
    }
    fn announce(&self, c: &ClientBinding, e: &Rc<Entry>) {
        if c.stopped.get() {
            return;
        }
        let (Ok(list), Some(w), Some(server)) = (
            c.resource.upgrade(),
            e.window.upgrade(),
            self.server.upgrade(),
        ) else {
            return;
        };
        let Some(client) = list.client() else {
            return;
        };
        let authorized = if c.scope.is_some() {
            self.scoped_binding_current(c, &client)
        } else {
            self.authorized(&client)
        };
        if !authorized {
            self.refresh_authorization();
            return;
        }
        if !self.admitted_binding_entry(c, &client, e) || server.is_client_destroyed(&client.id()) {
            return;
        }
        if c.scope.is_some()
            && e.handles
                .borrow()
                .iter()
                .any(|issued| issued.list_id == list.id())
        {
            return;
        }
        let Ok(r) = client
            .create_resource::<handle::ExtForeignToplevelHandleV1, u64, ProtocolState>(
                &server.handle(),
                1,
                self.id,
            )
        else {
            return;
        };
        e.handles.borrow_mut().push(AnnouncedHandle {
            resource: r.downgrade(),
            list_id: list.id(),
            scoped: c.scope.is_some(),
        });
        self.handles.borrow_mut().insert(r.id(), Rc::downgrade(e));
        list.toplevel(&r);
        r.identifier(e.identifier.clone());
        r.title(w.title());
        r.app_id(w.application_id());
        r.done();
    }
    fn update_geometry(&self, t: &SurfaceHierarchy, e: &Entry) {
        let Some(w) = e.window.upgrade() else {
            return;
        };
        let bounds = w.bounds();
        let mut best = -1i64;
        let mut output_view_id = None;
        let mut output_name = String::new();
        let mut scale = 1.;
        for view in t.output_views() {
            let overlap = view.bounds.intersected(bounds);
            let area = i64::from(overlap.width()) * i64::from(overlap.height());
            if area > best {
                best = area;
                output_view_id = Some(view.id.clone());
                output_name = if view.wayland_name.is_empty() {
                    view.id.clone()
                } else {
                    view.wayland_name.clone()
                };
                scale = view.scale.value();
            }
        }
        e.output_view_id.replace(output_view_id);
        let shadow = self.shadow_bounds.borrow().clone();
        let shadow_bounds = shadow.as_ref().map_or(bounds, |f| f(&w));
        for (s, b) in [(&e.source, bounds), (&e.shadowed, shadow_bounds)] {
            let before = s.pixel_size();
            s.bounds.set(b);
            s.scale.set(scale);
            *s.output_name.borrow_mut() = output_name.clone();
            if s.pixel_size() != before {
                s.changed.emit(());
            }
        }
    }
    fn refresh_shadow_geometry(&self, t: &SurfaceHierarchy, w: &Window) {
        // Most external window-capture sessions exclude drop shadows. Only
        // the actual shadow owner opt-in needs these additional geometry
        // updates after its earlier WindowObserver has changed the node.
        let shadowed = self.shadow_bounds.borrow().is_some();
        if shadowed && let Some(entry) = self.entry(w) {
            self.update_geometry(t, &entry);
        }
    }
    pub fn update_all_geometry(&self, t: &SurfaceHierarchy) {
        let entries: Vec<_> = self.entries.borrow().values().cloned().collect();
        for e in entries {
            self.update_geometry(t, &e);
            self.tasks.send_entry_in(self, &e, t);
        }
        self.previews.refresh(self, t);
    }
    pub fn set_shadow_bounds(&self, t: &SurfaceHierarchy, bounds: Option<ShadowBounds>) {
        *self.shadow_bounds.borrow_mut() = bounds;
        self.update_all_geometry(t);
    }
    pub fn shadowed_source_for(
        &self,
        t: &SurfaceHierarchy,
        w: &Rc<Window>,
    ) -> Option<Rc<CaptureSource>> {
        if self.global.borrow().is_none()
            || !self.manager.upgrade().is_some_and(|m| m.has_window(w))
        {
            return None;
        }
        let e = self.entry_for(t, w);
        self.update_geometry(t, &e);
        Some(e.shadowed.clone())
    }
    pub fn source_for(&self, r: &handle::ExtForeignToplevelHandleV1) -> Option<Rc<CaptureSource>> {
        self.refresh_authorization();
        if !r
            .client()
            .is_some_and(|client| self.capture_authorized(&client))
        {
            return None;
        }
        let entry = self.handles.borrow().get(&r.id())?.upgrade()?;
        // Scoped Dock metadata must never resolve to a pixel source.
        if !entry
            .handles
            .borrow()
            .iter()
            .any(|issued| !issued.scoped && issued.resource.id() == r.id())
        {
            return None;
        }
        Some(entry.source.clone())
    }
    pub fn bound_list_count(&self) -> usize {
        self.clients.borrow().len()
    }
    pub fn shutdown(&self) {
        if let Some((session, id)) = self.session.take() {
            session.remove_observer(id);
        }
        let Some(global) = self.global.borrow_mut().take() else {
            return;
        };
        self.refresh_scoped_lists();
        self.previews.stop(self);
        self.tasks.shutdown(self);
        self.output_visibility.borrow_mut().take();
        self.output_observer.borrow_mut().take();
        if let Some(server) = self.server.upgrade() {
            server.handle().remove_global::<ProtocolState>(global);
        }
        if let (Some(m), Some(obs)) = (self.manager.upgrade(), self.observer.take()) {
            m.remove_observer(obs);
        }
        let ids: Vec<_> = self.entries.borrow().keys().copied().collect();
        for id in ids {
            self.remove(id);
        }
        self.handles.borrow_mut().clear();
        for (_, c) in self.clients.borrow_mut().drain() {
            if !c.stopped.replace(true) {
                if let Ok(r) = c.resource.upgrade() {
                    r.finished();
                }
            }
        }
    }
    fn entry(&self, w: &Window) -> Option<Rc<Entry>> {
        self.entries.borrow().get(&w.id()).cloned()
    }
    fn send_metadata(&self, w: &Window, title: bool) {
        self.refresh_authorization();
        let Some(e) = self.entry(w) else {
            return;
        };
        let handles: Vec<_> = e
            .handles
            .borrow()
            .iter()
            .filter_map(|issued| {
                Some((
                    issued.resource.upgrade().ok()?,
                    issued.list_id.clone(),
                    issued.scoped,
                ))
            })
            .collect();
        for (r, list_id, scoped) in handles {
            if !r.client().is_some_and(|client| {
                if scoped {
                    self.admitted_scoped_handle(&list_id, &client, &e)
                } else {
                    self.allowed_entry(&client, &e)
                }
            }) {
                continue;
            }
            if title {
                r.title(w.title());
            } else {
                r.app_id(w.application_id());
            }
            r.done();
        }
    }
    fn remove_handle(&self, r: &handle::ExtForeignToplevelHandleV1) {
        self.previews.close_handle(&r.id());
        self.tasks.close_handle(&r.id());
        let e = self
            .handles
            .borrow_mut()
            .remove(&r.id())
            .and_then(|e| e.upgrade());
        if let Some(e) = e {
            e.handles
                .borrow_mut()
                .retain(|issued| issued.resource.id() != r.id());
        }
    }
}
impl crate::session::session_state::SessionObserver for ForeignToplevelList {
    fn on_session_state_changed(&self, state: crate::session::session_state::SessionState) {
        crate::scene::preview_privacy::invalidate();
        self.previews.clear();
        self.tasks.session_transition(self);
        self.refresh_scoped_lists();
        if state.is_blocked() {
            self.revoke_matching(|_| true);
        } else {
            self.refresh_authorization();
        }
    }
    fn on_session_seat_active_changed(&self, _: bool) {
        crate::scene::preview_privacy::invalidate();
        self.previews.clear();
        self.tasks.session_transition(self);
        self.refresh_authorization();
    }
    fn on_session_sleeping_changed(&self, _: bool) {
        crate::scene::preview_privacy::invalidate();
        self.previews.clear();
        self.tasks.session_transition(self);
        self.refresh_authorization();
    }
}
impl Drop for ForeignToplevelList {
    fn drop(&mut self) {
        self.shutdown();
    }
}
impl WindowManagerObserver for ForeignToplevelList {
    fn on_window_added(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if let Some(w) = self.manager.upgrade().and_then(|m| m.window_by_id(w.id())) {
            self.add(t, &w);
            // The WM applies initial transient and protected metadata before
            // window_added, so the new window's earlier change notifications
            // were not observed. A protected child can make an already-listed
            // parent/family ineligible without otherwise changing its state.
            if self.tasks.enabled()
                && w.is_protected_from_control()
                && w.transient_parent().is_some()
            {
                self.reconcile_all_dock(t);
            }
        }
    }
    fn on_window_removed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.remove(w.id());
        self.previews.refresh(self, t);
    }
}
impl WindowObserver for ForeignToplevelList {
    fn on_dock_preview_visibility_changed(&self, t: &mut SurfaceHierarchy, _: &Window) {
        self.previews.refresh(self, t);
    }
    fn on_window_minimized_snapshot_changed(&self, t: &mut SurfaceHierarchy, _: &Window) {
        self.previews.refresh(self, t);
    }
    fn on_window_bounds_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: Rect) {
        if let Some(e) = self.entry(w) {
            self.update_geometry(t, &e);
            self.tasks.send_entry_in(self, &e, t);
        }
        self.previews.refresh(self, t);
    }
    fn on_window_state_type_changed(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        _: WindowStateType,
    ) {
        if let Some(e) = self.entry(w) {
            self.update_geometry(t, &e);
            self.tasks.send_entry_in(self, &e, t);
        }
        self.previews.refresh(self, t);
    }
    fn on_window_task_eligibility_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.reconcile_all_dock(t);
        self.previews.refresh(self, t);
        self.tasks.send_window(self, w, t);
    }
    fn on_window_transient_parent_changed(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        _: Option<&Window>,
    ) {
        self.reconcile_all_dock(t);
        self.tasks.send_transient_subtree(self, w, t);
    }
    fn on_window_activation_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: bool) {
        self.refresh_shadow_geometry(t, w);
        self.tasks.send_window(self, w, t);
    }
    fn on_window_hidden_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.previews.refresh(self, t);
        self.tasks.send_window(self, w, t);
    }
    fn on_window_desk_hidden_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.previews.refresh(self, t);
        self.tasks.send_window(self, w, t);
    }
    fn on_window_responsive_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.tasks.send_window(self, w, t);
    }
    fn on_window_visibility_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: bool) {
        self.refresh_shadow_geometry(t, w);
        self.previews.refresh(self, t);
    }
    fn on_window_content_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.refresh_shadow_geometry(t, w);
    }
    fn on_window_drag_state_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: bool) {
        self.refresh_shadow_geometry(t, w);
    }
    fn on_window_client_decoration_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.refresh_shadow_geometry(t, w);
    }
    fn on_window_frame_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.refresh_shadow_geometry(t, w);
    }
    fn on_window_application_id_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.tasks.identity_changed(w);
        self.reconcile_dock(t, w);
        self.send_metadata(w, false);
    }
    fn on_window_title_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.reconcile_dock(t, w);
        self.send_metadata(w, true);
    }
}
pub fn create_foreign_toplevel_list_global(
    server: &Rc<Server<ProtocolState>>,
    manager: &Rc<WindowManager>,
    authorize: Authorize,
) -> io::Result<(GlobalId, Rc<ForeignToplevelList>)> {
    create_foreign_toplevel_list_with_tasks(server, manager, authorize, None)
}
/// A task-only grant is distinct from capture authorization.
pub fn create_foreign_toplevel_list_with_tasks(
    server: &Rc<Server<ProtocolState>>,
    manager: &Rc<WindowManager>,
    authorize: Authorize,
    dock: Option<Authorize>,
) -> io::Result<(GlobalId, Rc<ForeignToplevelList>)> {
    let binding = server.with_state_mut(|s| {
        s.foreign_toplevel_lists
            .retain(|_, weak| weak.strong_count() != 0);
        s.next_foreign_toplevel_list = s
            .next_foreign_toplevel_list
            .checked_add(1)
            .expect("foreign list identity");
        let id = s.next_foreign_toplevel_list;
        let binding = Rc::new_cyclic(|this| ForeignToplevelList {
            this: this.clone(),
            authorize: authorize.clone(),
            tasks: TaskRuntime::new(dock.clone()),
            previews: Default::default(),
            session: RefCell::default(),
            id,
            server: Rc::downgrade(server),
            manager: Rc::downgrade(manager),
            global: RefCell::default(),
            observer: Cell::default(),
            output_observer: RefCell::default(),
            output_visibility: RefCell::default(),
            shadow_bounds: RefCell::default(),
            clients: RefCell::default(),
            entries: RefCell::default(),
            handles: RefCell::default(),
        });
        s.foreign_toplevel_lists.insert(id, Rc::downgrade(&binding));
        binding
    })?;
    let capture = authorize;
    let extra = dock.clone();
    let authorize: Authorize =
        Arc::new(move |c| capture(c) || extra.as_ref().is_some_and(|a| a(c)));
    let global = server
        .handle()
        .create_global::<ProtocolState, list::ExtForeignToplevelListV1, _>(
            1,
            GlobalData {
                id: binding.id,
                authorize,
            },
        );
    *binding.global.borrow_mut() = Some(global.clone());
    binding.previews.register(server, binding.id, dock.clone());
    binding.tasks.register(server, manager, &binding, dock);
    let obs: Rc<dyn WindowManagerObserver> = binding.clone();
    binding.observer.set(Some(manager.add_observer(&obs)));
    let weak = Rc::downgrade(&binding);
    let output_observer: Rc<OutputViewsObserver> = Rc::new(move |t| {
        if let Some(b) = weak.upgrade().filter(|b| b.global.borrow().is_some()) {
            crate::scene::preview_privacy::invalidate();
            b.previews.clear();
            b.update_all_geometry(t);
        }
    });
    *binding.output_observer.borrow_mut() = Some(output_observer.clone());
    // Native DPMS changes lit views independently of topology. Retire only
    // affected Dock slots even if no window moved or scene repaint occurred.
    if binding.tasks.enabled() {
        let weak = Rc::downgrade(&binding);
        let subscription = manager.surface_dispatcher().read(|t| {
            t.output_visibility_changed.connect(move |_| {
                let Some(owner) = weak.upgrade() else { return };
                let Some(manager) = owner.manager.upgrade() else {
                    return;
                };
                let weak = Rc::downgrade(&owner);
                manager.surface_dispatcher().mutate_when_idle(move |tree| {
                    if let Some(owner) = weak.upgrade().filter(|o| o.global.borrow().is_some()) {
                        owner.previews.refresh(&owner, tree);
                    }
                });
            })
        });
        binding.output_visibility.replace(Some(subscription));
    }
    manager.surface_dispatcher().mutate(|t| {
        t.observe_output_views(&output_observer);
        for w in manager.windows() {
            binding.add(t, &w);
        }
    })?;
    Ok((global, binding))
}
impl ProtocolState {
    // Reuse the actual singular native list runtime. A capability on a
    // different server/session/WM or an ambiguous inventory is unavailable.
    pub(super) fn bind_scoped_dock_list(
        &mut self,
        client: &Client,
        role_id: &ObjectId,
        new: New<list::ExtForeignToplevelListV1>,
        init: &mut DataInit<'_, Self>,
    ) {
        let candidate = self.dock_inventory_role(role_id).and_then(|role| {
            let mut owners = self
                .foreign_toplevel_lists
                .values()
                .filter_map(Weak::upgrade)
                .filter(|owner| owner.scoped_role_current(client, &role));
            let owner = owners.next()?;
            owners.next().is_none().then_some((owner, role))
        });
        let id = candidate.as_ref().map_or(0, |(owner, _)| owner.id);
        let resource = init.init(new, id);
        if let Some((owner, role)) = candidate {
            owner.attach_scoped_list(client, &resource, &role);
        } else {
            resource.finished();
        }
    }
}

impl GlobalDispatch<list::ExtForeignToplevelListV1, GlobalData> for ProtocolState {
    fn can_view(client: Client, data: &GlobalData) -> bool {
        (data.authorize)(&client)
    }
    fn bind(
        s: &mut Self,
        display: &DisplayHandle,
        client: &Client,
        r: New<list::ExtForeignToplevelListV1>,
        data: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        let r = init.init(r, data.id);
        if !(data.authorize)(client) {
            client.kill(
                display,
                wayland_backend::protocol::ProtocolError {
                    code: 3,
                    object_id: 1,
                    object_interface: "wl_display".into(),
                    message: "toplevel list access denied".into(),
                },
            );
            return;
        }
        if let Some(b) = s
            .foreign_toplevel_lists
            .get(&data.id)
            .and_then(Weak::upgrade)
        {
            if !b.authorized(client) {
                r.finished();
                return;
            }
            let c = Rc::new(ClientBinding {
                resource: r.downgrade(),
                stopped: Cell::new(false),
                scope: None,
            });
            b.clients.borrow_mut().insert(r.id(), c.clone());
            let entries: Vec<_> = b
                .entries
                .borrow()
                .values()
                .filter(|e| e.listed.get() || e.dock_listed.get())
                .cloned()
                .collect();
            for e in entries {
                b.announce(&c, &e);
            }
        }
    }
}
impl Dispatch<list::ExtForeignToplevelListV1, u64> for ProtocolState {
    fn request(
        s: &mut Self,
        _: &Client,
        r: &list::ExtForeignToplevelListV1,
        request: list::Request,
        id: &u64,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let list::Request::Stop = request {
            if let Some(b) = s.foreign_toplevel_lists.get(id).and_then(Weak::upgrade) {
                let binding = b.clients.borrow().get(&r.id()).cloned();
                if let Some(binding) = binding {
                    if binding.scope.is_some() {
                        b.retire_scoped_list(&r.id(), true);
                    } else if !binding.stopped.replace(true) {
                        r.finished();
                    }
                }
            }
        }
    }
    fn destroyed(s: &mut Self, _: ClientId, r: &list::ExtForeignToplevelListV1, id: &u64) {
        if let Some(b) = s.foreign_toplevel_lists.get(id).and_then(Weak::upgrade) {
            b.retire_scoped_list(&r.id(), false);
            b.clients.borrow_mut().remove(&r.id());
        }
    }
}
impl Dispatch<handle::ExtForeignToplevelHandleV1, u64> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &handle::ExtForeignToplevelHandleV1,
        _: handle::Request,
        _: &u64,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(s: &mut Self, _: ClientId, r: &handle::ExtForeignToplevelHandleV1, id: &u64) {
        if let Some(b) = s.foreign_toplevel_lists.get(id).and_then(Weak::upgrade) {
            b.remove_handle(r);
        }
    }
}
