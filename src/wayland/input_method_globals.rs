// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Original ProtocolGlobals::registerInputMethod/startInputMethod/
// setInputMethodX11Display/sceneChanged/shutdown portion.
use super::{
    input_method_launcher::InputMethodLauncher,
    protocols::{
        ProtocolState,
        input_method_relay::InputMethodManager,
        native_input_method_v2::{Authorizer, create_input_method_v2_global},
        native_text_input_v1::create_text_input_v1_global,
        native_text_input_v3::create_text_input_v3_global,
        virtual_keyboard::create_virtual_keyboard_v1_global,
    },
    server::Server,
};
use crate::{
    core::process_environment::child_environment,
    input::{input_method_settings::InputMethodSettings, seat::Seat},
    scene::node::NodeRef,
};
use lawn_toolkit::base::{geometry::Rect, signal::Subscription};
use std::{
    cell::{Cell, RefCell},
    ffi::{OsStr, OsString},
    io,
    rc::{Rc, Weak},
    sync::Arc,
};
use wayland_server::backend::GlobalId;

/// Preserve the source environment without inherited X11/Wayland endpoint
/// variables from another compositor. Process adds the private WAYLAND_SOCKET
/// descriptor after this snapshot.
pub fn input_method_environment(
    wayland_display: &OsStr,
    x11_display: &OsStr,
    x11_authority: &OsStr,
) -> Vec<(OsString, OsString)> {
    let mut environment = child_environment();
    environment
        .retain(|(key, _)| key != "WAYLAND_DISPLAY" && key != "DISPLAY" && key != "XAUTHORITY");
    environment.push(("WAYLAND_DISPLAY".into(), wayland_display.into()));
    if !x11_display.is_empty() {
        environment.push(("DISPLAY".into(), x11_display.into()));
        environment.push(("XAUTHORITY".into(), x11_authority.into()));
    }
    environment
}
pub struct InputMethodGlobals {
    server: Weak<Server<ProtocolState>>,
    relay: Rc<InputMethodManager>,
    launcher: Rc<InputMethodLauncher<ProtocolState>>,
    settings: Rc<InputMethodSettings>,
    globals: RefCell<Vec<GlobalId>>,
    launch_input_method: bool,
    input_method_override: String,
    started: Cell<bool>,
    stopped: Cell<bool>,
    running_connection: RefCell<Option<Subscription>>,
    command_connection: RefCell<Option<Subscription>>,
}
impl InputMethodGlobals {
    pub fn register(
        server: &Rc<Server<ProtocolState>>,
        seat: Rc<Seat>,
        popup_layer: NodeRef,
        placement_area: Option<Rc<dyn Fn(Rect) -> Rect>>,
        typists: Authorizer,
        settings: Rc<InputMethodSettings>,
        launch_input_method: bool,
        input_method_override: String,
    ) -> io::Result<Rc<Self>> {
        let relay = InputMethodManager::new(server, seat)?;
        relay.set_popup_layer(popup_layer);
        if let Some(area) = placement_area {
            relay.set_placement_area(area);
        }
        let launcher = InputMethodLauncher::new(server, None)?;
        let gate = launcher.gate();
        let authorize: Authorizer = Arc::new(move |client| gate.is_input_method(client));
        let globals = Rc::new(Self {
            server: Rc::downgrade(server),
            relay: relay.clone(),
            launcher,
            settings,
            globals: RefCell::default(),
            launch_input_method,
            input_method_override,
            started: Cell::new(false),
            stopped: Cell::new(false),
            running_connection: RefCell::default(),
            command_connection: RefCell::default(),
        });
        globals
            .globals
            .borrow_mut()
            .push(create_text_input_v3_global(server, relay.clone())?);
        globals
            .globals
            .borrow_mut()
            .push(create_text_input_v1_global(server, relay.clone())?);
        globals
            .globals
            .borrow_mut()
            .push(create_input_method_v2_global(
                server,
                relay.clone(),
                authorize.clone(),
            )?);
        globals
            .globals
            .borrow_mut()
            .push(create_virtual_keyboard_v1_global(
                server, relay, authorize, typists,
            )?);
        let weak = Rc::downgrade(&globals);
        let running = globals.launcher.running_changed.connect(move |_| {
            if let Some(globals) = weak.upgrade() {
                globals.settings.set_running(globals.launcher.is_running());
            }
        });
        globals.running_connection.replace(Some(running));
        Ok(globals)
    }
    pub fn relay(&self) -> &Rc<InputMethodManager> {
        &self.relay
    }
    pub fn launcher(&self) -> &Rc<InputMethodLauncher<ProtocolState>> {
        &self.launcher
    }
    pub fn settings(&self) -> &Rc<InputMethodSettings> {
        &self.settings
    }
    /// Source startInputMethod: an explicit development override is not a
    /// configurable or persistent selection, so it must not export settings.
    pub(crate) fn configurable_settings(&self) -> Option<&Rc<InputMethodSettings>> {
        (self.launch_input_method && self.input_method_override.is_empty() && !self.stopped.get())
            .then_some(&self.settings)
    }
    pub fn start_input_method(self: &Rc<Self>) {
        if !self.launch_input_method || self.stopped.get() || self.started.replace(true) {
            return;
        }
        let Some(server) = self.server.upgrade() else {
            return;
        };
        self.launcher.set_environment(input_method_environment(
            OsStr::new(&server.socket_name()),
            OsStr::new(""),
            OsStr::new(""),
        ));
        if !self.input_method_override.is_empty() {
            self.settings
                .override_input_method(&self.input_method_override);
        }
        // SessionServicesRuntime exports configurable settings only; an
        // explicit override deliberately has no D-Bus selection service.
        let weak = Rc::downgrade(self);
        let command = self.settings.command_changed.connect(move |_| {
            if let Some(globals) = weak.upgrade() {
                globals.launcher.set_command(globals.settings.command());
            }
        });
        self.command_connection.replace(Some(command));
        self.launcher.set_command(self.settings.command());
    }
    pub fn set_input_method_x11_display(&self, x11_display: &OsStr, x11_authority: &OsStr) {
        if !self.launch_input_method || !self.started.get() || self.stopped.get() {
            return;
        }
        let Some(server) = self.server.upgrade() else {
            return;
        };
        self.launcher.set_environment(input_method_environment(
            OsStr::new(&server.socket_name()),
            x11_display,
            x11_authority,
        ));
        self.launcher.restart();
    }
    pub fn scene_changed(&self) {
        if !self.stopped.get() {
            self.relay.scene_changed();
        }
    }
    pub fn shutdown(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.command_connection.borrow_mut().take();
        self.launcher.set_command(vec![]);
        self.settings.set_running(false);
        self.running_connection.borrow_mut().take();
        if let Some(server) = self.server.upgrade() {
            let handle = server.handle();
            for global in self.globals.borrow_mut().drain(..) {
                handle.disable_global::<ProtocolState>(global.clone());
                handle.remove_global::<ProtocolState>(global);
            }
        }
        self.relay.shutdown();
    }
}
impl Drop for InputMethodGlobals {
    fn drop(&mut self) {
        self.shutdown();
    }
}
