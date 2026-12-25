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
    _scene: lawn_compositor::scene::scene::Scene,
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
        let scene = lawn_compositor::scene::scene::Scene::default();
        let surfaces =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let server = ProtocolState::create_server(surfaces.clone(), false).unwrap();
        create_compositor_global(&server.handle());
        let (s, c) = UnixStream::pair().unwrap();
        let client = server.insert_client(s).unwrap();
        let assoc = Rc::new(RefCell::new(SurfaceAssociation::default()));
        let owner = XwaylandShell::new(&server, &client, assoc.clone()).unwrap();
        (
            Self {
                authorized: client,
                _scene: scene,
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

mod scale {
    use super::*;
    use lawn_compositor::{
        compositor::{shm_pool::ShmPool, surface::SurfaceBuffer},
        input::seat::Seat,
        render::texture::PixelFormat,
        wayland::protocols::wl_seat::create_seat_global,
        xwayland::server_scale::apply_scale,
    };
    use lawn_toolkit::base::geometry::{Point, PointF, Size};
    use std::fs::File;
    use wayland_client::{
        Proxy,
        protocol::{wl_pointer, wl_seat},
    };
    #[derive(Default)]
    struct State {
        serial: Option<u32>,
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
    wayland_client::delegate_noop!(State:ignore wl_surface::WlSurface);
    wayland_client::delegate_noop!(State:ignore wl_compositor::WlCompositor);
    wayland_client::delegate_noop!(State:ignore wl_seat::WlSeat);
    impl wayland_client::Dispatch<wl_pointer::WlPointer, ()> for State {
        fn event(
            s: &mut Self,
            _: &wl_pointer::WlPointer,
            e: wl_pointer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_pointer::Event::Enter { serial, .. } = e {
                s.serial = Some(serial);
            }
        }
    }
    #[test]
    fn scale_updates_only_child_surfaces_and_applies_cursor_nominal_after_regular_scale_at_commit()
    {
        let (f, peer) = Fixture::new();
        let seat = Seat::new();
        create_seat_global(&f.server, seat.clone()).unwrap();
        let server = f.server.clone();
        let (tx, rx) = mpsc::channel();
        let (go, step) = mpsc::channel();
        let worker = thread::spawn(move || {
            let c = Connection::from_socket(peer).unwrap();
            let (g, mut q) = registry_queue_init::<State>(&c).unwrap();
            let h = q.handle();
            let mut s = State::default();
            let comp: wl_compositor::WlCompositor = g.bind(&h, 1..=4, ()).unwrap();
            let seat: wl_seat::WlSeat = g.bind(&h, 1..=7, ()).unwrap();
            let pointer = seat.get_pointer(&h, ());
            let normal = comp.create_surface(&h, ());
            let cursor = comp.create_surface(&h, ());
            q.roundtrip(&mut s).unwrap();
            tx.send((normal.id().protocol_id(), cursor.id().protocol_id()))
                .unwrap();
            step.recv().unwrap();
            q.roundtrip(&mut s).unwrap();
            pointer.set_cursor(s.serial.unwrap(), Some(&cursor), 0, 0);
            q.roundtrip(&mut s).unwrap();
            tx.send((0, 0)).unwrap();
            step.recv().unwrap();
            normal.commit();
            cursor.commit();
            let newer = comp.create_surface(&h, ());
            newer.commit();
            q.roundtrip(&mut s).unwrap();
            tx.send((newer.id().protocol_id(), 0)).unwrap();
            step.recv().unwrap();
        });
        let (normal, cursor) = f.recv(&rx);
        let resolve = |id| {
            server
                .with_state(|s| {
                    s.surface_resources
                        .surfaces()
                        .into_iter()
                        .find(|&i| {
                            s.surface_resources
                                .resource_for_surface(i)
                                .is_some_and(|r| {
                                    wayland_server::Resource::id(&r).protocol_id() == id
                                })
                        })
                        .unwrap()
                })
                .unwrap()
        };
        let normal = resolve(normal);
        let cursor = resolve(cursor);
        let file = File::from(
            rustix::fs::memfd_create(c"x11-scale", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
        );
        file.set_len(40000).unwrap();
        let pool = ShmPool::create(file.into(), 40000).unwrap();
        let buf: Rc<dyn SurfaceBuffer> = Rc::new(
            pool.create_buffer(Size::new(100, 100), 0, 400, PixelFormat::Bgra8888)
                .unwrap(),
        );
        f.surfaces
            .mutate(|t| {
                t.set_hidden(normal, false);
                t.reparent_surface_node(normal, Some(&f._scene.root().reference()));
                t.surface_mut(normal)
                    .unwrap()
                    .attach(Some(&buf), Point::default());
                t.commit(normal);
                seat.on_pointer_motion(t, 1, PointF::new(5., 8.), None);
            })
            .unwrap();
        go.send(()).unwrap();
        f.recv(&rx);
        // Empty theme tree forces original fallback: 8×1.25 asks for 10 px,
        // clamped to the 16 px cursor, so its wl_surface gets scale 2.
        lawn_compositor::cursor::theme::set_theme_paths_for_testing(vec![
            std::env::current_exe().unwrap(),
        ]);
        apply_scale(&server, &f.authorized, 1.25, 8, "fixture").unwrap();
        assert_eq!(server.cursor_scale(&f.authorized.id()), 2.);
        assert_eq!(server.client_scale(&f.authorized.id()), 1.25);
        let (other, other_peer) = UnixStream::pair().unwrap();
        let other = server.insert_client(other).unwrap();
        assert_eq!(server.client_scale(&other.id()), 1.);
        assert_eq!(server.cursor_scale(&other.id()), 1.);
        drop(other_peer);
        assert_eq!(
            f.surfaces
                .read(|t| t.surface(normal).unwrap().mapping().client_scale()),
            1.
        );
        go.send(()).unwrap();
        let (new, _) = f.recv(&rx);
        let new = resolve(new);
        let scales = f.surfaces.read(|t| {
            [normal, cursor, new].map(|s| t.surface(s).unwrap().mapping().client_scale())
        });
        assert_eq!(scales, [1.25, 2., 1.25]);
        go.send(()).unwrap();
        worker.join().unwrap();
        lawn_compositor::cursor::theme::set_theme_paths_for_testing(vec![]);
    }
}
