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
#[path = "support/xwm_wire.rs"]
mod xwm_wire;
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
    authorized: wayland_server::Client,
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
                authorized: client,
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
    // The serial's other half comes from the private libxcb fd, rather
    // than a direct table insertion. A client SendEvent is not a server serial.
    {
        use lawn_compositor::xwayland::{
            xwm_loop::XwmLoop, xwm_replies::NativeConnection, xwm_roots::window_serial,
        };
        use std::io::Write;
        use x11rb::{
            protocol::{Event, xproto::ClientMessageEvent},
            x11_utils::Serialize,
        };
        let (app, mut peer) = UnixStream::pair().unwrap();
        let (close, hold) = mpsc::channel();
        let worker = thread::spawn(move || {
            xwm_wire::begin(&mut peer);
            let real = ClientMessageEvent::new(32, 77, 4242u32, [7, 9, 0, 0, 0]);
            let mut client = ClientMessageEvent::new(32, 77, 4242u32, [8, 9, 0, 0, 0]);
            client.response_type |= 0x80;
            peer.write_all(&client.serialize()).unwrap();
            peer.write_all(&real.serialize()).unwrap();
            hold.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        let p = Rc::new(NativeConnection::connect(app).unwrap().into_pump());
        let a = f.assoc.clone();
        let driver = XwmLoop::attach(
            p.clone(),
            f._main.event_loop().clone(),
            move |e| {
                let Event::ClientMessage(e) = e else {
                    return Ok(());
                };
                assert!(window_serial(&mut a.borrow_mut(), e.window == 77, 4242, e));
                Ok(())
            },
            || {},
            |err| panic!("XWM fd failed: {err}"),
        )
        .unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while matched.borrow().is_none() {
            f._main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < until);
        }
        drop((driver, p));
        close.send(()).unwrap();
        worker.join().unwrap();
    }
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

use wayland_client::protocol::wl_seat;
use wayland_protocols::xwayland::keyboard_grab::zv1::client::{
    zwp_xwayland_keyboard_grab_manager_v1 as km, zwp_xwayland_keyboard_grab_v1 as kg,
};
wayland_client::delegate_noop!(Peer:ignore wl_seat::WlSeat);
wayland_client::delegate_noop!(Peer:ignore km::ZwpXwaylandKeyboardGrabManagerV1);
wayland_client::delegate_noop!(Peer:ignore kg::ZwpXwaylandKeyboardGrabV1);

#[test]
fn keyboard_grab_uses_owner_seat_duplicate_is_inert_and_untrusted_cannot_bind() {
    use lawn_compositor::{
        input::seat::Seat, wayland::protocols::wl_seat::create_seat_global,
        xwayland::xwayland_keyboard_grab::XwaylandKeyboardGrab,
    };
    let (f, authorized) = Fixture::new();
    let owner_seat = Seat::new();
    let wire_seat = Seat::new();
    create_seat_global(&f.server, wire_seat.clone()).unwrap();
    let _manager = XwaylandKeyboardGrab::new(&f.server, &f.authorized, &owner_seat).unwrap();
    let (s, c) = UnixStream::pair().unwrap();
    f.server.insert_client(s).unwrap();
    let (tx, rx) = mpsc::channel();
    let outsider = thread::spawn(move || {
        let c = Connection::from_socket(c).unwrap();
        let (g, q) = registry_queue_init::<Peer>(&c).unwrap();
        let r: Result<km::ZwpXwaylandKeyboardGrabManagerV1, _> = g.bind(&q.handle(), 1..=1, ());
        tx.send(r.is_err()).unwrap();
    });
    assert!(f.recv(&rx));
    outsider.join().unwrap();
    let (tx, rx) = mpsc::channel();
    let (go, step) = mpsc::channel();
    let worker = thread::spawn(move || {
        let c = Connection::from_socket(authorized).unwrap();
        let (g, mut q) = registry_queue_init::<Peer>(&c).unwrap();
        let h = q.handle();
        let comp: wl_compositor::WlCompositor = g.bind(&h, 1..=4, ()).unwrap();
        let seat: wl_seat::WlSeat = g.bind(&h, 1..=5, ()).unwrap();
        let mgr: km::ZwpXwaylandKeyboardGrabManagerV1 = g.bind(&h, 1..=1, ()).unwrap();
        let s = comp.create_surface(&h, ());
        q.roundtrip(&mut Peer).unwrap();
        tx.send(1).unwrap();
        step.recv().unwrap();
        let grab = mgr.grab_keyboard(&s, &seat, &h, ());
        let duplicate = mgr.grab_keyboard(&s, &seat, &h, ());
        q.roundtrip(&mut Peer).unwrap();
        tx.send(2).unwrap();
        step.recv().unwrap();
        duplicate.destroy();
        q.roundtrip(&mut Peer).unwrap();
        tx.send(3).unwrap();
        step.recv().unwrap();
        grab.destroy();
        q.roundtrip(&mut Peer).unwrap();
        tx.send(4).unwrap();
        step.recv().unwrap();
        let live = mgr.grab_keyboard(&s, &seat, &h, ());
        q.roundtrip(&mut Peer).unwrap();
        tx.send(5).unwrap();
        step.recv().unwrap();
        s.destroy();
        q.roundtrip(&mut Peer).unwrap();
        live.destroy();
        q.roundtrip(&mut Peer).unwrap();
        tx.send(6).unwrap();
    });
    assert_eq!(f.recv(&rx), 1);
    let id = f
        .server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    f.surfaces
        .mutate(|h| {
            owner_seat.set_focused_surface(h, Some(id), false);
            wire_seat.set_focused_surface(h, Some(id), false);
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 2);
    assert!(owner_seat.shortcuts_inhibition().is_active());
    assert!(!wire_seat.shortcuts_inhibition().is_active());
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 3);
    assert!(owner_seat.shortcuts_inhibition().is_active());
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 4);
    assert!(!owner_seat.shortcuts_inhibition().is_active());
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 5);
    assert!(owner_seat.shortcuts_inhibition().is_active());
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 6);
    assert!(!owner_seat.shortcuts_inhibition().is_active());
    worker.join().unwrap();
}
