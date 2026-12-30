// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Based on original tests/wayland_server_test.cpp and client_tracker_test.cpp.
use lawn_compositor::{
    core::{client_work::ClientWorkScope, main_loop::MainLoop},
    wayland::{client_tracker::ClientTracker, server::Server},
};
use lawn_toolkit::base::geometry::Point;
use std::{
    cell::Cell,
    fs,
    os::unix::net::UnixStream,
    path::PathBuf,
    rc::{Rc, Weak},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_output, wl_registry},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientData, ClientId, DisconnectReason},
    protocol::wl_output::WlOutput,
};
static DIR: AtomicU64 = AtomicU64::new(0);
struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "lawn-wayland-{}-{}",
            std::process::id(),
            DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[derive(Default)]
struct WireState {
    outputs: u32,
}
impl wayland_client::Dispatch<wl_registry::WlRegistry, GlobalListContents> for WireState {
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
impl wayland_client::Dispatch<wl_output::WlOutput, ()> for WireState {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_output::Event::Name { .. }) {
            state.outputs += 1;
        }
    }
}
fn until(mut condition: impl FnMut() -> bool, mut pump: impl FnMut()) {
    let until = Instant::now() + Duration::from_secs(3);
    while !condition() {
        assert!(Instant::now() < until, "wayland roundtrip deadline");
        pump();
        thread::yield_now();
    }
}
fn empty_registry(
    socket: UnixStream,
) -> (
    thread::JoinHandle<()>,
    mpsc::Receiver<usize>,
    mpsc::Sender<()>,
) {
    let (ready, read) = mpsc::channel();
    let (close, stop) = mpsc::channel();
    let thread = thread::spawn(move || {
        let conn = Connection::from_socket(socket).unwrap();
        let (globals, _queue) = registry_queue_init::<WireState>(&conn).unwrap();
        ready.send(globals.contents().clone_list().len()).unwrap();
        let _ = stop.recv();
    });
    (thread, read, close)
}
#[test]
#[ignore = "requires filesystem UNIX socket bind, unavailable in restricted cloud"]
fn original_socket_auto_explicit_conflict_and_weak_display_reference() {
    let dir = TempDir::new();
    let first = Server::new(()).unwrap();
    let second = Server::new(()).unwrap();
    assert!(first.socket_name().is_empty());
    first.add_socket_in(&dir.0, "").unwrap();
    assert_eq!(first.socket_name(), "wayland-0");
    second.add_socket_in(&dir.0, "").unwrap();
    assert_eq!(second.socket_name(), "wayland-1");
    assert!(second.add_socket_in(&dir.0, "wayland-0").is_err());
    first.add_socket_in(&dir.0, "lawn-test-0").unwrap();
    assert_eq!(first.socket_name(), "lawn-test-0");
    assert!(dir.0.join("wayland-0").exists());
    let display = first.display();
    assert!(Rc::ptr_eq(&display.server().unwrap(), &first));
    assert!(display.handle().is_some());
    first.dispatch(Duration::ZERO).unwrap();
    first.flush().unwrap();
    drop(first);
    assert!(!dir.0.join("lawn-test-0").exists());
    assert!(!dir.0.join("wayland-0").exists());
    assert!(display.server().is_none() && display.handle().is_none());
}
#[test]
fn original_native_loop_accepts_empty_registry_and_unregisters_disconnect() {
    let main = MainLoop::new().unwrap();
    let dir = TempDir::new();
    let server = Server::new(()).unwrap();
    server.start_on(main.event_loop()).unwrap();
    server.start_on(main.event_loop()).unwrap();
    assert!(server.add_socket_in(&dir.0, "late").is_err());
    let (accepted, socket) = UnixStream::pair().unwrap();
    server.insert_client(accepted).unwrap();
    let (peer, ready, close) = empty_registry(socket);
    let result = Cell::new(None);
    until(
        || {
            if let Ok(n) = ready.try_recv() {
                result.set(Some(n));
            }
            result.get().is_some()
        },
        || main.event_loop().dispatch().unwrap(),
    );
    assert_eq!(result.get(), Some(0));
    assert_eq!(server.tracked_client_count(), 1);
    let id = server.clients().pop().unwrap();
    assert!(server.recipient(&id).is_some());
    close.send(()).unwrap();
    peer.join().unwrap();
    until(
        || server.tracked_client_count() == 0,
        || main.event_loop().dispatch().unwrap(),
    );
    assert!(server.is_client_destroyed(&id));
    assert!(server.recipient(&id).is_none());
    assert!(server.last_error().is_none());
    server.stop();
    server.start_on(main.event_loop()).unwrap();
}
#[test]
fn original_direct_dispatch_without_toolkit_loop_and_client_settings() {
    let server = Server::new(()).unwrap();
    let (accepted, socket) = UnixStream::pair().unwrap();
    server.insert_client(accepted).unwrap();
    let (peer, ready, close) = empty_registry(socket);
    let result = Cell::new(None);
    until(
        || {
            if let Ok(n) = ready.try_recv() {
                result.set(Some(n));
            }
            result.get().is_some()
        },
        || {
            server.dispatch(Duration::from_millis(5)).unwrap();
            server.flush().unwrap();
        },
    );
    assert_eq!(result.get(), Some(0));
    let client = server.clients().pop().unwrap();
    let recipient = server.recipient(&client).unwrap();
    server.set_client_surfaces_initially_hidden(&client, true);
    server.set_client_scale(&client, 1.5);
    server.set_cursor_scale(&client, 2.);
    let value = Rc::new(Cell::new(Point::new(30, 40)));
    let origin = value.clone();
    server.set_output_origin(&client, Some(Rc::new(move || origin.get())));
    assert!(server.client_surfaces_initially_hidden(&client));
    assert_eq!(server.output_origin(&client), Point::new(30, 40));
    value.set(Point::new(-5, 12));
    assert_eq!(server.output_origin(&client), Point::new(-5, 12));
    assert_eq!(server.client_scale(&client), 1.5);
    assert_eq!(server.cursor_scale(&client), 2.);
    server.set_cursor_scale(&client, 0.);
    assert_eq!(server.cursor_scale(&client), 1.5);
    close.send(()).unwrap();
    peer.join().unwrap();
    until(
        || server.tracked_client_count() == 0,
        || {
            server.dispatch(Duration::from_millis(5)).unwrap();
        },
    );
    assert!(!server.client_surfaces_initially_hidden(&client));
    assert_eq!(server.client_scale(&client), 1.);
    assert_eq!(server.output_origin(&client), Point::default());
    let (new_client, other) = UnixStream::pair().unwrap();
    let next = server.insert_client(new_client).unwrap();
    assert_ne!(server.recipient(&next.id()), Some(recipient));
    drop(other);
}
#[derive(Default)]
struct ProtocolState {
    server: Weak<Server<Self>>,
    resources: Vec<WlOutput>,
    destroyed: u32,
    destroyed_client: bool,
    scoped: bool,
}
impl GlobalDispatch<WlOutput, ()> for ProtocolState {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<WlOutput>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        state.scoped = ClientWorkScope::active();
        let output = init.init(resource, ());
        output.name("test-output".into());
        state.resources.push(output);
    }
}
impl Dispatch<WlOutput, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlOutput,
        _: wayland_server::protocol::wl_output::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, client: ClientId, resource: &WlOutput, _: &()) {
        state.destroyed += 1;
        if let Some(server) = state.server.upgrade() {
            state.destroyed_client = server.is_client_destroyed(&client);
            server.flush().unwrap(); // safe reentrant flush in destruction
        }
        state.resources.retain(|r| r.id() != resource.id());
    }
}
fn output_peer(
    socket: UnixStream,
) -> (thread::JoinHandle<()>, mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (ready, read) = mpsc::channel();
    let (close, stop) = mpsc::channel();
    let thread = thread::spawn(move || {
        let conn = Connection::from_socket(socket).unwrap();
        let (globals, mut queue) = registry_queue_init::<WireState>(&conn).unwrap();
        let _output: wl_output::WlOutput = globals.bind(&queue.handle(), 4..=4, ()).unwrap();
        let mut state = WireState::default();
        queue.roundtrip(&mut state).unwrap();
        assert_eq!(state.outputs, 1);
        ready.send(()).unwrap();
        let _ = stop.recv();
    });
    (thread, read, close)
}
#[test]
fn original_client_is_destroyed_before_actual_resource_callback_and_flush_reenters() {
    let server = Server::new(ProtocolState::default()).unwrap();
    server
        .with_state_mut(|s| s.server = Rc::downgrade(&server))
        .unwrap();
    server
        .handle()
        .create_global::<ProtocolState, WlOutput, _>(4, ());
    let (s, c) = UnixStream::pair().unwrap();
    let id = server.insert_client(s).unwrap().id();
    let (peer, ready, close) = output_peer(c);
    let received = Cell::new(false);
    until(
        || {
            if ready.try_recv().is_ok() {
                received.set(true)
            }
            received.get()
        },
        || {
            server.dispatch(Duration::ZERO).unwrap();
            server.flush().unwrap();
        },
    );
    assert!(!server.is_client_destroyed(&id));
    assert!(server.with_state(|s| s.scoped).unwrap());
    close.send(()).unwrap();
    peer.join().unwrap();
    until(
        || server.with_state(|s| s.destroyed == 1).unwrap(),
        || {
            server.dispatch(Duration::ZERO).unwrap();
            server.flush().unwrap();
        },
    );
    assert!(
        server
            .with_state(|s| s.destroyed_client && s.resources.is_empty())
            .unwrap()
    );
    assert_eq!(server.tracked_client_count(), 0);
}
#[test]
fn shutdown_kills_connected_clients_even_when_display_handle_remains() {
    let server = Server::new(ProtocolState::default()).unwrap();
    server
        .with_state_mut(|s| s.server = Rc::downgrade(&server))
        .unwrap();
    let handle = server.handle();
    handle.create_global::<ProtocolState, WlOutput, _>(4, ());
    let (s, c) = UnixStream::pair().unwrap();
    let id = server.insert_client(s).unwrap().id();
    let (peer, ready, close) = output_peer(c);
    let received = Cell::new(false);
    until(
        || {
            if ready.try_recv().is_ok() {
                received.set(true)
            }
            received.get()
        },
        || {
            server.dispatch(Duration::ZERO).unwrap();
            server.flush().unwrap();
        },
    );
    server.shutdown().unwrap();
    assert!(server.is_client_destroyed(&id));
    assert_eq!(server.tracked_client_count(), 0);
    assert!(
        server
            .with_state(|s| s.destroyed == 1 && s.destroyed_client && s.resources.is_empty())
            .unwrap()
    );
    assert!(handle.backend_handle().get_client_data(id).is_err());
    close.send(()).unwrap();
    peer.join().unwrap();
}
#[derive(Default)]
struct Data {
    initialized: AtomicBool,
    disconnected: AtomicBool,
}
impl ClientData for Data {
    fn initialized(&self, _: ClientId) {
        self.initialized.store(true, Ordering::SeqCst);
    }
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {
        self.disconnected.store(true, Ordering::SeqCst);
    }
}
#[test]
fn client_lifecycle_wrapper_can_be_outlived_by_native_client() {
    let mut display = wayland_server::Display::<()>::new().unwrap();
    let tracker = ClientTracker::new();
    let data = Arc::new(Data::default());
    let (s, p) = UnixStream::pair().unwrap();
    let client = display
        .handle()
        .insert_client(s, tracker.client_data_with(data.clone()))
        .unwrap();
    assert_eq!(tracker.tracked_client_count(), 1);
    assert!(data.initialized.load(Ordering::SeqCst));
    drop(tracker);
    drop(p);
    until(
        || data.disconnected.load(Ordering::SeqCst),
        || {
            display.dispatch_clients(&mut ()).unwrap();
        },
    );
    assert!(
        display
            .handle()
            .backend_handle()
            .get_client_data(client.id())
            .is_err()
    );
}

#[test]
fn source_weak_display_reference_and_native_fd_work_without_named_socket() {
    let server = Server::new(()).unwrap();
    let display = server.display();
    assert!(Rc::ptr_eq(&server, &display.server().unwrap()));
    assert!(display.handle().is_some());
    assert!(server.socket_name().is_empty());
    use std::os::fd::AsRawFd;
    assert!(server.file_descriptor().as_raw_fd() >= 0);
    server.dispatch(Duration::ZERO).unwrap();
    server.flush().unwrap();
    drop(server);
    assert!(display.server().is_none() && display.handle().is_none());
}

#[test]
#[ignore = "requires filesystem UNIX socket bind, unavailable in restricted cloud"]
fn original_listener_accepts_actual_named_socket_on_loop_and_direct_dispatch() {
    for on_loop in [true, false] {
        let main = MainLoop::new().unwrap();
        let dir = TempDir::new();
        let server = Server::new(()).unwrap();
        server.add_socket_in(&dir.0, "actual-listener").unwrap();
        if on_loop {
            server.start_on(main.event_loop()).unwrap();
        }
        let (peer, ready, close) =
            empty_registry(UnixStream::connect(dir.0.join("actual-listener")).unwrap());
        let result = Cell::new(None);
        until(
            || {
                if let Ok(n) = ready.try_recv() {
                    result.set(Some(n))
                };
                result.get().is_some()
            },
            || {
                if on_loop {
                    main.event_loop().dispatch().unwrap();
                } else {
                    server.dispatch(Duration::from_millis(5)).unwrap();
                    server.flush().unwrap();
                }
            },
        );
        assert_eq!(result.get(), Some(0));
        assert_eq!(server.tracked_client_count(), 1);
        close.send(()).unwrap();
        peer.join().unwrap();
        until(
            || server.tracked_client_count() == 0,
            || {
                if on_loop {
                    main.event_loop().dispatch().unwrap();
                } else {
                    server.dispatch(Duration::ZERO).unwrap();
                }
            },
        );
    }
}

#[test]
#[ignore = "requires filesystem UNIX socket bind, unavailable in restricted cloud"]
fn supervised_listener_survives_worker_shutdown_and_accepts_next_generation() {
    use std::os::{
        fd::AsFd,
        unix::{fs::MetadataExt, net::UnixListener},
    };
    use wayland_server::ListeningSocket;
    let dir = TempDir::new();
    let path = dir.0.join("lawn-restart");
    let owner = ListeningSocket::bind_absolute(path.clone()).unwrap();
    let inode = fs::metadata(&path).unwrap().ino();
    for _ in 0..2 {
        // The client may connect before the next generation starts.
        let (peer, ready, close) = empty_registry(UnixStream::connect(&path).unwrap());
        let server = Server::new(()).unwrap();
        let inherited = UnixListener::from(owner.as_fd().try_clone_to_owned().unwrap());
        server
            .add_inherited_socket("lawn-restart", inherited)
            .unwrap();
        let result = Cell::new(None);
        until(
            || {
                if let Ok(n) = ready.try_recv() {
                    result.set(Some(n));
                }
                result.get().is_some()
            },
            || {
                server.dispatch(Duration::ZERO).unwrap();
                server.flush().unwrap();
            },
        );
        assert_eq!(result.get(), Some(0));
        assert_eq!(server.tracked_client_count(), 1);
        server.shutdown().unwrap();
        close.send(()).unwrap();
        peer.join().unwrap();
        drop(server);
        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
        assert!(path.with_extension("lock").exists());
    }
    drop(owner);
    assert!(!path.exists());
    assert!(!path.with_extension("lock").exists());
}
#[test]
fn source_output_buffer_preserves_burst_and_write_readiness_after_slow_client() {
    let server = Server::new(ProtocolState::default()).unwrap();
    server
        .handle()
        .create_global::<ProtocolState, WlOutput, _>(4, ());
    let (s, c) = UnixStream::pair().unwrap();
    rustix::net::sockopt::set_socket_send_buffer_size(&s, 4096).unwrap();
    server.insert_client(s).unwrap();
    let (ready, wait) = mpsc::channel();
    let (read, permit) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let thread = thread::spawn(move || {
        let conn = Connection::from_socket(c).unwrap();
        let (globals, mut queue) = registry_queue_init::<WireState>(&conn).unwrap();
        let _output: wl_output::WlOutput = globals.bind(&queue.handle(), 4..=4, ()).unwrap();
        let mut state = WireState::default();
        queue.roundtrip(&mut state).unwrap();
        assert_eq!(state.outputs, 1);
        ready.send(()).unwrap();
        permit.recv().unwrap();
        while state.outputs < 201 {
            queue.blocking_dispatch(&mut state).unwrap();
        }
        done.send(state.outputs).unwrap();
    });
    let received = Cell::new(false);
    until(
        || {
            if wait.try_recv().is_ok() {
                received.set(true)
            }
            received.get()
        },
        || {
            server.dispatch(Duration::ZERO).unwrap();
            server.flush().unwrap();
        },
    );
    server
        .with_state(|state| {
            for seq in 0..200 {
                state.resources[0].name(format!("{seq}{}", "x".repeat(900)));
            }
        })
        .unwrap();
    server.flush().unwrap();
    assert_eq!(server.tracked_client_count(), 1);
    // No new requests from peer: only draining its incoming socket wakes
    // the aggregate FD's EPOLLOUT watch, not the read-only backend FD.
    read.send(()).unwrap();
    let fd = server.file_descriptor();
    let mut poll = [rustix::event::PollFd::from_borrowed_fd(
        fd,
        rustix::event::PollFlags::IN,
    )];
    let timeout = rustix::time::Timespec {
        tv_sec: 2,
        tv_nsec: 0,
    };
    assert_eq!(rustix::event::poll(&mut poll, Some(&timeout)).unwrap(), 1);
    assert!(poll[0].revents().contains(rustix::event::PollFlags::IN));
    let count = Cell::new(None);
    until(
        || {
            if let Ok(n) = finished.try_recv() {
                count.set(Some(n));
            }
            count.get().is_some()
        },
        || {
            server.dispatch(Duration::from_millis(20)).unwrap();
            server.flush().unwrap();
        },
    );
    assert_eq!(count.get(), Some(201));
    thread.join().unwrap();
}
