// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source ProtocolGlobals restricted registration slice. Image capture and
//! computer-control protocols are intentionally not advertised by this owner.
use super::{
    input_method_globals::InputMethodGlobals,
    privileged_client::PrivilegedClients,
    protocols::{
        ProtocolState, cutefish_shell::create_cutefish_shell_global,
        data_control::create_data_control_globals,
        window_placement::create_window_placement_global,
    },
    security_delegate::{ClientAuthorizer, SecurityDelegate},
    server::Server,
};
use crate::{
    input::{input_method_settings::InputMethodSettings, seat::Seat},
    scene::node::NodeRef,
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::geometry::Rect;
use std::{
    cell::Cell,
    io,
    rc::{Rc, Weak},
    sync::Arc,
};
use wayland_server::backend::GlobalId;

/// The backend has one identity gate per server, created before clients can
/// reach any restricted registry. Retain the owner for the session lifetime.
pub struct RestrictedGlobals {
    server: Weak<Server<ProtocolState>>,
    pub privileged: PrivilegedClients<ProtocolState>,
    pub input_method: Rc<InputMethodGlobals>,
    clipboard_globals: (GlobalId, GlobalId),
    placement_global: GlobalId,
    shell_global: GlobalId,
    stopped: Cell<bool>,
}

pub struct RestrictedDependencies<'a> {
    pub server: &'a Rc<Server<ProtocolState>>,
    pub seat: &'a Rc<Seat>,
    pub manager: &'a Rc<WindowManager>,
    pub security: Arc<dyn SecurityDelegate>,
    pub input_method_popup_layer: NodeRef,
    pub placement_area: Option<Rc<dyn Fn(Rect) -> Rect>>,
    pub input_method_settings: Rc<InputMethodSettings>,
    pub launch_input_method: bool,
    pub input_method_override: String,
}
impl RestrictedGlobals {
    /// Call after core globals on the same server, before dispatching clients.
    /// Capture/computer control must be registered by the completed host.
    pub fn register(deps: RestrictedDependencies<'_>) -> io::Result<Self> {
        let d = deps;
        let privileged = PrivilegedClients::new(d.server);
        // Original registerInputMethod: only launcher identity authorizes the
        // IME, while the executable key policy additionally authorizes typing.
        let security = d.security.clone();
        let typists: ClientAuthorizer = Arc::new(move |client| security.can_send_keys(client));
        let input_method = InputMethodGlobals::register(
            d.server,
            d.seat.clone(),
            d.input_method_popup_layer,
            d.placement_area,
            typists,
            d.input_method_settings,
            d.launch_input_method,
            d.input_method_override,
        )?;
        let security = d.security.clone();
        let gate = privileged.gate();
        let clipboard = Arc::new(move |client: &wayland_server::Client| {
            gate.is_trusted(client) || security.can_manage_clipboard(client)
        });
        let clipboard_globals = create_data_control_globals(d.server, d.seat, clipboard)?;
        let security = d.security;
        let placement_global = create_window_placement_global(
            d.server,
            d.manager,
            Arc::new(move |client| security.can_place_windows(client)),
        )?;
        let shell_global = create_cutefish_shell_global(d.server, d.manager, &privileged)?;
        Ok(Self {
            server: Rc::downgrade(d.server),
            privileged,
            input_method,
            clipboard_globals,
            placement_global,
            shell_global,
            stopped: Cell::new(false),
        })
    }
    /// Source shutdown is after clients are gone and before the native
    /// display is destroyed. Do not remove globals under live resources.
    pub fn shutdown(&self) -> io::Result<()> {
        if self.stopped.get() {
            return Ok(());
        }
        let Some(server) = self.server.upgrade() else {
            self.input_method.shutdown();
            self.privileged.shutdown();
            self.stopped.set(true);
            return Ok(());
        };
        if server.tracked_client_count() != 0 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Wayland clients still connected",
            ));
        }
        let handle = server.handle();
        for global in [&self.clipboard_globals.0, &self.clipboard_globals.1] {
            handle.disable_global::<ProtocolState>(global.clone());
            handle.remove_global::<ProtocolState>(global.clone());
        }
        self.input_method.shutdown();
        handle.disable_global::<ProtocolState>(self.placement_global.clone());
        handle.remove_global::<ProtocolState>(self.placement_global.clone());
        handle.disable_global::<ProtocolState>(self.shell_global.clone());
        handle.remove_global::<ProtocolState>(self.shell_global.clone());
        server.with_state_mut(|state| state.release_restricted_globals())?;
        self.privileged.shutdown();
        self.stopped.set(true);
        Ok(())
    }
}
