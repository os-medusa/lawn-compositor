// Copyright 2026 The Cutefish Authors
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    input::{input_manager::InputManager, input_method_settings::InputMethodSettings, seat::Seat},
    scene::{node::Node, scene::Scene},
    wayland::{
        protocol_globals::register_core_globals,
        protocols::ProtocolState,
        restricted_globals::{RestrictedDependencies, RestrictedGlobals},
        security_delegate::ExecutableSecurityDelegate,
    },
    wm::window_manager::WindowManager,
};
use std::{
    io,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::wl_registry,
};
struct RegistryState;
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for RegistryState {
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
#[test]
fn source_restricted_registration_filters_real_registry_and_shuts_down_after_clients() {
    let main = MainLoop::new().unwrap();
    let directory = std::env::temp_dir().join(format!(
        "lawn-restricted-globals-{}",
        lawn_toolkit::base::uuid::Uuid::generate()
    ));
    std::fs::create_dir(&directory).unwrap();
    for allow in [false, true] {
        let scene = Scene::default();
        let compositor =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let server = ProtocolState::create_server(compositor.clone(), false).unwrap();
        let seat = Seat::new();
        let manager = WindowManager::new(
            compositor.clone(),
            main.event_loop().clone(),
            Some(seat.clone()),
        );
        let input = InputManager::new(seat.clone(), compositor, main.event_loop().clone());
        let _core = register_core_globals(&server, &seat, &input, &manager).unwrap();
        let popup = scene
            .root()
            .add_child(Node::new("input-method-popup"))
            .ok()
            .unwrap();
        let allowed = if allow {
            vec![std::env::current_exe().unwrap()]
        } else {
            vec![]
        };
        let security = Arc::new(ExecutableSecurityDelegate::new(
            &allowed,
            &[],
            &[],
            false,
            &[],
            &allowed,
        ));
        let settings = Rc::new(InputMethodSettings::new(
            Some(directory.join("compositor.conf")),
            vec![directory.clone()],
        ));
        let globals = RestrictedGlobals::register(RestrictedDependencies {
            server: &server,
            seat: &seat,
            manager: &manager,
            security,
            input_method_popup_layer: popup,
            placement_area: None,
            input_method_settings: settings,
            launch_input_method: false,
            input_method_override: String::new(),
        })
        .unwrap();
        assert!(!globals.input_method.launcher().is_running());
        let (tx, rx) = mpsc::channel();
        let mut clients = Vec::new();
        let mut permits = Vec::new();
        for trusted in [false, true] {
            let (accepted, peer) = UnixStream::pair().unwrap();
            if trusted {
                globals.privileged.adopt_shell_connection(accepted).unwrap();
            } else {
                server.insert_client(accepted).unwrap();
            }
            let (permit, go) = mpsc::channel();
            permits.push(permit);
            let tx = tx.clone();
            clients.push(thread::spawn(move || {
                let conn = Connection::from_socket(peer).unwrap();
                let (globals, _q) = registry_queue_init::<RegistryState>(&conn).unwrap();
                let named = |name: &str| {
                    globals
                        .contents()
                        .clone_list()
                        .iter()
                        .any(|global| global.interface == name)
                };
                let clipboard =
                    named("ext_data_control_manager_v1") && named("zwlr_data_control_manager_v1");
                assert_eq!(
                    named("ext_data_control_manager_v1"),
                    named("zwlr_data_control_manager_v1")
                );
                assert!(named("zwp_text_input_manager_v3"));
                assert!(named("zwp_text_input_manager_v1"));
                assert!(!named("zwp_input_method_manager_v2"));
                assert!(!named("ext_image_copy_capture_manager_v1"));
                tx.send((
                    trusted,
                    clipboard,
                    named("zwp_virtual_keyboard_manager_v1"),
                    named("cutefish_window_placement_v1"),
                    named("cutefish_shell_v1"),
                ))
                .unwrap();
                go.recv().unwrap();
            }));
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        let pump = || {
            server.dispatch(Duration::ZERO).unwrap();
            server.flush().unwrap();
            thread::yield_now();
        };
        let mut found = Vec::new();
        while found.len() < 2 {
            assert!(Instant::now() < deadline);
            pump();
            found.extend(rx.try_iter());
        }
        found.sort();
        assert_eq!(
            found,
            [
                (false, allow, allow, allow, false),
                (true, true, allow, allow, true)
            ]
        );
        assert_eq!(
            globals.shutdown().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        for permit in permits {
            permit.send(()).unwrap();
        }
        for client in clients {
            client.join().unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while server.tracked_client_count() != 0 {
            assert!(Instant::now() < deadline);
            pump();
        }
        globals.shutdown().unwrap();
        globals.shutdown().unwrap();
        assert!(globals.privileged.shell_client().is_none());
        let (s, _peer) = UnixStream::pair().unwrap();
        assert!(globals.privileged.adopt_shell_connection(s).is_err());
        server.shutdown().unwrap();
    }
    std::fs::remove_dir_all(directory).unwrap();
}
