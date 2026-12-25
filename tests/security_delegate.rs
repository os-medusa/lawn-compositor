// Copyright 2026 The Cutefish Authors
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    wayland::{
        protocols::ProtocolState,
        security_delegate::{ExecutableSecurityDelegate, SecurityDelegate},
    },
};
use std::{
    os::unix::{fs::symlink, net::UnixStream},
    path::PathBuf,
};

#[test]
fn source_security_uses_native_client_credentials_and_canonical_executable_groups() {
    let main = MainLoop::new().unwrap();
    let compositor = SurfaceDispatcher::new(main.event_loop().clone());
    let server = ProtocolState::create_server(compositor, false).unwrap();
    let (accepted, _peer) = UnixStream::pair().unwrap();
    let client = server.insert_client(accepted).unwrap();
    let executable = std::env::current_exe().unwrap();
    let dir = std::env::temp_dir().join(format!(
        "lawn-security-{}",
        lawn_toolkit::base::uuid::Uuid::generate()
    ));
    std::fs::create_dir(&dir).unwrap();
    let alias = dir.join("clipboard-client");
    symlink(&executable, &alias).unwrap();
    let missing = dir.join("missing");
    let pid = i64::from(std::process::id());
    let policy = ExecutableSecurityDelegate::new(
        &[alias.clone(), missing.clone()],
        &[executable.clone()],
        &[executable.clone()],
        true,
        &[missing.clone()],
        &[executable.clone()],
    );
    // Canonicalization happens at construction, not on each registry bind.
    std::fs::remove_file(&alias).unwrap();
    assert!(policy.can_manage_clipboard(&client));
    assert!(policy.can_capture_outputs(&client));
    assert!(!policy.can_control_computer(&client));
    assert!(policy.shows_system_dialogs(pid));
    assert!(policy.can_place_windows(&client));
    assert!(policy.can_send_keys(&client));
    assert!(policy.binds_command_key(pid));
    for invalid in [0, -1, i64::MAX, pid + (1i64 << 32)] {
        assert!(!policy.shows_system_dialogs(invalid));
        assert!(!policy.binds_command_key(invalid));
    }
    let denied = ExecutableSecurityDelegate::new(
        &[missing.clone()],
        &[executable.clone()],
        &[],
        false,
        &[executable],
        &[PathBuf::new()],
    );
    assert!(!denied.can_manage_clipboard(&client));
    assert!(!denied.can_capture_outputs(&client));
    assert!(!denied.can_control_computer(&client));
    assert!(!denied.can_place_windows(&client));
    assert!(!denied.can_send_keys(&client));
    assert!(!denied.binds_command_key(pid));
    std::fs::remove_dir(&dir).unwrap();
}

#[test]
fn source_window_placement_registry_uses_executable_policy_not_shell_trust() {
    use lawn_compositor::{
        input::seat::Seat,
        wayland::{
            privileged_client::PrivilegedClients,
            protocols::window_placement::create_window_placement_global,
        },
        wm::window_manager::WindowManager,
    };
    use std::{
        sync::{Arc, mpsc},
        thread,
        time::{Duration, Instant},
    };
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        globals::{GlobalListContents, registry_queue_init},
        protocol::wl_registry,
    };
    struct ClientState;
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for ClientState {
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
    let main = MainLoop::new().unwrap();
    for allow in [false, true] {
        let compositor = SurfaceDispatcher::new(main.event_loop().clone());
        let server = ProtocolState::create_server(compositor.clone(), false).unwrap();
        let manager = WindowManager::new(compositor, main.event_loop().clone(), Some(Seat::new()));
        let trusted = PrivilegedClients::new(&server);
        let executables = if allow {
            vec![std::env::current_exe().unwrap()]
        } else {
            vec![]
        };
        let policy = Arc::new(ExecutableSecurityDelegate::new(
            &[],
            &[],
            &[],
            false,
            &[],
            &executables,
        ));
        create_window_placement_global(
            &server,
            &manager,
            Arc::new(move |client| policy.can_place_windows(client)),
        )
        .unwrap();
        let (tx, rx) = mpsc::channel();
        let mut clients = Vec::new();
        for is_trusted in [false, true] {
            let (accepted, peer) = UnixStream::pair().unwrap();
            if is_trusted {
                trusted.adopt_shell_connection(accepted).unwrap();
            } else {
                server.insert_client(accepted).unwrap();
            }
            let tx = tx.clone();
            clients.push(thread::spawn(move || {
                let conn = Connection::from_socket(peer).unwrap();
                let (globals, _q) = registry_queue_init::<ClientState>(&conn).unwrap();
                tx.send((
                    is_trusted,
                    globals
                        .contents()
                        .clone_list()
                        .iter()
                        .any(|g| g.interface == "cutefish_window_placement_v1"),
                ))
                .unwrap();
            }));
        }
        let until = Instant::now() + Duration::from_secs(3);
        let mut received = Vec::new();
        while received.len() < 2 {
            server.dispatch(Duration::ZERO).unwrap();
            server.flush().unwrap();
            received.extend(rx.try_iter());
            assert!(Instant::now() < until);
            thread::yield_now();
        }
        received.sort();
        assert_eq!(received, [(false, allow), (true, allow)]);
        for client in clients {
            client.join().unwrap();
        }
    }
}
