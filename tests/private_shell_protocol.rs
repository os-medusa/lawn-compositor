// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source private shell wire behavior on actual no-DisplayManager fallback.
// Window creation is directly through the real WindowManager pending the
// separate XDG role/configure adapter.
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::scene::Scene,
    wayland::{
        privileged_client::PrivilegedClients,
        protocols::{
            ProtocolState, cutefish_shell::create_cutefish_shell_global,
            wl_compositor::create_compositor_global,
        },
        server::Server,
    },
    wm::{
        types::{ScreenEdge, WindowRole},
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::{
    os::unix::net::UnixStream,
    rc::Rc,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Proxy, QueueHandle, WEnum,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_compositor, wl_registry, wl_surface},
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
        wayland_scanner::generate_interfaces!("protocols/cutefish-shell-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/cutefish-shell-v1.xml");
}
use wire::{cutefish_shell_surface_v1 as ss, cutefish_shell_v1 as shell};
#[derive(Default)]
struct State {
    areas: Vec<(i32, i32, i32, i32)>,
}
impl wayland_client::Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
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
macro_rules! no_events {
    ($module:ident,$ty:ident) => {
        impl wayland_client::Dispatch<$module::$ty, ()> for State {
            fn event(
                _: &mut Self,
                _: &$module::$ty,
                _: $module::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    };
}
no_events!(wl_compositor, WlCompositor);
no_events!(wl_surface, WlSurface);
no_events!(shell, CutefishShellV1);
impl wayland_client::Dispatch<ss::CutefishShellSurfaceV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &ss::CutefishShellSurfaceV1,
        event: ss::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let ss::Event::WorkArea {
            x,
            y,
            width,
            height,
        } = event;
        s.areas.push((x, y, width, height));
    }
}
struct Fixture {
    _main: MainLoop,
    _scene: Scene,
    dispatcher: SurfaceDispatcher,
    server: Rc<Server<ProtocolState>>,
    manager: Rc<WindowManager>,
    seat: Rc<Seat>,
    privileged: PrivilegedClients<ProtocolState>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let manager = WindowManager::new(
            dispatcher.clone(),
            main.event_loop().clone(),
            Some(seat.clone()),
        );
        dispatcher
            .mutate(|t| manager.set_output_bounds(t, Rect::new(100, 50, 1000, 800)))
            .unwrap();
        let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
        let privileged = PrivilegedClients::new(&server);
        create_compositor_global(&server.handle());
        create_cutefish_shell_global(&server, &manager, &privileged).unwrap();
        Self {
            _main: main,
            _scene: scene,
            dispatcher,
            server,
            manager,
            seat,
            privileged,
        }
    }
    fn peer(&self, trusted: bool) -> UnixStream {
        let (s, c) = UnixStream::pair().unwrap();
        let client = if trusted {
            self.privileged.adopt_shell_connection(s).unwrap()
        } else {
            self.server.insert_client(s).unwrap()
        };
        assert_eq!(self.privileged.is_trusted(&client), trusted);
        assert!(!self.privileged.is_capture_connection(&client));
        c
    }
    fn recv<T>(&self, rx: &Receiver<T>) -> T {
        let until = Instant::now() + Duration::from_secs(4);
        loop {
            match rx.try_recv() {
                Ok(v) => return v,
                Err(mpsc::TryRecvError::Disconnected) => panic!("wire peer failed"),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            assert!(Instant::now() < until, "private shell wire deadline");
            self.server.dispatch(Duration::ZERO).unwrap();
            self.server.flush().unwrap();
            thread::yield_now();
        }
    }
}
#[test]
fn native_private_filter_refuses_ordinary_and_capture_clients_even_by_global_name() {
    let f = Fixture::new();
    let trusted = f.peer(true);
    let (tx, rx) = mpsc::channel();
    let (go, run) = mpsc::channel();
    let a = thread::spawn(move || {
        let conn = Connection::from_socket(trusted).unwrap();
        let (g, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let list = g.contents().clone_list();
        assert!(list.iter().any(|g| g.interface == "wl_compositor"));
        let global = list
            .iter()
            .find(|g| g.interface == "cutefish_shell_v1")
            .unwrap();
        tx.send(global.name).unwrap();
        run.recv().unwrap();
        q.roundtrip(&mut State::default()).unwrap();
        tx.send(0).unwrap();
    });
    let name = f.recv(&rx);
    for stream in [
        f.peer(false),
        f.privileged.create_capture_connection().unwrap(),
    ] {
        let (tx, rx) = mpsc::channel();
        let thread = thread::spawn(move || {
            let conn = Connection::from_socket(stream).unwrap();
            let (g, mut q) = registry_queue_init::<State>(&conn).unwrap();
            assert!(
                g.contents()
                    .clone_list()
                    .iter()
                    .all(|g| g.interface != "cutefish_shell_v1")
            );
            let _: shell::CutefishShellV1 = g.registry().bind(name, 1, &q.handle(), ());
            assert!(q.roundtrip(&mut State::default()).is_err());
            tx.send(conn.protocol_error().is_some()).unwrap();
        });
        assert!(f.recv(&rx));
        thread.join().unwrap();
    }
    go.send(()).unwrap();
    f.recv(&rx);
    a.join().unwrap();
}
#[test]
fn native_desktop_role_metadata_work_area_focus_and_binding_lifetime() {
    let f = Fixture::new();
    let peer = f.peer(true);
    let (tx, rx) = mpsc::channel();
    let (go, run) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (g, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let qh = q.handle();
        let mut state = State::default();
        let compositor: wl_compositor::WlCompositor = g.bind(&qh, 4..=4, ()).unwrap();
        let shell: shell::CutefishShellV1 = g.bind(&qh, 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&qh, ());
        let role = shell.get_shell_surface(&surface, &qh, ());
        role.set_role(ss::Role::Desktop);
        role.set_focus_policy(ss::FocusPolicy::NoFocus);
        let sync = |q: &mut wayland_client::EventQueue<State>, s: &mut State| {
            q.roundtrip(s).unwrap();
            tx.send(std::mem::take(&mut s.areas)).unwrap();
            run.recv().unwrap();
        };
        sync(&mut q, &mut state);
        role.activate();
        sync(&mut q, &mut state);
        role.set_focus_policy(ss::FocusPolicy::Normal);
        role.activate();
        sync(&mut q, &mut state);
        role.set_focus_policy(ss::FocusPolicy::NoFocus);
        sync(&mut q, &mut state);
        shell.destroy();
        sync(&mut q, &mut state);
        role.destroy();
        sync(&mut q, &mut state);
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(vec![]).unwrap();
    });
    assert_eq!(f.recv(&rx), vec![(0, 0, 1000, 800)]);
    let root = f
        .server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    let desktop = f
        .dispatcher
        .mutate(|t| {
            let metadata = f.manager.shell_metadata(root).unwrap();
            assert_eq!(metadata.role, WindowRole::Desktop);
            let desktop = f
                .manager
                .create_window(
                    t,
                    Some(root),
                    WindowInit {
                        requested_size: Size::new(1000, 800),
                        decorated: true,
                        ..Default::default()
                    },
                )
                .unwrap();
            let app = f
                .manager
                .create_window(
                    t,
                    None,
                    WindowInit {
                        requested_size: Size::new(300, 200),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_eq!(f.manager.windows()[0].id(), desktop.id());
            assert_eq!(desktop.bounds(), Rect::new(100, 50, 1000, 800));
            assert!(!desktop.is_decorated());
            app.activate(t);
            f.manager
                .set_exclusive_zone(t, 5, ScreenEdge::Bottom, 70, "", false);
            f.manager
                .set_exclusive_zone(t, 5, ScreenEdge::Bottom, 70, "", false);
            desktop
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), vec![(0, 0, 1000, 730)]);
    assert!(!desktop.is_active());
    go.send(()).unwrap();
    assert!(f.recv(&rx).is_empty());
    assert!(desktop.is_active());
    assert_eq!(f.seat.focused_surface(), Some(root));
    f.dispatcher
        .mutate(|t| {
            f.manager
                .set_output_bounds(t, Rect::new(200, 100, 900, 600))
        })
        .unwrap();
    assert_eq!(
        desktop.bounds().top_left(),
        Rect::new(200, 100, 900, 600).top_left()
    );
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), vec![(0, 0, 900, 530)]);
    assert!(!desktop.is_active());
    assert_ne!(f.seat.focused_surface(), Some(root));
    go.send(()).unwrap();
    assert!(f.recv(&rx).is_empty());
    assert_eq!(desktop.role(), WindowRole::Desktop);
    go.send(()).unwrap();
    assert!(f.recv(&rx).is_empty());
    assert_eq!(desktop.role(), WindowRole::Normal);
    assert!(desktop.is_decorated());
    assert!(desktop.is_resizable());
    assert!(f.manager.shell_metadata(root).is_none());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(desktop.is_retired());
    client.join().unwrap();
}
#[test]
fn native_private_shell_errors_and_unconfigured_duplicate_claim() {
    for case in 0..4 {
        let f = Fixture::new();
        let peer = f.peer(true);
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (g, mut q) = registry_queue_init::<State>(&conn).unwrap();
            let qh = q.handle();
            let mut state = State::default();
            let compositor: wl_compositor::WlCompositor = g.bind(&qh, 4..=4, ()).unwrap();
            let shell: shell::CutefishShellV1 = g.bind(&qh, 1..=1, ()).unwrap();
            let surface = compositor.create_surface(&qh, ());
            let role = shell.get_shell_surface(&surface, &qh, ());
            let expected = if case == 3 {
                shell.id().protocol_id()
            } else {
                role.id().protocol_id()
            };
            match case {
                0 => role
                    .send_request(ss::Request::SetRole {
                        role: WEnum::Unknown(7),
                    })
                    .unwrap(),
                1 => role
                    .send_request(ss::Request::SetFocusPolicy {
                        policy: WEnum::Unknown(7),
                    })
                    .unwrap(),
                2 => role.set_output("missing".into()),
                3 => {
                    let _duplicate = shell.get_shell_surface(&surface, &qh, ());
                }
                _ => unreachable!(),
            }
            assert!(q.roundtrip(&mut state).is_err());
            let error = conn.protocol_error().unwrap();
            tx.send((
                error.code,
                error.object_interface,
                error.object_id,
                expected,
            ))
            .unwrap();
        });
        let (code, iface, id, expected) = f.recv(&rx);
        assert_eq!(id, expected);
        let expected = match case {
            0 => (0, "cutefish_shell_surface_v1"),
            1 => (3, "cutefish_shell_surface_v1"),
            2 => (4, "cutefish_shell_surface_v1"),
            3 => (0, "cutefish_shell_v1"),
            _ => unreachable!(),
        };
        assert_eq!((code, iface.as_str()), expected);
        client.join().unwrap();
    }
}
#[test]
fn replacing_trusted_socket_revokes_old_client_and_destroys_its_metadata() {
    let f = Fixture::new();
    let peer = f.peer(true);
    let (tx, rx) = mpsc::channel();
    let (go, run) = mpsc::channel();
    let old = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (g, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let qh = q.handle();
        let mut state = State::default();
        let compositor: wl_compositor::WlCompositor = g.bind(&qh, 4..=4, ()).unwrap();
        let shell: shell::CutefishShellV1 = g.bind(&qh, 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&qh, ());
        let role = shell.get_shell_surface(&surface, &qh, ());
        role.set_role(ss::Role::Desktop);
        q.roundtrip(&mut state).unwrap();
        tx.send(true).unwrap();
        run.recv().unwrap();
        tx.send(q.roundtrip(&mut state).is_err()).unwrap();
    });
    assert!(f.recv(&rx));
    let old_id = f.privileged.shell_client().unwrap();
    let root = f
        .server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    assert!(f.manager.shell_metadata(root).is_some());
    let new = f.peer(true);
    let new_id = f.privileged.shell_client().unwrap();
    assert_ne!(new_id, old_id);
    go.send(()).unwrap();
    assert!(f.recv(&rx));
    old.join().unwrap();
    let (tx, rx) = mpsc::channel();
    let new = thread::spawn(move || {
        let conn = Connection::from_socket(new).unwrap();
        let (g, _q) = registry_queue_init::<State>(&conn).unwrap();
        tx.send(
            g.contents()
                .clone_list()
                .iter()
                .any(|g| g.interface == "cutefish_shell_v1"),
        )
        .unwrap();
    });
    assert!(f.recv(&rx));
    new.join().unwrap();
    assert!(f.manager.shell_metadata(root).is_none());
}

#[test]
fn capture_socketpair_gate_is_distinct_from_shell_and_ordinary_clients() {
    use lawn_compositor::wayland::privileged_client::PrivilegeGate;
    use wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New,
        protocol::wl_compositor as server_compositor,
    };
    struct Probe;
    impl GlobalDispatch<server_compositor::WlCompositor, PrivilegeGate> for Probe {
        fn can_view(client: Client, gate: &PrivilegeGate) -> bool {
            gate.is_capture_connection(&client)
        }
        fn bind(
            _: &mut Self,
            _: &DisplayHandle,
            client: &Client,
            r: New<server_compositor::WlCompositor>,
            gate: &PrivilegeGate,
            init: &mut DataInit<'_, Self>,
        ) {
            assert!(gate.is_capture_connection(client));
            assert!(!gate.is_trusted(client));
            init.init(r, ());
        }
    }
    impl Dispatch<server_compositor::WlCompositor, ()> for Probe {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &server_compositor::WlCompositor,
            _: server_compositor::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
            unreachable!()
        }
    }
    let server = Server::new(Probe).unwrap();
    let privileges = PrivilegedClients::new(&server);
    server
        .handle()
        .create_global::<Probe, server_compositor::WlCompositor, _>(1, privileges.gate());
    let (s, shell) = UnixStream::pair().unwrap();
    privileges.adopt_shell_connection(s).unwrap();
    let (s, ordinary) = UnixStream::pair().unwrap();
    server.insert_client(s).unwrap();
    let capture = privileges.create_capture_connection().unwrap();
    for (peer, visible) in [(shell, false), (ordinary, false), (capture, true)] {
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (g, mut q) = registry_queue_init::<State>(&conn).unwrap();
            let seen = g
                .contents()
                .clone_list()
                .iter()
                .any(|g| g.interface == "wl_compositor");
            if seen {
                let _: wl_compositor::WlCompositor = g.bind(&q.handle(), 1..=1, ()).unwrap();
                q.roundtrip(&mut State::default()).unwrap();
            }
            tx.send(seen).unwrap();
        });
        let until = Instant::now() + Duration::from_secs(4);
        loop {
            if let Ok(seen) = rx.try_recv() {
                assert_eq!(seen, visible);
                break;
            }
            assert!(Instant::now() < until, "capture gate deadline");
            server.dispatch(Duration::ZERO).unwrap();
            server.flush().unwrap();
            thread::yield_now();
        }
        client.join().unwrap();
    }
}

#[test]
fn trusted_desktop_selects_named_output_and_recovers_after_unplug() {
    use lawn_compositor::{
        backend::headless::headless_backend::HeadlessBackend,
        compositor::output::Output,
        display::{display_manager::DisplayManager, display_runtime::initialize_virtual},
        input::input_manager::InputManager,
    };
    use lawn_toolkit::base::geometry::Point;

    let f = Fixture::new();
    let event_loop = f._main.event_loop();
    let display = Rc::new(DisplayManager::default());
    let input = InputManager::new(f.seat.clone(), f.dispatcher.clone(), event_loop.clone());
    let backend = HeadlessBackend::new(f.dispatcher.clone(), event_loop, 2);
    let mut primary = Output::default();
    let extra = backend.create_outputs(&mut primary);
    let mut models = vec![primary];
    models.extend(extra);
    models[1].position = Point::new(1920, 0);
    f.dispatcher
        .mutate(|tree| {
            f.manager.set_display_manager(tree, Some(&display));
            assert!(initialize_virtual(
                &display,
                &mut models,
                "private-shell-display",
                &[],
                tree,
                &input
            ));
            f.manager
                .set_exclusive_zone(tree, 77, ScreenEdge::Top, 40, "Cutefish-2", false);
        })
        .unwrap();

    let peer = f.peer(true);
    let (tx, rx) = mpsc::channel();
    let (go, run) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (g, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let qh = q.handle();
        let mut state = State::default();
        let compositor: wl_compositor::WlCompositor = g.bind(&qh, 4..=4, ()).unwrap();
        let shell: shell::CutefishShellV1 = g.bind(&qh, 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&qh, ());
        let role = shell.get_shell_surface(&surface, &qh, ());
        role.set_output("Cutefish-2".to_string());
        role.set_role(ss::Role::Desktop);
        for _ in 0..3 {
            q.roundtrip(&mut state).unwrap();
            tx.send(std::mem::take(&mut state.areas)).unwrap();
            run.recv().unwrap();
        }
        role.destroy();
        shell.destroy();
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(vec![]).unwrap();
    });
    assert_eq!(f.recv(&rx), vec![(0, 40, 1920, 1040)]);
    let root = f
        .server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    let meta = f.manager.shell_metadata(root).unwrap();
    assert_eq!(meta.output_name, "Cutefish-2");
    assert_eq!(meta.position, Point::new(1920, 0));
    let mut restored = display.applied().unwrap();
    display.clear_applied(restored.topology_generation);
    go.send(()).unwrap();
    assert!(f.recv(&rx).is_empty());
    restored.revision += 1;
    assert!(display.install_applied(restored, None));
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), vec![(0, 40, 1920, 1040)]);
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
}
