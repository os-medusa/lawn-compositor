// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source CompositorShell::initWayland's currently ported global owners.
//! Capture/control/graphics-specific registration remain separate.
use super::{
    compositor_options::CompositorOptions,
    session_security::{executable_security_from_options, launch_input_method},
};
use crate::{
    compositor::fence_watch::SurfaceDispatcher,
    display::display_manager::DisplayManager,
    input::{input_manager::InputManager, input_method_settings::InputMethodSettings, seat::Seat},
    scene::node::NodeRef,
    wayland::{
        protocol_globals::{CoreGlobals, register_core_globals},
        protocols::ProtocolState,
        restricted_globals::{RestrictedDependencies, RestrictedGlobals},
        security_delegate::ExecutableSecurityDelegate,
        server::Server,
    },
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::{event_loop::EventLoop, geometry::Rect};
use std::{cell::RefCell, io, os::unix::net::UnixListener, path::Path, rc::Rc, sync::Arc};

pub struct WaylandDependencies<'a> {
    pub options: &'a CompositorOptions,
    pub event_loop: &'a Rc<EventLoop>,
    pub compositor: &'a SurfaceDispatcher,
    pub seat: &'a Rc<Seat>,
    pub input: &'a InputManager,
    pub window_manager: &'a Rc<WindowManager>,
    pub display_manager: &'a Rc<DisplayManager>,
    pub input_method_popup_layer: NodeRef,
    pub input_method_settings: Rc<InputMethodSettings>,
    pub dependency_bindir: &'a Path,
    pub portal_backend: &'a Path,
    pub packed_rgb10_shm: bool,
}

pub struct WaylandInitialization {
    pub server: Rc<Server<ProtocolState>>,
    pub core: CoreGlobals,
    pub restricted: RestrictedGlobals,
    pub security: Arc<ExecutableSecurityDelegate>,
    event_loop: Rc<EventLoop>,
    socket_name: String,
    inherited_listener: RefCell<Option<UnixListener>>,
}
impl WaylandInitialization {
    /// Construct the original already-ported global groups on one server.
    /// No clients can observe a partly registered registry because listening
    /// and event-loop dispatch are explicitly started by the host afterwards.
    pub fn new(deps: WaylandDependencies<'_>) -> io::Result<Self> {
        let d = deps;
        d.compositor
            .mutate(|tree| tree.set_output_scale(d.options.scale))?;
        let server = ProtocolState::create_server(d.compositor.clone(), d.packed_rgb10_shm)?;
        let security = Arc::new(executable_security_from_options(
            d.options,
            d.dependency_bindir,
            d.portal_backend,
        )?);
        let core = register_core_globals(&server, d.seat, d.input, d.window_manager)?;
        let manager = Rc::downgrade(d.window_manager);
        let displays = Rc::downgrade(d.display_manager);
        // Source registerInputMethod chooses the caret's logical display and
        // its reserved work area; without a display, use the main WM work area.
        let placement_area: Rc<dyn Fn(Rect) -> Rect> = Rc::new(move |caret| {
            let Some(manager) = manager.upgrade() else {
                return Rect::default();
            };
            displays
                .upgrade()
                .and_then(|display| display.display_for_rect(caret))
                .map_or_else(
                    || manager.work_area(),
                    |display| manager.work_area_for_output(display.bounds),
                )
        });
        let restricted = RestrictedGlobals::register(RestrictedDependencies {
            server: &server,
            seat: d.seat,
            manager: d.window_manager,
            security: security.clone(),
            input_method_popup_layer: d.input_method_popup_layer,
            placement_area: Some(placement_area),
            input_method_settings: d.input_method_settings,
            launch_input_method: launch_input_method(d.options),
            input_method_override: d.options.input_method_id.clone(),
        })?;
        server.with_state_mut(|state| {
            state.set_shell_layer_placement_gate(restricted.privileged.gate())
        })?;
        Ok(Self {
            server,
            core,
            restricted,
            security,
            event_loop: d.event_loop.clone(),
            socket_name: d.options.socket_name.clone(),
            inherited_listener: RefCell::new(None),
        })
    }
    /// The actual listener is installed only after the normal startup gates.
    pub fn set_inherited_listener(&self, listener: UnixListener) -> io::Result<()> {
        let mut pending = self.inherited_listener.borrow_mut();
        if pending.is_some() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        *pending = Some(listener);
        Ok(())
    }
    /// Original Server::addSocket and start. The caller is responsible for
    /// any still-unported global groups and readiness publication.
    pub fn listen_and_start(&self) -> io::Result<()> {
        if let Some(listener) = self.inherited_listener.borrow_mut().take() {
            self.server
                .add_inherited_socket(&self.socket_name, listener)?;
        } else {
            self.server.add_socket(&self.socket_name)?;
        }
        self.server.start_on(&self.event_loop)
    }
    pub fn shutdown(&self) -> io::Result<()> {
        self.server.shutdown()?;
        self.restricted.shutdown()
    }
}
