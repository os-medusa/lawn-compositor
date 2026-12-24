// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Native socketpair regression of the original cutefish-window-hints-v1.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::SurfaceId,
        surface::{PlacementAnchor, PlacementEdge, ResizeAnchor, Surface, WindowLevel},
    },
    core::main_loop::MainLoop,
    wayland::{
        protocols::{
            ProtocolState, window_hints::create_window_hints_global,
            wl_compositor::create_compositor_global,
        },
        server::Server,
    },
    wm::{
        types::ScreenEdge,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::{
    base::geometry::{Rect, Size},
    ui::geometry::RectF,
};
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
        wayland_scanner::generate_interfaces!("protocols/cutefish-window-hints-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/cutefish-window-hints-v1.xml");
}
use wire::cutefish_window_hints_v1 as hints;
#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    Work(String, i32, i32, i32, i32, u32),
    Resize(u32, u32),
    Reveal(u32, i32, u32),
}
#[derive(Default)]
struct ClientState {
    events: Vec<Event>,
}
impl wayland_client::Dispatch<wl_registry::WlRegistry, GlobalListContents> for ClientState {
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
        impl wayland_client::Dispatch<$module::$ty, ()> for ClientState {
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
impl wayland_client::Dispatch<hints::CutefishWindowHintsV1, ()> for ClientState {
    fn event(
        state: &mut Self,
        _: &hints::CutefishWindowHintsV1,
        event: hints::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            hints::Event::WorkArea {
                output,
                x,
                y,
                width,
                height,
                primary,
            } => state
                .events
                .push(Event::Work(output, x, y, width, height, primary)),
            hints::Event::InteractiveResize { surface, active } => state
                .events
                .push(Event::Resize(surface.id().protocol_id(), active)),
            hints::Event::FullscreenReveal {
                surface,
                offset,
                duration,
            } => state
                .events
                .push(Event::Reveal(surface.id().protocol_id(), offset, duration)),
        }
    }
}
struct Fixture {
    _main: MainLoop,
    server: Rc<Server<ProtocolState>>,
    dispatcher: SurfaceDispatcher,
    manager: Option<Rc<WindowManager>>,
}
impl Fixture {
    fn new(with_manager: bool) -> Self {
        let main = MainLoop::new().unwrap();
        let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
        let manager = with_manager
            .then(|| WindowManager::new(dispatcher.clone(), main.event_loop().clone(), None));
        if let Some(manager) = &manager {
            dispatcher
                .mutate(|t| manager.set_output_bounds(t, Rect::new(100, 50, 1000, 800)))
                .unwrap();
        }
        let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
        create_compositor_global(&server.handle());
        create_window_hints_global(&server, manager.as_ref()).unwrap();
        Self {
            _main: main,
            server,
            dispatcher,
            manager,
        }
    }
    fn peer(&self) -> UnixStream {
        let (s, c) = UnixStream::pair().unwrap();
        let id = self.server.insert_client(s).unwrap().id();
        self.server.set_client_scale(&id, 2.);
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
            assert!(Instant::now() < until, "window hints wire deadline");
            self.server.dispatch(Duration::ZERO).unwrap();
            self.server.flush().unwrap();
            thread::yield_now();
        }
    }
    fn ids(&self) -> Vec<SurfaceId> {
        self.server
            .with_state(|s| s.surface_resources.surfaces())
            .unwrap()
    }
    fn surface<R>(&self, id: SurfaceId, f: impl FnOnce(&Surface) -> R) -> R {
        self.dispatcher.read(|t| f(t.surface(id).unwrap()))
    }
}
fn words(v: &[i32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_ne_bytes()).collect()
}
fn triangle() -> Vec<u8> {
    words(&[0, 10 * 256, 0, 1, 20 * 256, 10 * 256, 1, 0, 10 * 256, 3])
}
#[test]
fn native_original_metadata_is_immediate_unscaled_and_survives_manager_destroy() {
    let f = Fixture::new(false);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, run) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (g, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let qh = q.handle();
        let mut state = ClientState::default();
        let compositor: g_::Compositor = g.bind(&qh, 4..=4, ()).unwrap();
        let hints: hints::CutefishWindowHintsV1 = g.bind(&qh, 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&qh, ());
        let sync = |q: &mut wayland_client::EventQueue<ClientState>, s: &mut ClientState| {
            q.roundtrip(s).unwrap();
            tx.send(()).unwrap();
            run.recv().unwrap();
        };
        sync(&mut q, &mut state);
        hints.set_skip_taskbar(&surface, 1);
        hints.set_level(&surface, hints::Level::AboveDock);
        hints.set_resize_anchor(&surface, hints::ResizeAnchor::Center);
        hints.set_server_resize(&surface, 1);
        hints.set_restore_id(&surface, "preview".into());
        hints.set_restore_size(&surface, 300, 200);
        hints.set_placement_anchor(
            &surface,
            700,
            12,
            0,
            0,
            hints::PlacementEdge::Bottom,
            hints::PlacementEdge::Bottom,
        );
        hints.set_body_shape(&surface, triangle());
        hints.set_shadow(&surface, 0);
        hints.set_opacity(&surface, 0.5);
        hints.set_fullscreen_bars(&surface, 52, 1);
        hints.hide_application(&surface);
        sync(&mut q, &mut state);
        hints.set_always_on_top(&surface, 1);
        hints.unset_placement_anchor(&surface);
        hints.unset_body_shape(&surface);
        hints.unset_fullscreen_bars(&surface);
        sync(&mut q, &mut state);
        hints.set_level(&surface, hints::Level::Normal);
        hints.set_shadow(&surface, 1);
        hints.set_restore_id(&surface, "".into());
        hints.set_fullscreen_bars(&surface, 0, 0);
        sync(&mut q, &mut state);
        hints.set_always_on_top(&surface, 1);
        hints.set_restore_id(&surface, "preview".into());
        hints.destroy();
        sync(&mut q, &mut state);
        surface.destroy();
        let fresh = compositor.create_surface(&qh, ());
        sync(&mut q, &mut state);
        fresh.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let id = f.ids()[0];
    f.surface(id, |s| {
        assert!(!s.skip_taskbar());
        assert_eq!(s.level(), WindowLevel::Normal);
        assert_eq!(s.resize_anchor(), ResizeAnchor::TopLeft);
        assert!(s.restore_id().is_empty());
        assert_eq!(s.opacity(), 1.);
    });
    go.send(()).unwrap();
    f.recv(&rx);
    f.surface(id, |s| {
        assert!(s.skip_taskbar() && s.always_on_top());
        assert_eq!(s.level(), WindowLevel::AboveDock);
        assert_eq!(s.resize_anchor(), ResizeAnchor::Center);
        assert!(s.server_resize());
        assert_eq!(s.restore_id(), "preview");
        assert_eq!(s.restore_size(), Size::new(300, 200));
        assert_eq!(
            s.placement_anchor(),
            Some(PlacementAnchor {
                rect: Rect::new(700, 12, 0, 0),
                anchor: PlacementEdge::Bottom,
                gravity: PlacementEdge::Bottom
            })
        );
        assert_eq!(
            s.body_shape().bounding_rect(),
            RectF {
                x: 0.,
                y: 0.,
                width: 20.,
                height: 10.
            }
        );
        assert!(!s.casts_shadow());
        assert_eq!(s.opacity(), 0.5);
        assert_eq!(s.fullscreen_bars_height(), 52);
        assert!(s.fullscreen_bars_push());
    });
    go.send(()).unwrap();
    f.recv(&rx);
    f.surface(id, |s| {
        assert_eq!(s.level(), WindowLevel::Floating);
        assert!(s.placement_anchor().is_none());
        assert!(s.body_shape().is_empty());
        assert!(!s.has_fullscreen_bars());
        assert!(!s.fullscreen_bars_push());
    });
    go.send(()).unwrap();
    f.recv(&rx);
    f.surface(id, |s| {
        assert!(!s.always_on_top());
        assert!(s.casts_shadow());
        assert!(s.restore_id().is_empty());
        assert!(s.has_fullscreen_bars());
        assert_eq!(s.fullscreen_bars_height(), 0);
    });
    go.send(()).unwrap();
    f.recv(&rx);
    f.surface(id, |s| {
        assert!(s.skip_taskbar() && s.always_on_top());
        assert_eq!(s.restore_id(), "preview");
        assert_eq!(s.resize_anchor(), ResizeAnchor::Center);
    });
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(!f.ids().contains(&id));
    let fresh = f.ids()[0];
    f.surface(fresh, |s| {
        assert!(!s.skip_taskbar() && !s.always_on_top());
        assert_eq!(s.resize_anchor(), ResizeAnchor::TopLeft);
        assert!(s.restore_id().is_empty());
        assert_eq!(s.opacity(), 1.);
    });
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
}
// Keep the generated types local; no client-side test protocol substitute.
mod g_ {
    pub type Compositor = wayland_client::protocol::wl_compositor::WlCompositor;
}
#[test]
fn native_original_invalid_values_have_exact_error_interface_and_object() {
    for case in 0..15 {
        let f = Fixture::new(false);
        let peer = f.peer();
        let (tx, rx) = mpsc::channel();
        let c = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (g, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let qh = q.handle();
            let mut state = ClientState::default();
            let compositor: g_::Compositor = g.bind(&qh, 4..=4, ()).unwrap();
            let hints: hints::CutefishWindowHintsV1 = g.bind(&qh, 1..=1, ()).unwrap();
            let surface = compositor.create_surface(&qh, ());
            let id = hints.id().protocol_id();
            match case {
                0 => hints.set_skip_taskbar(&surface, 2),
                1 => hints.set_always_on_top(&surface, 2),
                2 => hints.set_server_resize(&surface, 2),
                3 => hints
                    .send_request(hints::Request::SetResizeAnchor {
                        surface: surface.clone(),
                        anchor: WEnum::Unknown(2),
                    })
                    .unwrap(),
                4 => hints
                    .send_request(hints::Request::SetLevel {
                        surface: surface.clone(),
                        level: WEnum::Unknown(3),
                    })
                    .unwrap(),
                5 => hints.set_restore_size(&surface, -1, 200),
                6 => hints.set_placement_anchor(
                    &surface,
                    0,
                    0,
                    -1,
                    0,
                    hints::PlacementEdge::None,
                    hints::PlacementEdge::None,
                ),
                7 => hints
                    .send_request(hints::Request::SetPlacementAnchor {
                        surface: surface.clone(),
                        x: 0,
                        y: 0,
                        width: 0,
                        height: 0,
                        anchor: WEnum::Unknown(9),
                        gravity: WEnum::Value(hints::PlacementEdge::None),
                    })
                    .unwrap(),
                8 => hints.set_body_shape(&surface, words(&[7])),
                9 => hints.set_shadow(&surface, 2),
                10 => hints.set_opacity(&surface, 1.5),
                11 => hints.set_fullscreen_bars(&surface, 52, 2),
                12 => hints.set_fullscreen_bars(&surface, -1, 0),
                13 => hints.set_opacity(&surface, -0.5),
                14 => hints
                    .send_request(hints::Request::SetPlacementAnchor {
                        surface: surface.clone(),
                        x: 0,
                        y: 0,
                        width: 0,
                        height: 0,
                        anchor: WEnum::Value(hints::PlacementEdge::None),
                        gravity: WEnum::Unknown(9),
                    })
                    .unwrap(),
                _ => unreachable!(),
            }
            assert!(q.roundtrip(&mut state).is_err());
            let error = conn.protocol_error().expect("native protocol error");
            tx.send((error.code, error.object_interface, error.object_id, id))
                .unwrap();
        });
        let (code, interface, object, expected) = f.recv(&rx);
        assert_eq!(
            (code, interface.as_str(), object),
            (0, "cutefish_window_hints_v1", expected),
            "case {case}"
        );
        c.join().unwrap();
    }
}
#[test]
fn native_manager_work_area_events_source_client_specific_resize_reveal_and_hide() {
    let f = Fixture::new(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, run) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (g, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let qh = q.handle();
        let mut state = ClientState::default();
        let compositor: g_::Compositor = g.bind(&qh, 4..=4, ()).unwrap();
        let hints: hints::CutefishWindowHintsV1 = g.bind(&qh, 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&qh, ());
        let id = surface.id().protocol_id();
        q.roundtrip(&mut state).unwrap();
        tx.send((id, std::mem::take(&mut state.events))).unwrap();
        run.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send((id, std::mem::take(&mut state.events))).unwrap();
        run.recv().unwrap();
        hints.set_level(&surface, hints::Level::AboveDock);
        hints.set_opacity(&surface, 0.625);
        hints.hide_application(&surface);
        q.roundtrip(&mut state).unwrap();
        tx.send((id, std::mem::take(&mut state.events))).unwrap();
        run.recv().unwrap();
        hints.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send((id, std::mem::take(&mut state.events))).unwrap();
        run.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send((id, std::mem::take(&mut state.events))).unwrap();
        run.recv().unwrap();
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send((id, vec![])).unwrap();
    });
    let (id, events) = f.recv(&rx);
    assert_eq!(
        events,
        vec![Event::Work("Cutefish-1".into(), 100, 50, 1000, 800, 1)]
    );
    let root = f.ids()[0];
    let wm = f.manager.as_ref().unwrap().clone();
    let (window, other) = f
        .dispatcher
        .mutate(|t| {
            let init = || WindowInit {
                application_id: "test".into(),
                requested_size: Size::new(300, 200),
                ..Default::default()
            };
            let window = wm.create_window(t, Some(root), init()).unwrap();
            let other = wm.create_window(t, None, init()).unwrap();
            wm.set_exclusive_zone(t, 9, ScreenEdge::Bottom, 80, "", false);
            wm.set_exclusive_zone(t, 9, ScreenEdge::Bottom, 80, "", false);
            (window, other)
        })
        .unwrap();
    let (registry, surfaces) = f
        .server
        .with_state(|s| (s.window_hints.clone(), s.surface_resources.clone()))
        .unwrap();
    registry.send_interactive_resize(&surfaces, root, true);
    registry.send_interactive_resize(&surfaces, root, false);
    f.dispatcher
        .mutate(|t| wm.notify_fullscreen_reveal(t, &window, 32, 160))
        .unwrap();
    go.send(()).unwrap();
    let (_, events) = f.recv(&rx);
    assert_eq!(
        events,
        vec![
            Event::Work("Cutefish-1".into(), 100, 50, 1000, 720, 1),
            Event::Resize(id, 1),
            Event::Resize(id, 0),
            Event::Reveal(id, 32, 160)
        ]
    );
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(window.is_hidden() && other.is_hidden());
    assert!(window.is_above_dock());
    assert_eq!(f.surface(root, |s| s.opacity()), 0.625);
    go.send(()).unwrap();
    f.recv(&rx);
    registry.send_interactive_resize(&surfaces, root, true);
    f.dispatcher
        .mutate(|t| wm.clear_exclusive_zone(t, 9))
        .unwrap();
    go.send(()).unwrap();
    let (_, events) = f.recv(&rx);
    assert!(events.is_empty());
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
}

#[test]
fn native_resize_reaches_every_binding_of_surface_client_only() {
    let f = Fixture::new(false);
    let start = |peer: UnixStream, two: bool| {
        let (tx, rx) = mpsc::channel();
        let (go, run) = mpsc::channel();
        let thread = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (g, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let qh = q.handle();
            let mut state = ClientState::default();
            let compositor: g_::Compositor = g.bind(&qh, 4..=4, ()).unwrap();
            let first: hints::CutefishWindowHintsV1 = g.bind(&qh, 1..=1, ()).unwrap();
            let second: Option<hints::CutefishWindowHintsV1> =
                two.then(|| g.bind(&qh, 1..=1, ()).unwrap());
            let surface = compositor.create_surface(&qh, ());
            let id = surface.id().protocol_id();
            q.roundtrip(&mut state).unwrap();
            tx.send((id, std::mem::take(&mut state.events))).unwrap();
            run.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            tx.send((id, std::mem::take(&mut state.events))).unwrap();
            run.recv().unwrap();
            first.destroy();
            q.roundtrip(&mut state).unwrap();
            tx.send((id, std::mem::take(&mut state.events))).unwrap();
            run.recv().unwrap();
            q.roundtrip(&mut state).unwrap();
            tx.send((id, std::mem::take(&mut state.events))).unwrap();
            run.recv().unwrap();
            if let Some(second) = second {
                second.destroy();
            }
            surface.destroy();
            q.roundtrip(&mut state).unwrap();
            tx.send((id, vec![])).unwrap();
        });
        (thread, rx, go)
    };
    let (a, arx, ago) = start(f.peer(), true);
    let (id, events) = f.recv(&arx);
    assert!(events.is_empty());
    let root = f.ids()[0];
    let (b, brx, bgo) = start(f.peer(), false);
    let (_, events) = f.recv(&brx);
    assert!(events.is_empty());
    let (registry, surfaces) = f
        .server
        .with_state(|s| (s.window_hints.clone(), s.surface_resources.clone()))
        .unwrap();
    registry.send_interactive_resize(&surfaces, root, true);
    ago.send(()).unwrap();
    bgo.send(()).unwrap();
    let (_, events) = f.recv(&arx);
    assert_eq!(events, vec![Event::Resize(id, 1), Event::Resize(id, 1)]);
    let (_, events) = f.recv(&brx);
    assert!(events.is_empty());
    ago.send(()).unwrap();
    bgo.send(()).unwrap();
    f.recv(&arx);
    f.recv(&brx);
    registry.send_interactive_resize(&surfaces, root, false);
    ago.send(()).unwrap();
    bgo.send(()).unwrap();
    let (_, events) = f.recv(&arx);
    assert_eq!(events, vec![Event::Resize(id, 0)]);
    let (_, events) = f.recv(&brx);
    assert!(events.is_empty());
    ago.send(()).unwrap();
    bgo.send(()).unwrap();
    f.recv(&arx);
    f.recv(&brx);
    a.join().unwrap();
    b.join().unwrap();
}
