// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceId, surface::Surface},
    core::main_loop::MainLoop,
    wayland::{
        protocols::{
            ProtocolState,
            surface_blur::{create_surface_blur_global, path_from_array},
            wl_compositor::create_compositor_global,
        },
        server::Server,
    },
};
use lawn_toolkit::{
    base::geometry::Rect,
    ui::{
        geometry::{PointF, RectF},
        path::FillRule,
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
        wayland_scanner::generate_interfaces!("protocols/cutefish-surface-blur-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/cutefish-surface-blur-v1.xml");
}
use wire::cutefish_surface_blur_v1 as blur;
struct ClientState;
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
    ($mod:ident,$ty:ident) => {
        impl wayland_client::Dispatch<$mod::$ty, ()> for ClientState {
            fn event(
                _: &mut Self,
                _: &$mod::$ty,
                _: $mod::Event,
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
no_events!(blur, CutefishSurfaceBlurV1);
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
        create_surface_blur_global(&server.handle());
        Self {
            _main: main,
            server,
            dispatcher,
        }
    }
    fn peer(&self) -> UnixStream {
        let (s, c) = UnixStream::pair().unwrap();
        let id = self.server.insert_client(s).unwrap().id();
        self.server.set_client_scale(&id, 2.);
        c
    }
    fn recv<T>(&self, rx: &Receiver<T>) -> T {
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            match rx.try_recv() {
                Ok(v) => return v,
                Err(mpsc::TryRecvError::Disconnected) => panic!("wire peer failed"),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            assert!(Instant::now() < until, "surface blur wire deadline");
            self.server.dispatch(Duration::ZERO).unwrap();
            self.server.flush().unwrap();
            thread::yield_now();
        }
    }
    fn id(&self) -> SurfaceId {
        self.server
            .with_state(|s| s.surface_resources.surfaces()[0])
            .unwrap()
    }
    fn surface<R>(&self, id: SurfaceId, f: impl FnOnce(&Surface) -> R) -> R {
        self.dispatcher.read(|tree| f(tree.surface(id).unwrap()))
    }
}
fn words(values: &[i32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_ne_bytes()).collect()
}
fn fx(v: i32) -> i32 {
    v * 256
}
fn original_curve() -> Vec<u8> {
    words(&[
        0,
        0,
        0,
        1,
        fx(100),
        0,
        2,
        fx(100),
        fx(30),
        fx(80),
        fx(60),
        fx(50),
        fx(70),
        1,
        0,
        fx(60),
        3,
    ])
}
fn two_triangles() -> Vec<u8> {
    let mut values = vec![];
    for top in [10, 60] {
        values.extend([
            0,
            0,
            fx(top),
            1,
            fx(100),
            fx(top),
            1,
            fx(100),
            fx(top + 20),
            3,
        ]);
    }
    words(&values)
}
#[test]
fn original_shape_builder_element_rules_and_array_limits() {
    let parse = |v: &[i32]| path_from_array(&words(v)).unwrap();
    let path = parse(&[1, fx(10), fx(10), 1, fx(10), 0]);
    assert!(!path.is_empty());
    assert_eq!(
        path.control_point_rect(),
        RectF {
            x: 0.,
            y: 0.,
            width: 10.,
            height: 10.
        }
    );
    assert_eq!(path.fill_rule, FillRule::Winding);
    let path = parse(&[0, fx(90), fx(50), 0, fx(5), fx(5), 1, fx(10), fx(10)]);
    assert_eq!(
        path.control_point_rect(),
        RectF {
            x: 5.,
            y: 5.,
            width: 5.,
            height: 5.
        }
    );
    for v in [
        &[0, fx(1), fx(1), 3][..],
        &[0, fx(1), fx(1), 1, fx(1), fx(1)],
        &[2, 0, 0, 0, 0, 0, 0],
        &[3, 3],
        &[],
    ] {
        assert!(parse(v).is_empty());
    }
    let closed = parse(&[
        0,
        0,
        0,
        1,
        fx(10),
        0,
        1,
        fx(10),
        fx(10),
        3,
        1,
        fx(5),
        fx(5),
        3,
    ]);
    // The source closes by a line, then injects a move at its current point.
    assert_eq!(closed.element_count(), 7);
    assert_eq!(
        closed.control_point_rect(),
        RectF {
            x: 0.,
            y: 0.,
            width: 10.,
            height: 10.
        }
    );
    for invalid in [
        vec![4],
        vec![-1],
        vec![0, 0],
        vec![2, 0, 0, 0, 0, 0],
        vec![0; 4097],
    ] {
        assert!(path_from_array(&words(&invalid)).is_none());
    }
    assert!(path_from_array(&[0, 0, 0]).is_none());
    assert!(path_from_array(&words(&vec![3; 4096])).is_some());
}
#[test]
fn native_original_blur_glass_and_subsurface_pending_commits() {
    let fixture = Fixture::new();
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let blur: blur::CutefishSurfaceBlurV1 = globals.bind(&q.handle(), 1..=1, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let mut state = ClientState;
        let sync = |q: &mut wayland_client::EventQueue<ClientState>, state: &mut ClientState| {
            q.roundtrip(state).unwrap();
            tx.send(()).unwrap();
            permit.recv().unwrap();
        };
        blur.set(&surface, 3, 4, 120, 80, 100);
        blur.set_over_subsurfaces(&surface, 10, 20, 200, 60, 50);
        sync(&mut q, &mut state);
        surface.commit();
        sync(&mut q, &mut state);
        blur.set_shape(&surface, original_curve());
        blur.set(&surface, 0, 0, 100, 60, 8);
        sync(&mut q, &mut state);
        surface.commit();
        sync(&mut q, &mut state);
        blur.set_glass(&surface);
        blur.set_glass_material(&surface, 1.5, 2., 3., 1.75, 2.5, -4., 0.125);
        blur.set_glass_lighting(&surface, -30., 0.5, 22., 0.25, 0.125, 5.);
        blur.set_glass_tint(&surface, 1.25, -0.5, 0.25, 0.5);
        blur.set_glass_saturation(&surface, 1.5);
        blur.set_glass_rim(&surface, 3.);
        blur.set_over_subsurfaces(&surface, 0, 0, 100, 100, 0);
        blur.set_over_subsurfaces_shape(&surface, two_triangles());
        blur.set_over_subsurfaces_fill(
            &surface,
            1.,
            -0.5,
            0.25,
            0.5,
            blur::BackdropBlend::Color,
            0.25,
            0.5,
            1.5,
            1.,
        );
        sync(&mut q, &mut state);
        surface.commit();
        sync(&mut q, &mut state);
        blur.unset_glass(&surface);
        blur.unset_shape(&surface);
        blur.unset_over_subsurfaces_shape(&surface);
        blur.set_over_subsurfaces_fill(
            &surface,
            1.,
            1.,
            1.,
            1.,
            blur::BackdropBlend::None,
            1.,
            1.,
            1.,
            1.,
        );
        surface.commit();
        sync(&mut q, &mut state);
        blur.unset(&surface);
        blur.unset_over_subsurfaces(&surface);
        sync(&mut q, &mut state);
        surface.commit();
        sync(&mut q, &mut state);
        blur.set(&surface, 0, 0, 30, 20, 4);
        blur.destroy();
        surface.commit();
        sync(&mut q, &mut state);
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
    });
    fixture.recv(&rx);
    let id = fixture.id();
    assert!(fixture.surface(id, |s| s.background_blur_rect().is_empty()
        && s.subsurface_blur_rect().is_empty()));
    go.send(()).unwrap();
    fixture.recv(&rx);
    fixture.surface(id, |s| {
        assert_eq!(s.background_blur_rect(), Rect::new(3, 4, 120, 80));
        assert_eq!(s.background_blur_radius(), 40);
        assert_eq!(s.subsurface_blur_rect(), Rect::new(10, 20, 200, 60));
        assert_eq!(s.subsurface_blur_radius(), 30);
    });
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(fixture.surface(id, |s| s.background_blur_shape().is_empty()));
    go.send(()).unwrap();
    fixture.recv(&rx);
    fixture.surface(id, |s| {
        let shape = s.background_blur_shape();
        assert!(shape.contains(PointF { x: 90., y: 10. }));
        assert!(!shape.contains(PointF { x: 98., y: 55. }));
        assert!(shape.bounding_rect().bottom() <= 60.0001);
    });
    go.send(()).unwrap();
    fixture.recv(&rx);
    fixture.surface(id, |s| {
        assert!(!s.glass().enabled);
        assert!(s.subsurface_blur_shape().is_empty());
    });
    go.send(()).unwrap();
    fixture.recv(&rx);
    fixture.surface(id, |s| {
        let g = s.glass();
        assert!(g.enabled);
        assert_eq!(
            [
                g.blur_sigma,
                g.bevel,
                g.depth,
                g.ior,
                g.profile,
                g.displacement,
                g.chroma
            ],
            [1.5, 2., 3., 1.75, 2.5, -4., 0.125]
        );
        assert_eq!(
            [
                g.light_angle,
                g.specular_intensity,
                g.shininess,
                g.sheen,
                g.ambient_occlusion,
                g.ambient_occlusion_radius
            ],
            [-30., 0.5, 22., 0.25, 0.125, 5.]
        );
        assert_eq!(
            [g.tint_red, g.tint_green, g.tint_blue, g.tint_alpha],
            [1., 0., 0.25, 0.5]
        );
        assert_eq!(g.saturation, 1.5);
        assert_eq!(g.rim, 1.);
        assert!(s.background_blur_shape().bounding_rect().bottom() > 60.);
        assert!(!s.subsurface_blur_shape().is_empty());
        assert_eq!(s.subsurface_blur_fill().fill_mode, 15);
        assert_eq!(s.subsurface_blur_fill().fill_tint, [0.5, 0., 0.125, 0.5]);
        assert_eq!(s.subsurface_blur_fill().fill_color, [0.25, 0.5, 1., 1.]);
    });
    go.send(()).unwrap();
    fixture.recv(&rx);
    fixture.surface(id, |s| {
        assert!(!s.glass().enabled);
        assert_eq!(s.glass().saturation, 1.5);
        assert!(s.background_blur_shape().is_empty());
        assert!(s.subsurface_blur_shape().is_empty());
        assert_eq!(s.subsurface_blur_rect(), Rect::new(0, 0, 100, 100));
        assert_eq!(s.subsurface_blur_fill().fill_mode, 0);
        assert_eq!(s.subsurface_blur_fill().fill_tint, [0.; 4]);
    });
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(!fixture.surface(id, |s| s.background_blur_rect().is_empty()
        || s.subsurface_blur_rect().is_empty()));
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(fixture.surface(id, |s| s.background_blur_rect().is_empty()
        && s.subsurface_blur_rect().is_empty()));
    go.send(()).unwrap();
    fixture.recv(&rx);
    fixture.surface(id, |s| {
        assert_eq!(s.background_blur_rect(), Rect::new(0, 0, 30, 20));
        assert_eq!(s.background_blur_radius(), 4);
    });
    go.send(()).unwrap();
    fixture.recv(&rx);
    client.join().unwrap();
    assert!(
        fixture
            .server
            .with_state(|s| s.surface_resources.surfaces().is_empty())
            .unwrap()
    );
}
#[test]
fn native_surface_blur_rejects_original_invalid_geometry_on_binding() {
    for case in 0..16 {
        let fixture = Fixture::new();
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let blur: blur::CutefishSurfaceBlurV1 = globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let surface = comp.create_surface(&q.handle(), ());
            match case {
                0 => blur.set(&surface, 0, 0, -1, 80, 5),
                1 => blur.set(&surface, i32::MAX, 0, 1, 80, 5),
                2 => blur.set(&surface, 0, i32::MAX, 1, 1, 0),
                3 => blur.set(&surface, 0, 0, 1, 2, -1),
                4 => blur.set_over_subsurfaces(&surface, 0, 0, 10, 0, 0),
                5 => blur.set_over_subsurfaces(&surface, 0, i32::MAX, 10, 1, 0),
                6 => blur.set_glass_material(&surface, 0., 0., 0., 0.75, 0., 0., 0.),
                7 => blur.set_glass_material(&surface, -0.25, 0., 0., 1., 0., 0., 0.),
                8 => blur.set_glass_material(&surface, 0., 0., 0., 1., 0., 0., -0.25),
                9 => blur.set_glass_lighting(&surface, 0., 0., 0., 0., 0., -1.),
                10 => blur.set_glass_saturation(&surface, -1.),
                11 => blur.set_glass_rim(&surface, -1.),
                12 => blur.set_shape(&surface, words(&[0, 0, 0, 1, 0])),
                13 => blur.set_over_subsurfaces_shape(&surface, words(&[4])),
                14 => blur.set_shape(&surface, vec![0, 0, 0]),
                _ => blur
                    .send_request(blur::Request::SetOverSubsurfacesFill {
                        surface,
                        tint_red: 1.,
                        tint_green: 1.,
                        tint_blue: 1.,
                        tint_alpha: 1.,
                        mode: WEnum::Unknown(17),
                        red: 1.,
                        green: 1.,
                        blue: 1.,
                        alpha: 1.,
                    })
                    .unwrap(),
            }
            let _ = q.roundtrip(&mut ClientState).unwrap_err();
            let error = conn.protocol_error().unwrap();
            tx.send((
                error.code,
                error.object_interface,
                error.object_id,
                blur.id().protocol_id(),
            ))
            .unwrap();
        });
        let (code, interface, id, expected) = fixture.recv(&rx);
        assert_eq!(
            (code, interface.as_str(), id),
            (0, "cutefish_surface_blur_v1", expected),
            "case {case}"
        );
        client.join().unwrap();
    }
}
