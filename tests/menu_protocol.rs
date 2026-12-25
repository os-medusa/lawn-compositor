// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Native socketpair tests adapted from source gtk_shell_protocol_test.cpp
// plus the original application-menu source and menu fallback semantics.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher, menu_model::GtkMenuAddress, surface::MenuAddress,
    },
    core::main_loop::MainLoop,
    wayland::{
        protocols::{
            ProtocolState, application_menu::create_application_menu_global,
            gtk_shell::create_gtk_shell_global, wl_compositor::create_compositor_global,
        },
        server::Server,
    },
};
use std::{
    os::unix::net::UnixStream,
    rc::Rc,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_compositor, wl_registry, wl_surface},
};
macro_rules! wire {
    ($m:ident,$xml:literal) => {
        mod $m {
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
                wayland_scanner::generate_interfaces!($xml);
            }
            use self::__interfaces::*;
            wayland_scanner::generate_client_code!($xml);
        }
    };
}
wire!(gtk, "protocols/gtk-shell-wire.xml");
wire!(app, "protocols/appmenu.xml");
use app::{org_kde_kwin_appmenu as appmenu, org_kde_kwin_appmenu_manager as appmanager};
use gtk::{gtk_shell1, gtk_surface1};
#[derive(Default)]
struct State {
    capabilities: Vec<u32>,
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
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
    ($m:ident,$t:ident) => {
        impl Dispatch<$m::$t, ()> for State {
            fn event(
                _: &mut Self,
                _: &$m::$t,
                _: $m::Event,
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
no_events!(gtk_surface1, GtkSurface1);
no_events!(appmanager, OrgKdeKwinAppmenuManager);
no_events!(appmenu, OrgKdeKwinAppmenu);
impl Dispatch<gtk_shell1::GtkShell1, ()> for State {
    fn event(
        s: &mut Self,
        _: &gtk_shell1::GtkShell1,
        event: gtk_shell1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let gtk_shell1::Event::Capabilities { capabilities } = event;
        s.capabilities.push(capabilities);
    }
}
struct Fixture {
    _main: MainLoop,
    server: Rc<Server<ProtocolState>>,
    dispatcher: SurfaceDispatcher,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
        let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
        create_compositor_global(&server.handle());
        create_gtk_shell_global(&server.handle());
        create_application_menu_global(&server.handle());
        Self {
            _main: main,
            server,
            dispatcher,
        }
    }
    fn peer(&self) -> UnixStream {
        let (s, c) = UnixStream::pair().unwrap();
        self.server.insert_client(s).unwrap();
        c
    }
    fn recv<T>(&self, rx: &Receiver<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match rx.try_recv() {
                Ok(v) => return v,
                Err(mpsc::TryRecvError::Disconnected) => panic!("client failed"),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            assert!(Instant::now() < deadline, "native menu wire deadline");
            self.server.dispatch(Duration::ZERO).unwrap();
            self.server.flush().unwrap();
            thread::yield_now();
        }
    }
    fn gtk(&self) -> GtkMenuAddress {
        let ids = self
            .server
            .with_state(|s| s.surface_resources.surfaces())
            .unwrap();
        assert_eq!(ids.len(), 1);
        self.dispatcher
            .read(|t| t.surface(ids[0]).unwrap().gtk_menu_address().clone())
    }
    fn kde(&self) -> MenuAddress {
        let ids = self
            .server
            .with_state(|s| s.surface_resources.surfaces())
            .unwrap();
        assert_eq!(ids.len(), 1);
        self.dispatcher
            .read(|t| t.surface(ids[0]).unwrap().menu_address().clone())
    }
    fn drain(&self) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.server.tracked_client_count() != 0 {
            assert!(Instant::now() < deadline);
            self.server.dispatch(Duration::ZERO).unwrap();
            self.server.flush().unwrap();
            thread::yield_now();
        }
    }
}
#[test]
fn native_gtk_v1_capability_valid_paths_and_inert_surface_lifetime() {
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let con = Connection::from_socket(peer).unwrap();
        let (g, mut q) = registry_queue_init::<State>(&con).unwrap();
        let qh = q.handle();
        let mut state = State::default();
        let co: wl_compositor::WlCompositor = g.bind(&qh, 4..=4, ()).unwrap();
        let shell: gtk_shell1::GtkShell1 = g.bind(&qh, 1..=1, ()).unwrap();
        assert_eq!(shell.version(), 1);
        assert_eq!(
            g.contents()
                .clone_list()
                .iter()
                .find(|g| g.interface == "gtk_shell1")
                .unwrap()
                .version,
            1
        );
        let root = co.create_surface(&qh, ());
        let gtk = shell.get_gtk_surface(&root, &qh, ());
        gtk.set_dbus_properties(
            Some("org.example.Editor".into()),
            Some("/org/example/Editor/menus/appmenu".into()),
            Some("/org/example/Editor/menus/menubar".into()),
            Some("/org/example/Editor/window/1".into()),
            Some("/org/example/Editor".into()),
            Some(":1.42".into()),
        );
        q.roundtrip(&mut state).unwrap();
        assert_eq!(state.capabilities, [3]);
        tx.send(()).unwrap();
        permit.recv().unwrap();
        gtk.set_dbus_properties(
            None,
            None,
            Some("/org/example/menus/menu bar".into()),
            Some("/valid".into()),
            Some("invalid".into()),
            Some("org.example.Editor".into()),
        );
        gtk.set_modal();
        gtk.unset_modal();
        gtk.present(1);
        shell.set_startup_id(None);
        shell.system_bell(Some(&gtk));
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        root.destroy();
        q.roundtrip(&mut state).unwrap();
        gtk.set_dbus_properties(
            None,
            None,
            Some("/menu".into()),
            None,
            None,
            Some(":1.5".into()),
        );
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let address = f.gtk();
    assert_eq!(
        address,
        GtkMenuAddress {
            bus_name: ":1.42".into(),
            app_menu_path: "/org/example/Editor/menus/appmenu".into(),
            menubar_path: "/org/example/Editor/menus/menubar".into(),
            window_path: "/org/example/Editor/window/1".into(),
            application_path: "/org/example/Editor".into()
        }
    );
    assert!(address.has_menus());
    go.send(()).unwrap();
    f.recv(&rx);
    let address = f.gtk();
    assert!(!address.has_menus());
    assert!(
        address.bus_name.is_empty()
            && address.menubar_path.is_empty()
            && address.application_path.is_empty()
    );
    assert_eq!(address.window_path, "/valid");
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(
        f.server
            .with_state(|s| s.surface_resources.surfaces().is_empty())
            .unwrap()
    );
    client.join().unwrap();
    f.drain();
}
#[test]
fn native_kde_appmenu_v2_latest_complete_source_fallback_release_and_root_lifetime() {
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let con = Connection::from_socket(peer).unwrap();
        let (g, mut q) = registry_queue_init::<State>(&con).unwrap();
        let qh = q.handle();
        let mut state = State::default();
        let co: wl_compositor::WlCompositor = g.bind(&qh, 4..=4, ()).unwrap();
        let mgr: appmanager::OrgKdeKwinAppmenuManager = g.bind(&qh, 2..=2, ()).unwrap();
        let root = co.create_surface(&qh, ());
        let first = mgr.create(&root, &qh, ());
        first.set_address("org.example.First".into(), "/First".into());
        let second = mgr.create(&root, &qh, ());
        let sync = |q: &mut wayland_client::EventQueue<State>, state: &mut State| {
            q.roundtrip(state).unwrap();
            tx.send(()).unwrap();
            permit.recv().unwrap();
        };
        sync(&mut q, &mut state);
        second.set_address(":1.42".into(), "/Second".into());
        sync(&mut q, &mut state);
        first.set_address("org.example.Updated".into(), "/Updated".into());
        sync(&mut q, &mut state);
        second.set_address("not a bus".into(), "/Invalid".into());
        sync(&mut q, &mut state);
        second.set_address("org.example.Second".into(), "/Second".into());
        mgr.release();
        sync(&mut q, &mut state);
        second.release();
        sync(&mut q, &mut state);
        first.release();
        sync(&mut q, &mut state);
        let mgr: appmanager::OrgKdeKwinAppmenuManager = g.bind(&qh, 1..=1, ()).unwrap();
        let last = mgr.create(&root, &qh, ());
        assert_eq!(mgr.version(), 1);
        last.set_address("org.example.Last".into(), "/".into());
        sync(&mut q, &mut state);
        root.destroy();
        q.roundtrip(&mut state).unwrap();
        last.set_address("org.example.Ignored".into(), "/Ignored".into());
        last.release();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
    });
    for (service, path) in [
        ("org.example.First", "/First"),
        (":1.42", "/Second"),
        (":1.42", "/Second"),
        ("org.example.Updated", "/Updated"),
        ("org.example.Second", "/Second"),
        ("org.example.Updated", "/Updated"),
        ("", ""),
        ("org.example.Last", "/"),
    ] {
        f.recv(&rx);
        assert_eq!(
            f.kde(),
            MenuAddress {
                service: service.into(),
                path: path.into()
            }
        );
        go.send(()).unwrap();
    }
    f.recv(&rx);
    assert!(
        f.server
            .with_state(|s| s.surface_resources.surfaces().is_empty())
            .unwrap()
    );
    client.join().unwrap();
    f.drain();
}
