// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/xdg_shell.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    ProtocolState, window_hints::WindowHintsRegistry, wl_compositor::SurfaceResources,
    xdg_positioner::WaylandPositioner,
};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
    },
    input::seat::Seat,
    wayland::{
        serial_tracker::{EventType, Interaction},
        server::Server,
        server_util::client_rect,
    },
    wm::{
        shell_surface::{ConfigureState, PopupGrabClient, Role, ShellSurface},
        types::{ResizeEdge, WindowStateType},
        window::WindowHost,
        window_manager::WindowManager,
    },
};
use lawn_toolkit::base::{
    geometry::{Point, Rect, Size},
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    io,
    rc::{Rc, Weak},
    time::Duration,
};
use wayland_protocols::xdg::shell::server::{
    xdg_popup as popup, xdg_positioner as positioner, xdg_surface as xs, xdg_toplevel as top,
    xdg_wm_base as base,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
    Weak as WlWeak,
    backend::{ClientId, GlobalId},
    protocol::{wl_seat, wl_surface},
};
pub const XDG_WM_BASE_VERSION: u32 = 6;
pub const XDG_PING_TIMEOUT: Duration = Duration::from_millis(5000);
#[derive(Clone, Copy)]
pub struct GlobalData(u64);
pub(super) struct Global {
    manager: Weak<WindowManager>,
    ping_timeout: Duration,
}
pub(super) struct WmBase {
    resource: WlWeak<base::XdgWmBase>,
    server: Weak<Server<ProtocolState>>,
    manager: Weak<WindowManager>,
    timer: Rc<Timer>,
    dispatcher: SurfaceDispatcher,
    pending: Cell<Option<u32>>,
    members: RefCell<Vec<Weak<XdgSurface>>>,
}
impl WmBase {
    fn new(
        resource: &base::XdgWmBase,
        server: &Rc<Server<ProtocolState>>,
        manager: &Rc<WindowManager>,
        timeout: Duration,
    ) -> Rc<Self> {
        let timer = Timer::new(manager.event_loop());
        timer.set_single_shot(true);
        timer.set_interval(timeout);
        let this = Rc::new(Self {
            resource: resource.downgrade(),
            server: Rc::downgrade(server),
            manager: Rc::downgrade(manager),
            timer,
            dispatcher: manager.surface_dispatcher(),
            pending: Cell::new(None),
            members: RefCell::default(),
        });
        let weak = Rc::downgrade(&this);
        this.timer.on_timeout(move |_| {
            if let Some(this) = weak.upgrade() {
                let weak = Rc::downgrade(&this);
                let pending = this.pending.get();
                this.dispatcher.mutate_when_idle(move |t| {
                    if let Some(this) = weak
                        .upgrade()
                        .filter(|s| s.pending.get() == pending && pending.is_some())
                    {
                        this.set_responsive(t, false);
                    }
                });
            }
        });
        this
    }
    fn ping(&self) {
        if self.pending.get().is_some() {
            return;
        }
        let (Ok(resource), Some(server)) = (self.resource.upgrade(), self.server.upgrade()) else {
            return;
        };
        let serial = server.serial_tracker().next_serial(EventType::OtherEvent);
        self.pending.set(Some(serial));
        resource.ping(serial);
        if let Some(client) = resource.client() {
            let _ = server.flush_client(&client.id());
        }
        if self.timer.start().is_err() {
            self.pending.set(None);
        }
    }
    fn pong(&self, t: &mut SurfaceHierarchy, serial: u32) {
        if self.pending.get() == Some(serial) {
            self.pending.set(None);
            self.timer.stop();
            self.set_responsive(t, true);
        }
    }
    fn set_responsive(&self, t: &mut SurfaceHierarchy, responsive: bool) {
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let windows: Vec<_> = self
            .members
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|s| s.shell.role() == Role::Toplevel)
            .filter_map(|s| s.shell.window())
            .collect();
        for w in windows {
            if manager.has_window(&w) {
                w.set_responsive(t, responsive);
            }
        }
    }
    fn has_surfaces(&self) -> bool {
        self.members.borrow().iter().any(|s| s.strong_count() != 0)
    }
}
pub(super) struct XdgSurface {
    pub(super) shell: Rc<ShellSurface>,
    resource: WlWeak<xs::XdgSurface>,
    base: Weak<WmBase>,
    manager: Weak<WindowManager>,
    server: Weak<Server<ProtocolState>>,
    has_role_object: Cell<bool>,
    initial_commit_received: Cell<bool>,
    acknowledged: Cell<bool>,
    committed_buffer: Cell<bool>,
}
impl XdgSurface {
    fn configure_serial(&self) -> u32 {
        let (Ok(resource), Some(server)) = (self.resource.upgrade(), self.server.upgrade()) else {
            return 0;
        };
        let serial = server.serial_tracker().next_serial(EventType::OtherEvent);
        resource.configure(serial);
        if let Some(client) = resource.client() {
            let _ = server.flush_client(&client.id());
        }
        serial
    }
    fn clear_role(&self, t: &mut SurfaceHierarchy) {
        self.shell.set_configure_callback(None);
        self.shell.set_popup_configure_callback(None);
        self.shell.set_close_callback(None);
        self.shell.set_ping_callback(None);
        self.shell.set_kill_callback(None);
        self.shell.clear_role(t);
        self.has_role_object.set(false);
        self.initial_commit_received.set(false);
        self.acknowledged.set(false);
        self.committed_buffer.set(false);
    }
}
pub(super) struct Popup {
    surface: Weak<XdgSurface>,
    resource: WlWeak<popup::XdgPopup>,
    waiting_positioner: RefCell<Option<WaylandPositioner>>,
    anchor_offset: Cell<Point>,
    pending_seat: RefCell<Option<WlWeak<wl_seat::WlSeat>>>,
    pending_grab: Cell<Option<u32>>,
    granted_grab: Cell<Option<u32>>,
}
impl Popup {
    fn new(surface: &Rc<XdgSurface>, resource: &popup::XdgPopup) -> Rc<Self> {
        let this = Rc::new(Self {
            surface: Rc::downgrade(surface),
            resource: resource.downgrade(),
            waiting_positioner: RefCell::new(None),
            anchor_offset: Cell::default(),
            pending_seat: RefCell::default(),
            pending_grab: Cell::new(None),
            granted_grab: Cell::new(None),
        });
        let weak = Rc::downgrade(&this);
        surface
            .shell
            .set_popup_configure_callback(Some(Rc::new(move |bounds| {
                let Some(p) = weak.upgrade() else {
                    return 0;
                };
                let (Ok(resource), Some(s)) = (p.resource.upgrade(), p.surface.upgrade()) else {
                    return 0;
                };
                resource.configure(bounds.x(), bounds.y(), bounds.width(), bounds.height());
                s.configure_serial()
            })));
        let weak = Rc::downgrade(&this);
        surface.shell.set_close_callback(Some(Rc::new(move || {
            if let Some(p) = weak.upgrade() {
                if let Ok(resource) = p.resource.upgrade() {
                    resource.popup_done();
                    if let Some(server) = p.surface.upgrade().and_then(|s| s.server.upgrade()) {
                        if let Some(client) = resource.client() {
                            let _ = server.flush_client(&client.id());
                        }
                    }
                }
            }
        })));
        this
    }
}
pub fn create_xdg_shell_global(
    server: &Rc<Server<ProtocolState>>,
    manager: &Rc<WindowManager>,
    timeout: Duration,
) -> io::Result<GlobalId> {
    let id = server.with_state_mut(|state| {
        state.next_xdg_global = state
            .next_xdg_global
            .checked_add(1)
            .expect("xdg global identity exhausted");
        let id = state.next_xdg_global;
        state.xdg_globals.insert(
            id,
            Global {
                manager: Rc::downgrade(manager),
                ping_timeout: timeout,
            },
        );
        GlobalData(id)
    })?;
    Ok(server
        .handle()
        .create_global::<ProtocolState, base::XdgWmBase, _>(XDG_WM_BASE_VERSION, id))
}
fn words(values: Vec<u32>) -> Vec<u8> {
    values.into_iter().flat_map(u32::to_ne_bytes).collect()
}
fn send_toplevel_configure(
    resource: &top::XdgToplevel,
    state: ConfigureState,
    sent_capabilities: &Cell<Option<bool>>,
    sent_resizing: &Cell<bool>,
    surfaces: &SurfaceResources,
    hints: &WindowHintsRegistry,
    x: &XdgSurface,
) -> u32 {
    let version = resource.version();
    if version >= 5 && sent_capabilities.replace(Some(state.maximizable)) != Some(state.maximizable)
    {
        let mut caps = vec![];
        if state.maximizable {
            caps.push(top::WmCapabilities::Maximize as u32);
        }
        caps.extend([
            top::WmCapabilities::Fullscreen as u32,
            top::WmCapabilities::Minimize as u32,
        ]);
        resource.wm_capabilities(words(caps));
    }
    if sent_resizing.replace(state.resizing) != state.resizing {
        if let Some(id) = x.shell.root_surface() {
            hints.send_interactive_resize(surfaces, id, state.resizing);
        }
    }
    if version >= 4 {
        resource.configure_bounds(state.bounds.width, state.bounds.height);
    }
    let mut states = vec![];
    if state.state_type == WindowStateType::Maximized {
        states.push(top::State::Maximized as u32);
    }
    if state.state_type == WindowStateType::Fullscreen {
        states.push(top::State::Fullscreen as u32);
        if state.restore_state_type == WindowStateType::Maximized {
            states.push(top::State::Maximized as u32);
        }
    }
    if state.state_type.is_snapped() && version >= 2 {
        states.extend([
            top::State::TiledTop as u32,
            top::State::TiledBottom as u32,
            if state.state_type == WindowStateType::PrimarySnapped {
                top::State::TiledLeft as u32
            } else {
                top::State::TiledRight as u32
            },
        ]);
    }
    if state.resizing {
        states.push(top::State::Resizing as u32);
    }
    if state.activated {
        states.push(top::State::Activated as u32);
    }
    if state.suspended && version >= 6 {
        states.push(top::State::Suspended as u32);
    }
    resource.configure(state.size.width, state.size.height, words(states));
    x.configure_serial()
}
fn bind_toplevel(x: &Rc<XdgSurface>, resource: &top::XdgToplevel, state: &ProtocolState) {
    let weak = Rc::downgrade(x);
    let toplevel = resource.downgrade();
    let sent_capabilities = Cell::new(None);
    let sent_resizing = Cell::new(false);
    let surfaces = state.surface_resources.clone();
    let hints = state.window_hints.clone();
    x.shell.set_configure_callback(Some(Rc::new(move |state| {
        let (Some(x), Ok(resource)) = (weak.upgrade(), toplevel.upgrade()) else {
            return 0;
        };
        send_toplevel_configure(
            &resource,
            state,
            &sent_capabilities,
            &sent_resizing,
            &surfaces,
            &hints,
            &x,
        )
    })));
    let resource_weak = resource.downgrade();
    let server = x.server.clone();
    x.shell.set_close_callback(Some(Rc::new(move || {
        if let Ok(resource) = resource_weak.upgrade() {
            resource.close();
            if let Some((server, client)) = server.upgrade().zip(resource.client()) {
                let _ = server.flush_client(&client.id());
            }
        }
    })));
    let base = x.base.clone();
    x.shell.set_ping_callback(Some(Rc::new(move || {
        if let Some(base) = base.upgrade() {
            base.ping();
        }
    })));
    // Source kill uses the actual connection's process id, never reported
    // application metadata; guard the compositor process itself. The
    // WindowManager's full application/force quit integration is separate.
    let resource = resource.downgrade();
    let server = x.server.clone();
    x.shell.set_kill_callback(Some(Rc::new(move || {
        let (Ok(resource), Some(server)) = (resource.upgrade(), server.upgrade()) else {
            return;
        };
        let Some(client) = resource.client() else {
            return;
        };
        let Ok(credentials) = client.get_credentials(&server.handle()) else {
            return;
        };
        let pid = credentials.pid;
        if pid <= 0 || u32::try_from(pid).ok() == Some(std::process::id()) {
            return;
        }
        if let Some(pid) = rustix::process::Pid::from_raw(pid) {
            let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
        }
    })));
}
fn seat_for_interaction(
    state: &ProtocolState,
    x: &XdgSurface,
    seat: &wl_seat::WlSeat,
) -> Option<Rc<Seat>> {
    let expected = x.manager.upgrade()?.seat()?;
    state.seat_from_resource(seat).filter(|s| {
        Rc::ptr_eq(s, &expected)
            && !s.was_shutdown()
            && !s.session_gate().is_some_and(|g| g.restricts_input())
    })
}
fn surface_within(t: &SurfaceHierarchy, mut surface: SurfaceId, root: Option<SurfaceId>) -> bool {
    let Some(root) = root else {
        return false;
    };
    loop {
        if surface == root {
            return true;
        }
        if let Some(parent) = t.parent_surface(surface) {
            surface = parent;
        } else {
            return false;
        }
    }
}
fn drag_interaction(
    state: &ProtocolState,
    x: &XdgSurface,
    client: &Client,
    seat: &wl_seat::WlSeat,
    serial: u32,
) -> Option<Interaction> {
    let seat = seat_for_interaction(state, x, seat)?;
    let server = x.server.upgrade()?;
    let action = server.serial_tracker().interaction(serial, client, false)?;
    let surface = wl_surface::WlSurface::from_id(&server.handle(), action.surface.clone()).ok()?;
    let source = state.surface_resources.surface_from_resource(&surface)?;
    state
        .surfaces
        .read(|t| surface_within(t, source, x.shell.root_surface()))
        .then_some(())?;
    if action.touch_id.is_none() && seat.drag_serial(Some(source), serial) == 0 {
        return None;
    }
    Some(action)
}
fn popup_work_area(parent: &ShellSurface, manager: &WindowManager) -> Rect {
    let owner = parent.owner_window();
    let mut work = owner
        .as_ref()
        .map(|w| manager.work_area_for_output(manager.output_bounds_for(w)))
        .unwrap_or_default();
    if work.is_empty() {
        work = manager.work_area();
    }
    let origin = parent.absolute_origin();
    work.translated(-origin.x, -origin.y)
}
fn try_popup_grab(
    state: &ProtocolState,
    p: &Popup,
    client: &Client,
    seat: &wl_seat::WlSeat,
    serial: u32,
) -> bool {
    let Some(x) = p.surface.upgrade() else {
        return false;
    };
    let Some(manager) = x.manager.upgrade() else {
        return false;
    };
    let Some(_) = seat_for_interaction(state, &x, seat) else {
        return false;
    };
    let Some(parent) = x.shell.popup_parent() else {
        return false;
    };
    let mut inherited = false;
    if parent.role() == Role::Popup {
        let grabs = manager.popup_grabs();
        if grabs.last().is_none_or(|last| !Rc::ptr_eq(last, &parent))
            || parent.grab_client() != PopupGrabClient::Wayland(client.id())
        {
            return false;
        }
        inherited = state.xdg_popups.values().any(|p| {
            p.surface
                .upgrade()
                .is_some_and(|s| Rc::ptr_eq(&s.shell, &parent))
                && p.granted_grab.get() == Some(serial)
        });
    }
    if !inherited {
        let Some(server) = x.server.upgrade() else {
            return false;
        };
        let Some(action) = server.serial_tracker().interaction(serial, client, true) else {
            return false;
        };
        let Ok(surface) = wl_surface::WlSurface::from_id(&server.handle(), action.surface) else {
            return false;
        };
        let Some(source) = state.surface_resources.surface_from_resource(&surface) else {
            return false;
        };
        let root = x
            .shell
            .popup_anchor_surface()
            .or_else(|| parent.root_surface());
        if !state.surfaces.read(|t| surface_within(t, source, root)) {
            return false;
        }
        server.serial_tracker().mark_popup_interaction_used(serial);
    }
    p.granted_grab.set(Some(serial));
    state.mutate_surfaces(|t| x.shell.grab(t, PopupGrabClient::Wayland(client.id())));
    true
}
impl GlobalDispatch<base::XdgWmBase, GlobalData> for ProtocolState {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<base::XdgWmBase>,
        id: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        let native = init.init(r, ());
        if let Some(g) = state.xdg_globals.get(&id.0) {
            if let Some((manager, server)) = g.manager.upgrade().zip(state.server()) {
                state.xdg_bases.insert(
                    native.id(),
                    WmBase::new(&native, &server, &manager, g.ping_timeout),
                );
            }
        }
    }
}
impl Dispatch<base::XdgWmBase, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &base::XdgWmBase,
        request: base::Request,
        _: &(),
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let Some(wm) = state.xdg_bases.get(&r.id()).cloned() else {
            return;
        };
        match request {
            base::Request::Destroy => {
                if wm.has_surfaces() {
                    r.post_error(
                        base::Error::DefunctSurfaces,
                        "xdg_wm_base was destroyed before its surfaces",
                    );
                }
            }
            base::Request::CreatePositioner { id } => {
                let native = init.init(id, ());
                state
                    .xdg_positioners
                    .insert(native.id(), WaylandPositioner::default());
            }
            base::Request::GetXdgSurface { id, surface } => {
                let native = init.init(id, ());
                let Some(root) = state
                    .surface_resources
                    .surface_from_resource(&surface)
                    .filter(|_| surface.client().is_some_and(|c| c.id() == client.id()))
                else {
                    r.post_error(base::Error::Role, "surface is gone");
                    return;
                };
                if state.surfaces.read(|t| t.has_role(root)) {
                    r.post_error(
                        base::Error::Role,
                        "surface has already been assigned a role",
                    );
                    return;
                }
                let Some(manager) = wm.manager.upgrade() else {
                    return;
                };
                if state.surfaces.read(|t| {
                    t.surface(root)
                        .is_some_and(|s| s.has_contents() || s.has_pending_attached_buffer())
                }) {
                    r.post_error(
                        base::Error::InvalidSurfaceState,
                        "surface already has attached content",
                    );
                    return;
                }
                let dispatcher = state.surfaces.clone();
                let Some(Some(shell)) = state.mutate_surfaces(|t| {
                    if !t.reserve_xdg_surface(root) {
                        return None;
                    }
                    ShellSurface::new(t, dispatcher, &manager, root)
                }) else {
                    return;
                };
                if let Ok(credentials) = client.get_credentials(display) {
                    shell.set_process_id(i64::from(credentials.pid));
                }
                let x = Rc::new(XdgSurface {
                    shell,
                    resource: native.downgrade(),
                    base: Rc::downgrade(&wm),
                    manager: Rc::downgrade(&manager),
                    server: wm.server.clone(),
                    has_role_object: Cell::new(false),
                    initial_commit_received: Cell::new(false),
                    acknowledged: Cell::new(false),
                    committed_buffer: Cell::new(false),
                });
                wm.members.borrow_mut().push(Rc::downgrade(&x));
                state.xdg_surfaces.insert(native.id(), x);
            }
            base::Request::Pong { serial } => {
                state.mutate_surfaces(|t| wm.pong(t, serial));
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &base::XdgWmBase, _: &()) {
        state.xdg_bases.remove(&r.id());
    }
}
impl Dispatch<positioner::XdgPositioner, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &positioner::XdgPositioner,
        request: positioner::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(p) = state.xdg_positioners.get_mut(&r.id()) else {
            return;
        };
        match request {
            positioner::Request::SetSize { width, height } => {
                if width < 1 || height < 1 {
                    r.post_error(
                        positioner::Error::InvalidInput,
                        "width and height must be positive and non-zero",
                    );
                } else {
                    p.set_size(Size::new(width, height));
                }
            }
            positioner::Request::SetAnchorRect {
                x,
                y,
                width,
                height,
            } => {
                if width < 1 || height < 1 {
                    r.post_error(
                        positioner::Error::InvalidInput,
                        "width and height must be positive and non-zero",
                    );
                } else {
                    p.set_anchor_rect(client_rect(x, y, width, height));
                }
            }
            positioner::Request::SetAnchor { anchor } => p.set_anchor(anchor.into()),
            positioner::Request::SetGravity { gravity } => p.set_gravity(gravity.into()),
            positioner::Request::SetConstraintAdjustment {
                constraint_adjustment,
            } => p.set_adjustment(constraint_adjustment.into()),
            positioner::Request::SetOffset { x, y } => p.set_offset(Point::new(x, y)),
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &positioner::XdgPositioner, _: &()) {
        state.xdg_positioners.remove(&r.id());
    }
}
impl Dispatch<xs::XdgSurface, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &xs::XdgSurface,
        request: xs::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let Some(x) = state.xdg_surfaces.get(&r.id()).cloned() else {
            return;
        };
        match request {
            xs::Request::Destroy => {
                if x.has_role_object.get() {
                    r.post_error(
                        xs::Error::DefunctRoleObject,
                        "the role object must be destroyed before the xdg_surface",
                    );
                }
            }
            xs::Request::GetToplevel { id } => {
                let native = init.init(id, ());
                if x.has_role_object.get() || x.shell.has_role() {
                    r.post_error(
                        xs::Error::AlreadyConstructed,
                        "surface has already been constructed",
                    );
                    return;
                }
                if state.mutate_surfaces(|t| x.shell.set_toplevel(t)) != Some(true) {
                    r.post_error(
                        xs::Error::AlreadyConstructed,
                        "surface has already been constructed",
                    );
                    return;
                }
                x.has_role_object.set(true);
                bind_toplevel(&x, &native, state);
                state.xdg_toplevels.insert(native.id(), Rc::downgrade(&x));
            }
            xs::Request::GetPopup {
                id,
                parent,
                positioner,
            } => {
                let native = init.init(id, ());
                if x.has_role_object.get() || x.shell.has_role() {
                    r.post_error(
                        xs::Error::AlreadyConstructed,
                        "surface has already been constructed",
                    );
                    return;
                }
                let p = state.xdg_positioners.get(&positioner.id()).cloned();
                let Some(p) = p.filter(|p| !p.size().is_empty()) else {
                    r.post_error(
                        base::Error::InvalidPositioner,
                        "the positioner is incomplete",
                    );
                    return;
                };
                if let Some(parent) = parent {
                    let Some(parent) = state
                        .xdg_surfaces
                        .get(&parent.id())
                        .filter(|p| p.shell.has_role())
                        .cloned()
                    else {
                        r.post_error(xs::Error::NotConstructed, "popup parent not constructed");
                        return;
                    };
                    let Some(manager) = x.manager.upgrade() else {
                        return;
                    };
                    let bounds = p
                        .calculate_bounds(popup_work_area(&parent.shell, &manager))
                        .to_rect();
                    if state.mutate_surfaces(|t| x.shell.set_popup(t, &parent.shell, bounds))
                        != Some(true)
                    {
                        r.post_error(
                            base::Error::InvalidPopupParent,
                            "the popup parent is the popup itself or a descendant",
                        );
                        return;
                    }
                    let binding = Popup::new(&x, &native);
                    x.has_role_object.set(true);
                    state.xdg_popups.insert(native.id(), binding);
                } else {
                    let binding = Popup::new(&x, &native);
                    binding.waiting_positioner.replace(Some(p));
                    x.has_role_object.set(true);
                    state.xdg_popups.insert(native.id(), binding);
                }
            }
            xs::Request::SetWindowGeometry {
                x: left,
                y: top,
                width,
                height,
            } => {
                if width <= 0 || height <= 0 {
                    r.post_error(
                        xs::Error::InvalidSize,
                        "window geometry must have positive size",
                    );
                } else {
                    x.shell.set_geometry(client_rect(left, top, width, height));
                }
            }
            xs::Request::AckConfigure { serial } => {
                if !x.shell.acknowledge_configure(serial) {
                    r.post_error(
                        xs::Error::InvalidSerial,
                        "the serial was never sent, or has already been superseded",
                    );
                } else {
                    x.acknowledged.set(true);
                }
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &xs::XdgSurface, _: &()) {
        if let Some(x) = state.xdg_surfaces.remove(&r.id()) {
            // Source liveXdgSurfaces removes this identity immediately, even
            // if scene teardown must wait for the dispatcher to become idle.
            if let Some(base) = x.base.upgrade() {
                let identity = Rc::downgrade(&x);
                base.members
                    .borrow_mut()
                    .retain(|member| !member.ptr_eq(&identity));
            }
            state.surfaces.mutate_when_idle(move |t| {
                if let Some(root) = x.shell.root_surface() {
                    t.release_xdg_surface(root);
                }
                x.shell.shutdown(t);
            });
        }
    }
}
fn resize_edge(edge: WEnum<top::ResizeEdge>) -> Option<ResizeEdge> {
    let WEnum::Value(edge) = edge else {
        return None;
    };
    Some(match edge {
        top::ResizeEdge::Top => ResizeEdge::Top,
        top::ResizeEdge::Bottom => ResizeEdge::Bottom,
        top::ResizeEdge::Left => ResizeEdge::Left,
        top::ResizeEdge::Right => ResizeEdge::Right,
        top::ResizeEdge::TopLeft => ResizeEdge::TopLeft,
        top::ResizeEdge::TopRight => ResizeEdge::TopRight,
        top::ResizeEdge::BottomLeft => ResizeEdge::BottomLeft,
        top::ResizeEdge::BottomRight => ResizeEdge::BottomRight,
        _ => return None,
    })
}
impl Dispatch<top::XdgToplevel, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &top::XdgToplevel,
        request: top::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use top::Request::*;
        let x = state.xdg_toplevels.get(&r.id()).and_then(Weak::upgrade);
        match request {
            Destroy => state.check_xdg_decoration_orphan(r),
            ShowWindowMenu { .. } => {}
            Resize {
                seat,
                serial,
                edges,
            } => {
                let Some(edge) = resize_edge(edges) else {
                    r.post_error(top::Error::InvalidResizeEdge, "invalid resize edge");
                    return;
                };
                if let Some(x) = x {
                    if let Some(action) = drag_interaction(state, &x, client, &seat, serial) {
                        state.mutate_surfaces(|t| {
                            x.shell.start_resize(
                                t,
                                edge,
                                action.touch_id.is_some(),
                                action.touch_id,
                            )
                        });
                    }
                }
            }
            SetMinSize { width, height } => {
                if width < 0 || height < 0 {
                    r.post_error(
                        top::Error::InvalidSize,
                        "width and height must not be negative",
                    );
                } else if let Some(x) = x {
                    x.shell.set_minimum_size(Size::new(width, height));
                }
            }
            SetMaxSize { width, height } => {
                if width < 0 || height < 0 {
                    r.post_error(
                        top::Error::InvalidSize,
                        "width and height must not be negative",
                    );
                } else if let Some(x) = x {
                    x.shell.set_maximum_size(Size::new(width, height));
                }
            }
            _ => {
                let Some(x) = x else {
                    return;
                };
                match request {
                    SetParent { parent } => {
                        let parent = parent
                            .and_then(|p| state.xdg_toplevels.get(&p.id()).and_then(Weak::upgrade))
                            .map(|p| p.shell.clone());
                        if state.mutate_surfaces(|t| x.shell.set_transient_parent(t, parent))
                            == Some(false)
                        {
                            r.post_error(
                                top::Error::InvalidParent,
                                "the parent is the surface itself or one of its descendants",
                            );
                        }
                    }
                    SetTitle { title } => {
                        state.mutate_surfaces(|t| x.shell.set_title(t, title));
                    }
                    SetAppId { app_id } => {
                        state.mutate_surfaces(|t| x.shell.set_application_id(t, app_id));
                    }
                    Move { seat, serial } => {
                        if let Some(action) = drag_interaction(state, &x, client, &seat, serial) {
                            state.mutate_surfaces(|t| {
                                x.shell
                                    .start_move(t, action.touch_id.is_some(), action.touch_id)
                            });
                        }
                    }
                    SetMaximized => {
                        state.mutate_surfaces(|t| x.shell.maximize(t));
                    }
                    UnsetMaximized => {
                        state.mutate_surfaces(|t| x.shell.unmaximize(t));
                    }
                    SetFullscreen { output } => {
                        let output = output
                            .and_then(|o| state.outputs.output_name_from_resource(&o))
                            .unwrap_or_default();
                        state.mutate_surfaces(|t| {
                            x.shell.set_fullscreen_output(t, output);
                            x.shell.set_fullscreen(t, true);
                        });
                    }
                    UnsetFullscreen => {
                        state.mutate_surfaces(|t| x.shell.set_fullscreen(t, false));
                    }
                    SetMinimized => {
                        state.mutate_surfaces(|t| x.shell.minimize(t));
                    }
                    _ => {}
                }
            }
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &top::XdgToplevel, _: &()) {
        if let Some(x) = state
            .xdg_toplevels
            .remove(&r.id())
            .and_then(|x| x.upgrade())
        {
            state.surfaces.mutate_when_idle(move |t| x.clear_role(t));
        }
    }
}
impl Dispatch<popup::XdgPopup, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &popup::XdgPopup,
        request: popup::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(p) = state.xdg_popups.get(&r.id()).cloned() else {
            return;
        };
        let x = p.surface.upgrade();
        match request {
            popup::Request::Destroy => {}
            popup::Request::Grab { seat, serial } => {
                let Some(x) = x.filter(|x| x.shell.window().is_none()) else {
                    r.post_error(
                        popup::Error::InvalidGrab,
                        "cannot grab an already mapped or destroyed popup",
                    );
                    return;
                };
                if p.granted_grab.get().is_some() {
                    return;
                }
                if p.waiting_positioner.borrow().is_some() {
                    p.pending_seat.replace(Some(seat.downgrade()));
                    p.pending_grab.set(Some(serial));
                    return;
                }
                if !try_popup_grab(state, &p, client, &seat, serial) {
                    state.mutate_surfaces(|t| x.shell.dismiss_popup(t));
                }
            }
            popup::Request::Reposition { positioner, token } => {
                let Some(x) = x else {
                    return;
                };
                let Some(parent) = x.shell.popup_parent() else {
                    return;
                };
                let Some(manager) = x.manager.upgrade() else {
                    return;
                };
                let Some(p2) = state.xdg_positioners.get(&positioner.id()) else {
                    return;
                };
                r.repositioned(token);
                let bounds = p2
                    .calculate_bounds_offset(
                        popup_work_area(&parent, &manager),
                        p.anchor_offset.get(),
                    )
                    .to_rect();
                state.mutate_surfaces(|t| x.shell.reposition(t, bounds));
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &popup::XdgPopup, _: &()) {
        if let Some(x) = state
            .xdg_popups
            .remove(&r.id())
            .and_then(|p| p.surface.upgrade())
        {
            state.surfaces.mutate_when_idle(move |t| x.clear_role(t));
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParentlessPopupResult {
    Adopted,
    HasParent,
    Dismissed,
}
impl ProtocolState {
    /// Wire validation occurs before consuming pending state or waiting on a fence.
    pub(super) fn validate_xdg_commit(&self, id: SurfaceId) -> bool {
        let Some(x) = self
            .xdg_surfaces
            .values()
            .find(|x| x.shell.root_surface() == Some(id))
        else {
            return true;
        };
        let Ok(resource) = x.resource.upgrade() else {
            return false;
        };
        if !x.has_role_object.get() || !x.shell.has_role() {
            resource.post_error(xs::Error::NotConstructed, "xdg_surface is missing a role");
            return false;
        }
        let attachment = self
            .surfaces
            .read(|t| t.surface(id).and_then(|s| s.pending_attachment()));
        if attachment == Some(true) {
            if !x.initial_commit_received.get() || !x.acknowledged.get() {
                resource.post_error(
                    xs::Error::UnconfiguredBuffer,
                    "initial configure has not been acknowledged",
                );
                return false;
            }
            x.committed_buffer.set(true);
        } else if attachment == Some(false) && x.committed_buffer.replace(false) {
            x.initial_commit_received.set(false);
            x.acknowledged.set(false);
        } else {
            x.initial_commit_received.set(true);
        }
        true
    }
    pub(super) fn check_xdg_surface_destroy(&self, id: SurfaceId) {
        for x in self
            .xdg_surfaces
            .values()
            .filter(|x| x.shell.root_surface() == Some(id))
        {
            // The original refuses destruction of the mapped role (see
            // xdg_shell_protocol_test) but permits a never-mapped toplevel
            // to lose the surface and remain inert (xdg_toplevel_drag test).
            if x.has_role_object.get() && x.shell.window().is_some() {
                if let Ok(resource) = x.resource.upgrade() {
                    resource.post_error(
                        xs::Error::DefunctRoleObject,
                        "the role object must be destroyed before the wl_surface",
                    );
                }
            }
        }
    }
    pub fn toplevel_shell_surface_for_surface(
        &self,
        surface: &wl_surface::WlSurface,
    ) -> Option<Rc<ShellSurface>> {
        let id = self.surface_resources.surface_from_resource(surface)?;
        self.xdg_surfaces
            .values()
            .find(|s| s.shell.root_surface() == Some(id) && s.shell.role() == Role::Toplevel)
            .map(|s| s.shell.clone())
    }
    pub fn shell_surface_for_toplevel(
        &self,
        resource: &top::XdgToplevel,
    ) -> Option<Rc<ShellSurface>> {
        self.xdg_toplevels
            .get(&resource.id())?
            .upgrade()
            .map(|x| x.shell.clone())
    }
    pub fn adopt_parentless_popup(
        &self,
        resource: &popup::XdgPopup,
        parent: Option<&Rc<ShellSurface>>,
        offset: Point,
        adopt: impl FnOnce(&Rc<ShellSurface>, Rect) -> bool,
    ) -> ParentlessPopupResult {
        let Some(p) = self.xdg_popups.get(&resource.id()) else {
            return ParentlessPopupResult::HasParent;
        };
        let Some(x) = p.surface.upgrade().filter(|x| !x.shell.has_role()) else {
            return ParentlessPopupResult::HasParent;
        };
        let Some(positioner) = p.waiting_positioner.borrow_mut().take() else {
            return ParentlessPopupResult::HasParent;
        };
        let Some((parent, manager)) = parent.zip(x.manager.upgrade()) else {
            x.shell.close();
            return ParentlessPopupResult::Dismissed;
        };
        let bounds = positioner
            .calculate_bounds_offset(popup_work_area(parent, &manager), offset)
            .to_rect();
        if !adopt(&x.shell, bounds) {
            x.shell.close();
            return ParentlessPopupResult::Dismissed;
        }
        p.anchor_offset.set(offset);
        if let Some(serial) = p.pending_grab.take() {
            let seat = p
                .pending_seat
                .borrow()
                .as_ref()
                .and_then(|seat| seat.upgrade().ok());
            let ok = seat
                .zip(resource.client())
                .is_some_and(|(seat, client)| try_popup_grab(self, p, &client, &seat, serial));
            if !ok {
                self.mutate_surfaces(|t| x.shell.dismiss_popup(t));
                return ParentlessPopupResult::Dismissed;
            }
        }
        p.pending_seat.replace(None);
        if parent.role() == Role::LayerHost {
            // Unlike the private status-item protocol, standard layer-shell
            // may assign a popup parent before the layer is mapped. Retain
            // the complete positioner and defer the initial configure until
            // the popup has committed and the actual layer is placed.
            x.shell
                .defer_layer_popup_configure(Rc::new(move |parent, manager| {
                    positioner
                        .calculate_bounds_offset(popup_work_area(parent, manager), offset)
                        .to_rect()
                }));
        } else {
            // Existing private status-item adoption owns its source handshake.
            x.initial_commit_received.set(true);
            self.mutate_surfaces(|t| x.shell.configure_popup(t));
        }
        ParentlessPopupResult::Adopted
    }
}
