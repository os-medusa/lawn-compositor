// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{ProtocolState, wl_compositor::SurfaceResources};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    input::seat::Seat,
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
    wayland::{resource_reference::ResourceReference, server::Server},
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::uuid::Uuid;
use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};
use wayland_protocols::xdg::activation::v1::server::{
    xdg_activation_token_v1 as token, xdg_activation_v1 as activation,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, GlobalId},
    protocol::{wl_seat, wl_surface},
};
pub const XDG_ACTIVATION_VERSION: u32 = 1;
pub const MAX_TOKENS: usize = 128;
pub const TOKEN_LIFETIME: Duration = Duration::from_secs(10);
#[derive(Clone, Copy)]
pub struct GlobalData(u64);
pub struct XdgActivation {
    this: Weak<Self>,
    dispatcher: SurfaceDispatcher,
    manager: Weak<WindowManager>,
    seat: Weak<Seat>,
    server: Weak<Server<ProtocolState>>,
    resources: SurfaceResources,
    lifetime: Duration,
    tokens: RefCell<HashMap<String, Instant>>,
    pending: RefCell<HashMap<SurfaceId, (Instant, ObserverId)>>,
    session: RefCell<Option<(Weak<SessionController>, SessionObserverId)>>,
}
impl XdgActivation {
    fn new(
        server: &Rc<Server<ProtocolState>>,
        manager: &Rc<WindowManager>,
        seat: &Rc<Seat>,
        resources: SurfaceResources,
        lifetime: Duration,
    ) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            dispatcher: manager.surface_dispatcher(),
            manager: Rc::downgrade(manager),
            seat: Rc::downgrade(seat),
            server: Rc::downgrade(server),
            resources,
            lifetime,
            tokens: RefCell::default(),
            pending: RefCell::default(),
            session: RefCell::default(),
        })
    }
    pub fn observe_session(&self, session: &Rc<SessionController>) {
        if let Some((prior, id)) = self.session.take()
            && let Some(prior) = prior.upgrade()
        {
            prior.remove_observer(id);
        }
        if let Some(this) = self.this.upgrade() {
            let observer: Rc<dyn SessionObserver> = this;
            let id = session.add_observer(&observer);
            self.session.replace(Some((Rc::downgrade(session), id)));
        }
    }
    fn allowed(&self) -> bool {
        self.seat.upgrade().is_some_and(|seat| {
            seat.session_gate()
                .is_none_or(|gate| gate.allows_activation())
        }) && self.session.borrow().as_ref().is_none_or(|(session, _)| {
            session
                .upgrade()
                .is_some_and(|s| !s.is_blocked() && !s.is_sleeping())
        })
    }
    fn revoke(&self) {
        self.tokens.borrow_mut().clear();
        let pending = self.pending.take();
        self.dispatcher.mutate_when_idle(move |t| {
            for (id, (_, observer)) in pending {
                t.remove_surface_observer(id, observer);
            }
        });
    }
    fn prune(&self, t: &mut SurfaceHierarchy) {
        let now = Instant::now();
        self.tokens
            .borrow_mut()
            .retain(|_, deadline| *deadline > now);
        let expired: Vec<_> = self
            .pending
            .borrow()
            .iter()
            .filter_map(|(id, (deadline, _))| (*deadline <= now).then_some(*id))
            .collect();
        for id in expired {
            self.remove_pending(t, id);
        }
    }
    fn remove_pending(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
        if let Some((_, observer)) = self.pending.borrow_mut().remove(&id) {
            t.remove_surface_observer(id, observer);
        }
    }
    fn insert_token(&self, token: &str) {
        let mut tokens = self.tokens.borrow_mut();
        if tokens.len() < MAX_TOKENS {
            tokens.insert(token.to_owned(), Instant::now() + self.lifetime);
        }
    }
    fn create_token(
        &self,
        t: &mut SurfaceHierarchy,
        client: &Client,
        seat: Option<&Rc<Seat>>,
        serial: u32,
        surface: Option<SurfaceId>,
        surface_was_set: bool,
    ) -> String {
        self.prune(t);
        let token = Uuid::generate().to_string();
        if !self.allowed() {
            return token;
        }
        let Some(seat) = seat.filter(|s| {
            self.seat
                .upgrade()
                .is_some_and(|expected| Rc::ptr_eq(s, &expected))
        }) else {
            return token;
        };
        let Some(focused) = seat.focused_surface() else {
            return token;
        };
        if self
            .resources
            .resource_for_surface(focused)
            .and_then(|r| r.client())
            .is_none_or(|c| c.id() != client.id())
            || self.tokens.borrow().len() >= MAX_TOKENS
        {
            return token;
        }
        if surface_was_set {
            let Some(source) = surface else {
                return token;
            };
            if source != focused {
                let Some(manager) = self.manager.upgrade() else {
                    return token;
                };
                let (Some(source_window), Some(focused_window)) = (
                    manager.window_for_surface(t, source),
                    manager.window_for_surface(t, focused),
                ) else {
                    return token;
                };
                if !Rc::ptr_eq(&source_window, &focused_window) {
                    return token;
                }
            }
        }
        if self
            .server
            .upgrade()
            .is_some_and(|s| s.serial_tracker().consume_activation_serial(serial, client))
        {
            self.insert_token(&token);
        }
        token
    }
    /// Source shell-only token creator. The caller is the trusted compositor,
    /// not a client-side protocol request.
    pub fn create_shell_token(&self, t: &mut SurfaceHierarchy) -> String {
        self.prune(t);
        let token = Uuid::generate().to_string();
        if self.allowed() {
            self.insert_token(&token);
        }
        token
    }
    fn activate_mapped(&self, t: &mut SurfaceHierarchy, surface: SurfaceId) -> bool {
        let Some(manager) = self.manager.upgrade() else {
            return false;
        };
        let Some(w) = manager.window_for_surface(t, surface) else {
            return false;
        };
        if w.root_surface() == Some(surface) && !w.is_popup() && !w.is_shell_window() {
            manager.unhide_application(t, Some(&w));
            w.set_hidden(t, false);
            if w.state().is_minimized() {
                w.restore(t);
            }
            manager.activation().activate(t, Some(&w));
        }
        true
    }
    fn activate(&self, t: &mut SurfaceHierarchy, token: &str, surface: Option<SurfaceId>) {
        self.prune(t);
        let Some(deadline) = self.tokens.borrow_mut().remove(token) else {
            return;
        };
        let Some(surface) = surface.filter(|_| self.allowed()) else {
            return;
        };
        if self.activate_mapped(t, surface) {
            self.remove_pending(t, surface);
            return;
        }
        // Repeated legitimate tokens targeting the same not-yet-mapped
        // surface refresh its one observer; do not leak overwritten IDs.
        {
            let mut pending = self.pending.borrow_mut();
            if let Some((existing, _)) = pending.get_mut(&surface) {
                *existing = deadline;
                return;
            }
            if pending.len() >= MAX_TOKENS {
                return;
            }
        }
        let Some(this) = self.this.upgrade() else {
            return;
        };
        let this: Rc<dyn SurfaceObserver> = this;
        if let Some(observer) = t.add_surface_observer(surface, &this) {
            self.pending
                .borrow_mut()
                .insert(surface, (deadline, observer));
        }
    }
}
impl SurfaceObserver for XdgActivation {
    fn on_surface_destroying(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
        self.remove_pending(t, id);
    }
    fn on_surface_commit(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
        self.prune(t);
        let Some((_, observer)) = self.pending.borrow().get(&id).copied() else {
            return;
        };
        if !self.allowed() || self.activate_mapped(t, id) {
            self.remove_pending(t, id);
            return;
        }
        // A client may activate a wl_surface before assigning its xdg role.
        // In that case our observer runs before the role's mapping callback
        // on the first buffer commit. Retry after that commit's observers,
        // without extending the lifetime or granting further authority.
        if t.surface(id).is_some_and(|s| s.has_contents()) {
            let weak = self.this.clone();
            self.dispatcher.mutate_when_idle(move |t| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                this.prune(t);
                let current = this
                    .pending
                    .borrow()
                    .get(&id)
                    .is_some_and(|(_, registered)| *registered == observer);
                if current && (!this.allowed() || this.activate_mapped(t, id)) {
                    this.remove_pending(t, id);
                }
            });
        }
    }
}
impl SessionObserver for XdgActivation {
    fn on_session_state_changed(&self, state: SessionState) {
        if state.is_blocked() {
            self.revoke();
        }
    }
    fn on_session_sleeping_changed(&self, sleeping: bool) {
        if sleeping {
            self.revoke();
        }
    }
}
impl Drop for XdgActivation {
    fn drop(&mut self) {
        if let Some((session, id)) = self.session.get_mut().take()
            && let Some(session) = session.upgrade()
        {
            session.remove_observer(id);
        }
        let pending = std::mem::take(self.pending.get_mut());
        self.dispatcher.mutate_when_idle(move |t| {
            for (id, (_, observer)) in pending {
                t.remove_surface_observer(id, observer)
            }
        });
    }
}
pub fn create_xdg_activation_global(
    server: &Rc<Server<ProtocolState>>,
    manager: &Rc<WindowManager>,
    seat: &Rc<Seat>,
) -> io::Result<(GlobalId, Rc<XdgActivation>)> {
    create_xdg_activation_global_with_lifetime(server, manager, seat, TOKEN_LIFETIME)
}
/// Test and host configuration use the same clock and expiry rules.
pub fn create_xdg_activation_global_with_lifetime(
    server: &Rc<Server<ProtocolState>>,
    manager: &Rc<WindowManager>,
    seat: &Rc<Seat>,
    lifetime: Duration,
) -> io::Result<(GlobalId, Rc<XdgActivation>)> {
    let (id, binding) = server.with_state_mut(|state| {
        state.next_activation_global = state
            .next_activation_global
            .checked_add(1)
            .expect("activation identity exhausted");
        let id = state.next_activation_global;
        let binding = XdgActivation::new(
            server,
            manager,
            seat,
            state.surface_resources.clone(),
            lifetime,
        );
        state.activation_globals.insert(id, binding.clone());
        (GlobalData(id), binding)
    })?;
    Ok((
        server
            .handle()
            .create_global::<ProtocolState, activation::XdgActivationV1, _>(
                XDG_ACTIVATION_VERSION,
                id,
            ),
        binding,
    ))
}
pub(super) struct TokenRequest {
    activation: Rc<XdgActivation>,
    seat: Option<ResourceReference>,
    surface: Option<ResourceReference>,
    serial: u32,
    surface_was_set: bool,
    committed: bool,
}
impl GlobalDispatch<activation::XdgActivationV1, GlobalData> for ProtocolState {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<activation::XdgActivationV1>,
        id: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        let native = init.init(r, ());
        if let Some(binding) = state.activation_globals.get(&id.0) {
            state
                .activation_bindings
                .insert(native.id(), binding.clone());
        }
    }
}
impl Dispatch<activation::XdgActivationV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &activation::XdgActivationV1,
        req: activation::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let Some(binding) = state.activation_bindings.get(&r.id()).cloned() else {
            return;
        };
        match req {
            activation::Request::GetActivationToken { id } => {
                let native = init.init(id, ());
                state.activation_tokens.insert(
                    native.id(),
                    TokenRequest {
                        activation: binding,
                        seat: None,
                        surface: None,
                        serial: 0,
                        surface_was_set: false,
                        committed: false,
                    },
                );
            }
            activation::Request::Activate { token, surface } => {
                let id = state.surface_resources.surface_from_resource(&surface);
                state.mutate_surfaces(|t| binding.activate(t, &token, id));
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &activation::XdgActivationV1, _: &()) {
        state.activation_bindings.remove(&r.id());
    }
}
impl Dispatch<token::XdgActivationTokenV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &token::XdgActivationTokenV1,
        req: token::Request,
        _: &(),
        display: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(request) = state.activation_tokens.get_mut(&r.id()) else {
            return;
        };
        if matches!(req, token::Request::Destroy) {
            return;
        }
        if request.committed {
            r.post_error(
                token::Error::AlreadyUsed,
                "activation token has already been committed",
            );
            return;
        }
        match req {
            token::Request::SetSerial { serial, seat } => {
                request.serial = serial;
                request.seat = Some(ResourceReference::new(&seat));
            }
            token::Request::SetSurface { surface } => {
                request.surface_was_set = true;
                request.surface = Some(ResourceReference::new(&surface));
            }
            token::Request::SetAppId { .. } => {}
            token::Request::Commit => {
                request.committed = true;
                let binding = request.activation.clone();
                let serial = request.serial;
                let surface_was_set = request.surface_was_set;
                let seat = request
                    .seat
                    .as_ref()
                    .and_then(ResourceReference::get)
                    .and_then(|id| wl_seat::WlSeat::from_id(display, id).ok());
                let surface = request
                    .surface
                    .as_ref()
                    .and_then(ResourceReference::get)
                    .and_then(|id| wl_surface::WlSurface::from_id(display, id).ok());
                let seat = seat.as_ref().and_then(|s| state.seat_from_resource(s));
                let surface = surface
                    .as_ref()
                    .and_then(|s| state.surface_resources.surface_from_resource(s));
                if let Some(value) = state.mutate_surfaces(|t| {
                    binding.create_token(t, client, seat.as_ref(), serial, surface, surface_was_set)
                }) {
                    r.done(value);
                }
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &token::XdgActivationTokenV1, _: &()) {
        state.activation_tokens.remove(&r.id());
    }
}
