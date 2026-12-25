// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Native socketpair counterparts of tests/xwayland_test.cpp XwaylandProtocolTest.
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    wayland::{
        protocols::{ProtocolState, wl_compositor::create_compositor_global},
        server::Server,
    },
    xwayland::{surface_association::SurfaceAssociation, xwayland_shell::XwaylandShell},
};
use std::{
    cell::RefCell,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_compositor, wl_registry, wl_surface},
};
use wayland_protocols::xwayland::shell::v1::client::{
    xwayland_shell_v1 as shell, xwayland_surface_v1 as surface,
};
struct Peer;
impl wayland_client::Dispatch<wl_registry::WlRegistry, GlobalListContents> for Peer {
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
wayland_client::delegate_noop!(Peer: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(Peer: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(Peer: ignore shell::XwaylandShellV1);
wayland_client::delegate_noop!(Peer: ignore surface::XwaylandSurfaceV1);
struct Fixture {
    _main: MainLoop,
    owner: Rc<XwaylandShell>,
    assoc: Rc<RefCell<SurfaceAssociation>>,
    server: Rc<Server<ProtocolState>>,
    surfaces: SurfaceDispatcher,
}
impl Fixture {
    fn new() -> (Self, UnixStream) {
        let main = MainLoop::new().unwrap();
        let surfaces = SurfaceDispatcher::new(main.event_loop().clone());
        let server = ProtocolState::create_server(surfaces.clone(), false).unwrap();
        create_compositor_global(&server.handle());
        let (s, c) = UnixStream::pair().unwrap();
        let client = server.insert_client(s).unwrap();
        let assoc = Rc::new(RefCell::new(SurfaceAssociation::default()));
        let owner = XwaylandShell::new(&server, &client, assoc.clone()).unwrap();
        (
            Self {
                _main: main,
                owner,
                assoc,
                server,
                surfaces,
            },
            c,
        )
    }
    fn recv<T>(&self, rx: &Receiver<T>) -> T {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            match rx.try_recv() {
                Ok(v) => return v,
                Err(mpsc::TryRecvError::Empty) => {}
                Err(_) => panic!("wire peer disconnected"),
            }
            assert!(Instant::now() < until);
            self.server.dispatch(Duration::ZERO).unwrap();
            self.server.flush().unwrap();
            thread::yield_now();
        }
    }
}
#[test]
fn commit_timing_and_wrapper_lifetime() {
    let (f, peer) = Fixture::new();
    let (tx, rx) = mpsc::channel();
    let (go, step) = mpsc::channel();
    let worker = thread::spawn(move || {
        let c = Connection::from_socket(peer).unwrap();
        let (g, mut q) = registry_queue_init::<Peer>(&c).unwrap();
        let h = q.handle();
        let comp: wl_compositor::WlCompositor = g.bind(&h, 1..=4, ()).unwrap();
        let shell: shell::XwaylandShellV1 = g.bind(&h, 1..=1, ()).unwrap();
        let s = comp.create_surface(&h, ());
        q.roundtrip(&mut Peer).unwrap();
        tx.send(1).unwrap();
        step.recv().unwrap();
        let role = shell.get_xwayland_surface(&s, &h, ());
        role.set_serial(7, 9);
        q.roundtrip(&mut Peer).unwrap();
        tx.send(2).unwrap();
        step.recv().unwrap();
        s.commit();
        q.roundtrip(&mut Peer).unwrap();
        tx.send(3).unwrap();
        step.recv().unwrap();
        role.destroy();
        q.roundtrip(&mut Peer).unwrap();
        tx.send(4).unwrap();
        step.recv().unwrap();
        s.destroy();
        q.roundtrip(&mut Peer).unwrap();
        tx.send(5).unwrap();
    });
    assert_eq!(f.recv(&rx), 1);
    assert!(f.owner.is_bound());
    let id = f
        .server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    assert!(f.surfaces.read(|h| h.is_hidden(id)));
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 2);
    assert_eq!(f.assoc.borrow().pending_count(), 0);
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 3);
    assert_eq!(f.assoc.borrow().pending_count(), 1);
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 4);
    assert!(f.surfaces.read(|h| h.has_role(id)));
    assert_eq!(f.assoc.borrow().pending_count(), 1);
    let matched = Rc::new(RefCell::new(None));
    let m = matched.clone();
    f.assoc.borrow_mut().associated = Some(Box::new(move |x, s| *m.borrow_mut() = Some((x, s))));
    assert!(
        f.assoc
            .borrow_mut()
            .add_window(SurfaceAssociation::serial(7, 9), 77)
    );
    assert_eq!(*matched.borrow(), Some((77, id)));
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 5);
    assert!(
        f.server
            .with_state(|s| s.surface_resources.surfaces().is_empty())
            .unwrap()
    );
    worker.join().unwrap();
}
#[test]
fn ordinary_and_revoked_clients_do_not_see_private_shell() {
    let (f, authorized) = Fixture::new();
    let (server, untrusted) = UnixStream::pair().unwrap();
    f.server.insert_client(server).unwrap();
    let check = |peer: UnixStream| {
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let c = Connection::from_socket(peer).unwrap();
            let (g, q) = registry_queue_init::<Peer>(&c).unwrap();
            let r: Result<shell::XwaylandShellV1, _> = g.bind(&q.handle(), 1..=1, ());
            tx.send(r.is_ok()).unwrap();
        });
        let visible = f.recv(&rx);
        worker.join().unwrap();
        visible
    };
    assert!(!check(untrusted));
    f.owner.revoke_client();
    assert!(!check(authorized));
}
#[test]
fn invalid_serial_and_repeated_commit_have_different_protocol_errors() {
    for (repeat, expected) in [
        (false, surface::Error::InvalidSerial as u32),
        (true, surface::Error::AlreadyAssociated as u32),
    ] {
        let (f, peer) = Fixture::new();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let c = Connection::from_socket(peer).unwrap();
            let (g, mut q) = registry_queue_init::<Peer>(&c).unwrap();
            let h = q.handle();
            let comp: wl_compositor::WlCompositor = g.bind(&h, 1..=4, ()).unwrap();
            let shell: shell::XwaylandShellV1 = g.bind(&h, 1..=1, ()).unwrap();
            let s = comp.create_surface(&h, ());
            let role = shell.get_xwayland_surface(&s, &h, ());
            if repeat {
                role.set_serial(1, 0);
                s.commit();
                q.roundtrip(&mut Peer).unwrap();
                role.set_serial(2, 0);
                q.roundtrip(&mut Peer).unwrap();
                s.commit();
            } else {
                role.set_serial(0, 0);
            }
            assert!(q.roundtrip(&mut Peer).is_err());
            let err = c.protocol_error().unwrap();
            tx.send((err.code, err.object_interface)).unwrap();
        });
        assert_eq!(f.recv(&rx), (expected, "xwayland_surface_v1".into()));
        worker.join().unwrap();
    }
}
