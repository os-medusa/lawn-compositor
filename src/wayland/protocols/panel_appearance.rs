// SPDX-License-Identifier: BSD-3-Clause
//! Read-only appearance for the exact supervised Panel connection. Complete
//! replacement snapshots make output teardown and lock transitions atomic.
use super::ProtocolState;
use crate::{
    core::wallpaper_runtime::WallpaperRuntime,
    session::session_controller::SessionController,
    shell::menubar::panel_appearance::PanelAppearance,
    wayland::{
        privileged_client::{PrivilegeGate, ShellComponent},
        server::Server,
    },
};
use lawn_toolkit::base::signal::Subscription;
use std::{
    cell::RefCell,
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
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/cutefish-panel-appearance-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/cutefish-panel-appearance-v1.xml");
}
use protocol::cutefish_panel_appearance_v1 as panel;
type ResourceType = panel::CutefishPanelAppearanceV1;
#[derive(Clone)]
pub struct GlobalData {
    gate: PrivilegeGate,
}
pub struct PanelAppearanceRuntime {
    server: Weak<Server<ProtocolState>>,
    wallpaper: Weak<WallpaperRuntime>,
    session: Weak<SessionController>,
    gate: PrivilegeGate,
    global: RefCell<Option<GlobalId>>,
    changes: RefCell<Option<Subscription>>,
    resources: RefCell<Vec<WlWeak<ResourceType>>>,
}
fn flags(state: PanelAppearance) -> panel::Flag {
    let mut bits = panel::Flag::empty();
    for (enabled, flag) in [
        (state.look.light_contents, panel::Flag::LightContents),
        (state.look.maximized, panel::Flag::Maximized),
        (state.fullscreen, panel::Flag::Fullscreen),
        (state.blur_allowed, panel::Flag::BlurAllowed),
        (state.wallpaper_valid, panel::Flag::WallpaperValid),
        (state.look.gradient.is_some(), panel::Flag::HasGradient),
    ] {
        if enabled {
            bits.insert(flag);
        }
    }
    bits
}
impl PanelAppearanceRuntime {
    pub fn register(
        server: &Rc<Server<ProtocolState>>,
        wallpaper: &Rc<WallpaperRuntime>,
        session: &Rc<SessionController>,
        gate: PrivilegeGate,
    ) -> io::Result<Rc<Self>> {
        let runtime = Rc::new(Self {
            server: Rc::downgrade(server),
            wallpaper: Rc::downgrade(wallpaper),
            session: Rc::downgrade(session),
            gate: gate.clone(),
            global: RefCell::default(),
            changes: RefCell::default(),
            resources: RefCell::default(),
        });
        server.with_state_mut(|state| {
            if state.panel_appearance.upgrade().is_some() {
                return Err(io::ErrorKind::AlreadyExists);
            }
            state.panel_appearance = Rc::downgrade(&runtime);
            Ok(())
        })??;
        runtime.global.replace(Some(
            server
                .handle()
                .create_global::<ProtocolState, ResourceType, _>(1, GlobalData { gate }),
        ));
        let weak = Rc::downgrade(&runtime);
        runtime
            .changes
            .replace(Some(wallpaper.panel_appearance_changed.connect(
                move |_| {
                    if let Some(runtime) = weak.upgrade() {
                        runtime.publish();
                    }
                },
            )));
        Ok(runtime)
    }
    fn allowed(&self, resource: &ResourceType) -> bool {
        self.global.borrow().is_some()
            && resource.client().is_some_and(|client| {
                self.gate
                    .is_supervised_shell(&client, ShellComponent::Panel)
            })
    }
    fn snapshot(&self, resource: &ResourceType) {
        if !self.allowed(resource) {
            return;
        }
        let Some(wallpaper) = self.wallpaper.upgrade() else {
            return;
        };
        let (revision, states) = wallpaper.panel_appearance_snapshot();
        if self
            .session
            .upgrade()
            .is_some_and(|s| s.allows_supervised_shell())
        {
            for (name, state) in states {
                resource.state(
                    name,
                    flags(state),
                    state.look.fill.argb(),
                    state.look.gradient.map_or(0, |color| color.argb()),
                );
            }
        }
        resource.done((revision >> 32) as u32, revision as u32);
        if let Some((server, client)) = self.server.upgrade().zip(resource.client()) {
            let _ = server.flush_client(&client.id());
        }
    }
    fn publish(&self) {
        let resources: Vec<_> = self
            .resources
            .borrow()
            .iter()
            .filter_map(|w| w.upgrade().ok())
            .filter(|r| self.allowed(r))
            .collect();
        self.resources
            .replace(resources.iter().map(Resource::downgrade).collect());
        for resource in resources {
            self.snapshot(&resource);
        }
    }
    pub fn shutdown(&self) {
        self.changes.borrow_mut().take();
        self.resources.borrow_mut().clear();
        if let Some((server, global)) = self.server.upgrade().zip(self.global.borrow_mut().take()) {
            server.handle().remove_global::<ProtocolState>(global);
        }
    }
}
impl Drop for PanelAppearanceRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}
impl GlobalDispatch<ResourceType, GlobalData> for ProtocolState {
    fn can_view(client: Client, data: &GlobalData) -> bool {
        data.gate
            .is_supervised_shell(&client, ShellComponent::Panel)
    }
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        resource: New<ResourceType>,
        data: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        let resource = init.init(resource, ());
        if !data.gate.is_supervised_shell(client, ShellComponent::Panel) {
            resource.post_error(0u32, "Panel appearance capability revoked");
            return;
        }
        if let Some(runtime) = state.panel_appearance.upgrade() {
            runtime.resources.borrow_mut().push(resource.downgrade());
            runtime.snapshot(&resource);
        }
    }
}
impl Dispatch<ResourceType, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ResourceType,
        _: panel::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &ResourceType, _: &()) {
        if let Some(runtime) = state.panel_appearance.upgrade() {
            runtime
                .resources
                .borrow_mut()
                .retain(|r| r.id() != resource.id());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        backend::headless::headless_backend::HeadlessBackend,
        compositor::{fence_watch::SurfaceDispatcher, output::Output},
        core::{main_loop::MainLoop, wallpaper_runtime::WallpaperDependencies},
        decoration::decoration_theme::Theme,
        display::{display_manager::DisplayManager, display_runtime::initialize_virtual},
        input::{input_manager::InputManager, seat::Seat},
        scene::scene::Scene,
        session::session_state::SessionState,
        wayland::privileged_client::PrivilegedClients,
        wm::window_manager::WindowManager,
    };
    use lawn_toolkit::base::{
        geometry::{Rect, Size},
        uuid::Uuid,
    };
    use std::{
        fs,
        os::unix::net::UnixStream,
        path::PathBuf,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };
    use wayland_client::{
        Connection, Dispatch as ClientDispatch, QueueHandle,
        globals::{GlobalListContents, registry_queue_init},
        protocol::wl_registry,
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
        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/cutefish-panel-appearance-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/cutefish-panel-appearance-v1.xml");
    }
    use wire::cutefish_panel_appearance_v1 as client_panel;
    #[derive(Default)]
    struct ClientState {
        pending: Vec<String>,
        last: Vec<String>,
        revision: u64,
    }
    impl ClientDispatch<wl_registry::WlRegistry, GlobalListContents> for ClientState {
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
    impl ClientDispatch<client_panel::CutefishPanelAppearanceV1, ()> for ClientState {
        fn event(
            state: &mut Self,
            _: &client_panel::CutefishPanelAppearanceV1,
            event: client_panel::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                client_panel::Event::State { output, .. } => state.pending.push(output),
                client_panel::Event::Done {
                    revision_hi,
                    revision_lo,
                } => {
                    state.revision = (u64::from(revision_hi) << 32) | u64::from(revision_lo);
                    state.last = std::mem::take(&mut state.pending);
                }
            }
        }
    }
    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn drive<T>(server: &Server<ProtocolState>, rx: &mpsc::Receiver<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match rx.try_recv() {
                Ok(value) => return value,
                Err(mpsc::TryRecvError::Disconnected) => panic!("fixture client ended"),
                _ => {}
            }
            server.dispatch(Duration::from_millis(1)).unwrap();
            server.flush().unwrap();
            assert!(Instant::now() < deadline);
        }
    }
    #[test]
    fn ordinary_and_dock_cannot_bind_panel_snapshot_clears_on_sleep() {
        let tmp =
            Temp(std::env::temp_dir().join(format!("lawn-panel-appearance-{}", Uuid::generate())));
        fs::create_dir(&tmp.0).unwrap();
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        scene.set_size(Size::new(1920, 1080));
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let windows =
            WindowManager::new(tree.clone(), main.event_loop().clone(), Some(seat.clone()));
        let input = InputManager::new(seat, tree.clone(), main.event_loop().clone());
        let display = Rc::new(DisplayManager::default());
        let session = SessionController::new(None, None, SessionState::Active);
        let theme = Rc::new(Theme::default());
        tree.mutate(|t| windows.set_display_manager(t, Some(&display)))
            .unwrap();
        let wallpaper = WallpaperRuntime::attach(WallpaperDependencies {
            event_loop: main.event_loop(),
            compositor: tree.clone(),
            windows: windows.clone(),
            display: display.clone(),
            session: session.clone(),
            theme: theme.clone(),
            appearance_bus: None,
            cache_directory: tmp.0.join("cache"),
            services_settings: tmp.0.join("services.conf"),
            shell_settings: tmp.0.join("shell.conf"),
            managed_root: tmp.0.join("heic"),
            location_settings: tmp.0.join("wallpaper.conf"),
        })
        .unwrap();
        let backend = HeadlessBackend::new(tree.clone(), main.event_loop(), 1);
        let mut primary = Output::default();
        let extra = backend.create_outputs(&mut primary);
        let mut outputs = vec![primary];
        outputs.extend(extra);
        tree.mutate(|t| {
            windows.set_output_bounds(t, Rect::new(0, 0, 1920, 1080));
            assert!(initialize_virtual(
                &display,
                &mut outputs,
                "appearance-fixture",
                &[],
                t,
                &input
            ));
        })
        .unwrap();
        assert!(!wallpaper.panel_appearance_snapshot().1.is_empty());
        let server = ProtocolState::create_server(tree, false).unwrap();
        let privileges = PrivilegedClients::new(&server);
        let runtime =
            PanelAppearanceRuntime::register(&server, &wallpaper, &session, privileges.gate())
                .unwrap();
        let (server_peer, ordinary) = UnixStream::pair().unwrap();
        server.insert_client(server_peer).unwrap();
        let (dock, dock_lease) = privileges
            .supervised_shell_connections()
            .create(ShellComponent::Dock)
            .unwrap();
        dock_lease.activate(std::process::id()).unwrap();
        for peer in [ordinary, dock] {
            let (tx, rx) = mpsc::channel();
            let child = thread::spawn(move || {
                let conn = Connection::from_socket(peer).unwrap();
                let (globals, q) = registry_queue_init::<ClientState>(&conn).unwrap();
                tx.send(
                    globals
                        .bind::<client_panel::CutefishPanelAppearanceV1, _, _>(
                            &q.handle(),
                            1..=1,
                            (),
                        )
                        .is_err(),
                )
                .unwrap();
            });
            assert!(drive(&server, &rx));
            child.join().unwrap();
        }
        let (peer, lease) = privileges
            .supervised_shell_connections()
            .create(ShellComponent::Panel)
            .unwrap();
        lease.activate(std::process::id()).unwrap();
        let (tx, rx) = mpsc::channel();
        let (resume, step) = mpsc::channel();
        let child = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let _client: client_panel::CutefishPanelAppearanceV1 =
                globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let mut state = ClientState::default();
            q.roundtrip(&mut state).unwrap();
            tx.send((state.revision, !state.last.is_empty())).unwrap();
            step.recv_timeout(Duration::from_secs(5)).unwrap();
            q.roundtrip(&mut state).unwrap();
            tx.send((state.revision, !state.last.is_empty())).unwrap();
        });
        let (rev, shown) = drive(&server, &rx);
        assert!(shown);
        session.set_sleeping(true);
        resume.send(()).unwrap();
        let (new_rev, shown) = drive(&server, &rx);
        assert!(new_rev > rev && !shown);
        child.join().unwrap();
        runtime.shutdown();
        drop(lease);
        drop(dock_lease);
    }
}
