// Use of this source code is governed by the BSD license in LICENSE.
// Source: XwaylandServer::launch (Wayland half), destroy listener, applyScale,
// applyCursorScale and teardown. The caller owns XWM and process separately.
use super::{
    server_scale::{apply_cursor_scale, apply_scale},
    surface_association::SurfaceAssociation,
    xwayland_keyboard_grab::XwaylandKeyboardGrab,
    xwayland_shell::XwaylandShell,
};
use crate::{
    ipc::local_dispatch::{LocalEndpoint, LocalProxy},
    wayland::{client_tracker::InputEvidenceScope, protocols::ProtocolState, server::Server},
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::event_loop::EventLoop;
use std::{
    cell::{Cell, RefCell},
    io,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use wayland_server::{
    Client,
    backend::{ClientData, ClientId, DisconnectReason},
};

struct Disconnected {
    gone: Arc<AtomicBool>,
    owner: LocalProxy<ServerClient>,
}
impl ClientData for Disconnected {
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {
        if !self.gone.swap(true, Ordering::AcqRel) {
            // wayland-backend owns its map while notifying ClientData. Unlink
            // immediately; touch !Send globals on their original loop only.
            self.owner.post(|s| s.disconnected());
        }
    }
}
pub struct ServerClient {
    server: Rc<Server<ProtocolState>>,
    client: RefCell<Option<Client>>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    gone: Arc<AtomicBool>,
    pub association: Rc<RefCell<SurfaceAssociation>>,
    shell: RefCell<Option<Rc<XwaylandShell>>>,
    grab: RefCell<Option<XwaylandKeyboardGrab>>,
    stopping: Cell<bool>,
    on_lost: RefCell<Option<Box<dyn FnOnce(&'static str)>>>,
}
impl ServerClient {
    pub fn adopt(
        stream: UnixStream,
        server: Rc<Server<ProtocolState>>,
        ev: &EventLoop,
        manager: &Rc<WindowManager>,
        scale: f64,
        cursor_size: i32,
        cursor_theme: &str,
        bound: impl FnMut() + 'static,
        lost: impl FnOnce(&'static str) + 'static,
    ) -> io::Result<Rc<Self>> {
        let s = Rc::new(Self {
            server,
            client: Default::default(),
            endpoint: Default::default(),
            gone: Default::default(),
            association: Default::default(),
            shell: Default::default(),
            grab: Default::default(),
            stopping: false.into(),
            on_lost: RefCell::new(Some(Box::new(lost))),
        });
        let endpoint = LocalEndpoint::register(&s, ev);
        let client = s.server.insert_client_with_data(
            stream,
            Arc::new(Disconnected {
                gone: s.gone.clone(),
                owner: endpoint.proxy(),
            }),
            InputEvidenceScope::Ordinary,
        )?;
        *s.client.borrow_mut() = Some(client.clone());
        *s.endpoint.borrow_mut() = Some(endpoint);
        // Set coordinate systems before the child binds any Wayland object.
        s.server.set_client_scale(&client.id(), scale);
        let manager_copy = Rc::clone(manager);
        s.server.set_output_origin(
            &client.id(),
            Some(Rc::new(move || manager_copy.output_bounds().top_left())),
        );
        apply_cursor_scale(&s.server, &client, scale, cursor_size, cursor_theme);
        let shell = XwaylandShell::new(&s.server, &client, s.association.clone())?;
        *shell.bound.borrow_mut() = Some(Box::new(bound));
        *s.shell.borrow_mut() = Some(shell);
        *s.grab.borrow_mut() = Some(XwaylandKeyboardGrab::for_seat(
            &s.server,
            &client,
            manager.seat().as_ref(),
        )?);
        Ok(s)
    }
    pub fn client(&self) -> Option<Client> {
        (!self.gone.load(Ordering::Acquire))
            .then(|| self.client.borrow().clone())
            .flatten()
    }
    pub fn shell_bound(&self) -> bool {
        self.client().is_some() && self.shell.borrow().as_ref().is_some_and(|s| s.is_bound())
    }
    pub fn apply_scale(&self, scale: f64, size: i32, theme: &str) -> io::Result<()> {
        if let Some(c) = self.client() {
            apply_scale(&self.server, &c, scale, size, theme)?;
        }
        Ok(())
    }
    pub fn apply_cursor_scale(&self, scale: f64, size: i32, theme: &str) {
        if let Some(c) = self.client() {
            apply_cursor_scale(&self.server, &c, scale, size, theme);
        }
    }
    fn reset_settings(&self, client: &Client) {
        self.server.set_output_origin(&client.id(), None);
        self.server.set_client_scale(&client.id(), 1.);
        self.server.set_cursor_scale(&client.id(), 0.);
    }
    fn disconnected(&self) {
        let client = self.client.borrow_mut().take();
        if let Some(client) = client {
            self.reset_settings(&client);
        }
        if let Some(shell) = self.shell.borrow().as_ref() {
            shell.revoke_client();
        }
        if !self.stopping.get() {
            let lost = self.on_lost.borrow_mut().take();
            if let Some(lost) = lost {
                lost("Wayland connection lost");
            }
        }
    }
    pub fn stop(&self) {
        if self.stopping.replace(true) {
            return;
        }
        self.on_lost.borrow_mut().take();
        if let Some(client) = self.client.borrow_mut().take() {
            self.reset_settings(&client);
            if !self.gone.load(Ordering::Acquire) {
                self.server
                    .handle()
                    .backend_handle()
                    .kill_client(client.id(), DisconnectReason::ConnectionClosed);
            }
        }
        self.shell.borrow_mut().take();
        self.grab.borrow_mut().take();
        self.endpoint.borrow_mut().take();
    }
}
impl Drop for ServerClient {
    fn drop(&mut self) {
        self.stop();
    }
}
