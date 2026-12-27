// SPDX-License-Identifier: BSD-3-Clause
//! Actual two-way Wayland socketpair tests for the layer-shell adapter.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, output::Output},
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::scene::Scene,
    wayland::{
        protocols::{
            ProtocolState,
            layer_overview::create_layer_overview_global,
            layer_shell::create_layer_shell_global,
            wl_compositor::create_compositor_global,
            wl_output::{OutputId, OutputRegistry},
            wl_shm::create_shm_global,
            xdg_shell::create_xdg_shell_global,
        },
        server::Server,
    },
    wm::{
        layer_shell::LayerBand,
        types::{FocusPolicy, ScreenEdge, WindowRole},
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::{
    fs::File,
    os::fd::AsFd,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_buffer, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool, wl_surface},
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
    use wayland_protocols::xdg::shell::client::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::xdg::shell::client::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/wlr-layer-shell-unstable-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/wlr-layer-shell-unstable-v1.xml");
}
mod overview_wire {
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
        wayland_scanner::generate_interfaces!("protocols/lawn-layer-overview-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/lawn-layer-overview-v1.xml");
}
use overview_wire::lawn_layer_overview_manager_v1 as overview;
use wayland_protocols::xdg::shell::client::{xdg_popup, xdg_positioner, xdg_surface, xdg_wm_base};
use wire::{zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer};
#[derive(Default)]
struct State {
    configs: Vec<(u32, u32, u32, u32)>,
    closed: Vec<u32>,
    xdg_serials: Vec<u32>,
    popup_bounds: Vec<(i32, i32, i32, i32)>,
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
no_events!(wl_output, WlOutput);
no_events!(wl_shm, WlShm);
no_events!(wl_shm_pool, WlShmPool);
no_events!(wl_buffer, WlBuffer);
no_events!(shell, ZwlrLayerShellV1);
no_events!(overview, LawnLayerOverviewManagerV1);
no_events!(xdg_positioner, XdgPositioner);
impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn event(
        _: &mut Self,
        r: &xdg_wm_base::XdgWmBase,
        e: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = e {
            r.pong(serial);
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    fn event(
        s: &mut Self,
        _: &xdg_surface::XdgSurface,
        e: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = e {
            s.xdg_serials.push(serial);
        }
    }
}
impl Dispatch<xdg_popup::XdgPopup, ()> for State {
    fn event(
        s: &mut Self,
        _: &xdg_popup::XdgPopup,
        e: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_popup::Event::Configure {
            x,
            y,
            width,
            height,
        } = e
        {
            s.popup_bounds.push((x, y, width, height));
        }
    }
}
impl Dispatch<layer::ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        resource: &layer::ZwlrLayerSurfaceV1,
        event: layer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            layer::Event::Configure {
                serial,
                width,
                height,
            } => state
                .configs
                .push((resource.id().protocol_id(), serial, width, height)),
            layer::Event::Closed => state.closed.push(resource.id().protocol_id()),
        }
    }
}
struct Fixture {
    _main: MainLoop,
    _scene: Scene,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    server: Rc<Server<ProtocolState>>,
    outputs: OutputRegistry,
    output: OutputId,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let manager = WindowManager::new(
            dispatcher.clone(),
            main.event_loop().clone(),
            Some(Seat::new()),
        );
        dispatcher
            .mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 1000, 800)))
            .unwrap();
        let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
        create_compositor_global(&server.handle());
        create_shm_global(&server.handle());
        create_layer_shell_global(&server, &manager).unwrap();
        create_layer_overview_global(&server.handle());
        create_xdg_shell_global(&server, &manager, Duration::from_millis(5000)).unwrap();
        let outputs = server.with_state(|state| state.outputs.clone()).unwrap();
        let metrics = Output {
            pixel_size: Size::new(1000, 800),
            logical_extent: Size::new(1000, 800),
            refresh_milli_hz: 60000,
            ..Default::default()
        };
        let output = outputs.create(&server.handle(), metrics, main.event_loop());
        Self {
            _main: main,
            _scene: scene,
            dispatcher,
            manager,
            server,
            outputs,
            output,
        }
    }
    fn peer(&self) -> UnixStream {
        let (s, c) = UnixStream::pair().unwrap();
        self.server.insert_client(s).unwrap();
        c
    }
    fn recv<T>(&self, rx: &Receiver<T>) -> T {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            match rx.try_recv() {
                Ok(v) => return v,
                Err(mpsc::TryRecvError::Disconnected) => panic!("layer-shell peer failed"),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            assert!(Instant::now() < until, "layer-shell peer deadline");
            self.server.dispatch(Duration::ZERO).unwrap();
            self.server.flush().unwrap();
            thread::yield_now();
        }
    }
}
fn buffer(shm: &wl_shm::WlShm, qh: &QueueHandle<State>, w: i32, h: i32) -> wl_buffer::WlBuffer {
    let f = File::from(
        rustix::fs::memfd_create("layer-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    let len = w * h * 4;
    f.set_len(len as u64).unwrap();
    let pool = shm.create_pool(f.as_fd(), len, qh, ());
    let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, qh, ());
    pool.destroy();
    buffer
}
fn init_panel(role: &layer::ZwlrLayerSurfaceV1, surface: &wl_surface::WlSurface) {
    role.set_size(0, 32);
    role.set_anchor(layer::Anchor::Top | layer::Anchor::Left | layer::Anchor::Right);
    role.set_exclusive_zone(32);
    role.set_keyboard_interactivity(layer::KeyboardInteractivity::None);
    surface.commit();
}
#[test]
fn live_layer_panel_configure_map_stack_unmap_and_output_removal() {
    let f = Fixture::new();
    let app = f
        .dispatcher
        .mutate(|t| {
            let w = f
                .manager
                .create_window(
                    t,
                    None,
                    WindowInit {
                        requested_size: Size::new(500, 300),
                        ..Default::default()
                    },
                )
                .unwrap();
            w.activate(t);
            f.manager
                .set_exclusive_zone(t, 1, ScreenEdge::Top, 20, "", false);
            w
        })
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let (go, run) = mpsc::channel();
    let peer = f.peer();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let qh = q.handle();
        let mut state = State::default();
        let co: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let ls: shell::ZwlrLayerShellV1 = globals.bind(&qh, 1..=1, ()).unwrap();
        let output: wl_output::WlOutput = globals.bind(&qh, 4..=4, ()).unwrap();
        let a = co.create_surface(&qh, ());
        let ar = ls.get_layer_surface(
            &a,
            Some(&output),
            shell::Layer::Top,
            "test-panel-a".into(),
            &qh,
            (),
        );
        init_panel(&ar, &a);
        q.roundtrip(&mut state).unwrap();
        let config = state.configs.pop().unwrap();
        assert_eq!((config.2, config.3), (1000, 32));
        tx.send(1).unwrap();
        run.recv().unwrap();
        ar.ack_configure(config.1);
        let ab = buffer(&shm, &qh, 1000, 32);
        a.attach(Some(&ab), 0, 0);
        a.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(2).unwrap();
        run.recv().unwrap();
        let b = co.create_surface(&qh, ());
        let br = ls.get_layer_surface(
            &b,
            Some(&output),
            shell::Layer::Top,
            "test-panel-b".into(),
            &qh,
            (),
        );
        init_panel(&br, &b);
        q.roundtrip(&mut state).unwrap();
        let config = state.configs.pop().unwrap();
        br.ack_configure(config.1);
        let bb = buffer(&shm, &qh, 1000, 32);
        b.attach(Some(&bb), 0, 0);
        b.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(3).unwrap();
        run.recv().unwrap();
        b.attach(None, 0, 0);
        b.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(4).unwrap();
        run.recv().unwrap();
        init_panel(&br, &b);
        q.roundtrip(&mut state).unwrap();
        let config = state.configs.pop().unwrap();
        br.ack_configure(config.1);
        b.attach(Some(&bb), 0, 0);
        b.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(5).unwrap();
        run.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        assert!(state.closed.contains(&ar.id().protocol_id()));
        assert!(state.closed.contains(&br.id().protocol_id()));
        ar.destroy();
        br.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(6).unwrap();
        run.recv().unwrap();
        a.destroy();
        b.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(7).unwrap();
    });
    let layer_windows = || {
        f.manager
            .windows()
            .into_iter()
            .filter(|w| w.role() == WindowRole::Layer)
            .collect::<Vec<_>>()
    };
    assert_eq!(f.recv(&rx), 1);
    assert!(layer_windows().is_empty());
    assert_eq!(f.manager.work_area(), Rect::new(0, 20, 1000, 780));
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 2);
    let ws = layer_windows();
    assert_eq!(ws.len(), 1);
    assert_eq!(ws[0].bounds(), Rect::new(0, 20, 1000, 32));
    assert_eq!(ws[0].layer_band(), LayerBand::Top);
    assert_eq!(ws[0].focus_policy(), FocusPolicy::NoFocus);
    assert_eq!(
        f.manager.activation().active_window().unwrap().id(),
        app.id()
    );
    assert_eq!(f.manager.work_area(), Rect::new(0, 52, 1000, 748));
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 3);
    let mut ys = layer_windows()
        .iter()
        .map(|w| w.bounds().y())
        .collect::<Vec<_>>();
    ys.sort_unstable();
    assert_eq!(ys, vec![20, 52]);
    assert_eq!(f.manager.work_area(), Rect::new(0, 84, 1000, 716));
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 4);
    assert_eq!(layer_windows().len(), 1);
    assert_eq!(f.manager.work_area(), Rect::new(0, 52, 1000, 748));
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 5);
    assert_eq!(layer_windows().len(), 2);
    assert!(f.outputs.remove(&f.server.handle(), f.output).unwrap());
    assert!(layer_windows().is_empty());
    assert_eq!(f.manager.work_area(), Rect::new(0, 20, 1000, 780));
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 6);
    let roots = f
        .server
        .with_state(|state| state.surface_resources.surfaces())
        .unwrap();
    assert_eq!(roots.len(), 2);
    f.dispatcher
        .mutate(|t| {
            for root in roots {
                assert!(t.has_role(root));
                assert!(!t.reserve_xdg_surface(root));
            }
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 7);
    client.join().unwrap();
}
#[test]
fn layer_shell_rejects_buffer_before_initial_configure_and_invalid_ack() {
    for early in [true, false] {
        let f = Fixture::new();
        let peer = f.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
            let qh = q.handle();
            let co: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
            let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
            let ls: shell::ZwlrLayerShellV1 = globals.bind(&qh, 1..=1, ()).unwrap();
            let s = co.create_surface(&qh, ());
            let r = ls.get_layer_surface(&s, None, shell::Layer::Top, "bad".into(), &qh, ());
            if early {
                let b = buffer(&shm, &qh, 10, 10);
                s.attach(Some(&b), 0, 0);
                s.commit();
            } else {
                r.ack_configure(21);
            }
            assert!(q.roundtrip(&mut State::default()).is_err());
            tx.send(conn.protocol_error().is_some()).unwrap();
        });
        assert!(f.recv(&rx));
        client.join().unwrap();
        assert!(f.manager.windows().is_empty());
    }
}

#[test]
fn mapped_layer_is_parent_of_real_xdg_popup_without_stealing_activation() {
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, run) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let qh = q.handle();
        let co: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let ls: shell::ZwlrLayerShellV1 = globals.bind(&qh, 1..=1, ()).unwrap();
        let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 5..=5, ()).unwrap();
        let parent = co.create_surface(&qh, ());
        let role = ls.get_layer_surface(
            &parent,
            None,
            shell::Layer::Top,
            "popup-parent".into(),
            &qh,
            (),
        );
        init_panel(&role, &parent);
        let mut s = State::default();
        q.roundtrip(&mut s).unwrap();
        role.ack_configure(s.configs.pop().unwrap().1);
        let child = co.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&child, &qh, ());
        let pos = wm.create_positioner(&qh, ());
        pos.set_size(120, 80);
        pos.set_anchor_rect(100, 0, 40, 32);
        pos.set_anchor(xdg_positioner::Anchor::Bottom);
        pos.set_gravity(xdg_positioner::Gravity::Bottom);
        let popup = xdg.get_popup(None, &pos, &qh, ());
        role.get_popup(&popup);
        child.commit();
        q.roundtrip(&mut s).unwrap();
        assert!(s.popup_bounds.is_empty() && s.xdg_serials.is_empty());
        // The popup association and initial commit precede parent mapping.
        // Its configure waits for the parent's real work area and origin.
        let pb = buffer(&shm, &qh, 1000, 32);
        parent.attach(Some(&pb), 0, 0);
        parent.commit();
        q.roundtrip(&mut s).unwrap();
        assert_eq!(s.popup_bounds.last(), Some(&(60, 32, 120, 80)));
        xdg.ack_configure(s.xdg_serials.pop().unwrap());
        let cb = buffer(&shm, &qh, 120, 80);
        child.attach(Some(&cb), 0, 0);
        child.commit();
        q.roundtrip(&mut s).unwrap();
        tx.send(()).unwrap();
        run.recv().unwrap();
        popup.destroy();
        xdg.destroy();
        child.destroy();
        pos.destroy();
        role.destroy();
        parent.destroy();
        q.roundtrip(&mut s).unwrap();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let ws = f.manager.windows();
    let panel = ws.iter().find(|w| w.role() == WindowRole::Layer).unwrap();
    let popup = ws.iter().find(|w| w.is_popup()).unwrap();
    assert_eq!(popup.transient_parent().unwrap().id(), panel.id());
    assert_eq!(popup.bounds().top_left().y, 32);
    assert!(f.manager.activation().active_window().is_none());
    assert!(f.manager.keyboard_grab().is_none());
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    assert!(f.manager.windows().is_empty());
}

#[test]
fn exclusive_layer_keyboard_is_lent_and_released_on_committed_policy() {
    let f = Fixture::new();
    let app = f
        .dispatcher
        .mutate(|t| {
            let w = f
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
            w.activate(t);
            w
        })
        .unwrap();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, run) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let qh = q.handle();
        let co: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let ls: shell::ZwlrLayerShellV1 = globals.bind(&qh, 1..=1, ()).unwrap();
        let s = co.create_surface(&qh, ());
        let r = ls.get_layer_surface(&s, None, shell::Layer::Overlay, "keyboard".into(), &qh, ());
        r.set_size(100, 80);
        r.set_keyboard_interactivity(layer::KeyboardInteractivity::Exclusive);
        s.commit();
        let mut st = State::default();
        q.roundtrip(&mut st).unwrap();
        r.ack_configure(st.configs.pop().unwrap().1);
        let b = buffer(&shm, &qh, 100, 80);
        s.attach(Some(&b), 0, 0);
        s.commit();
        q.roundtrip(&mut st).unwrap();
        tx.send(1).unwrap();
        run.recv().unwrap();
        r.set_keyboard_interactivity(layer::KeyboardInteractivity::None);
        q.roundtrip(&mut st).unwrap();
        tx.send(2).unwrap();
        run.recv().unwrap();
        s.commit();
        q.roundtrip(&mut st).unwrap();
        tx.send(3).unwrap();
        run.recv().unwrap();
        r.destroy();
        s.destroy();
        q.roundtrip(&mut st).unwrap();
        tx.send(4).unwrap();
    });
    assert_eq!(f.recv(&rx), 1);
    let grabbed = f.manager.keyboard_grab().unwrap();
    assert_eq!(grabbed.role(), WindowRole::Layer);
    assert_eq!(grabbed.layer_band(), LayerBand::Overlay);
    assert_eq!(
        f.manager.activation().active_window().unwrap().id(),
        app.id()
    );
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 2);
    assert_eq!(f.manager.keyboard_grab().unwrap().id(), grabbed.id());
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 3);
    assert!(f.manager.keyboard_grab().is_none());
    assert_eq!(grabbed.focus_policy(), FocusPolicy::NoFocus);
    assert_eq!(
        f.manager.activation().active_window().unwrap().id(),
        app.id()
    );
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 4);
    client.join().unwrap();
}

#[test]
fn overview_hidden_edge_layer_does_not_occlude_adjacent_output_input() {
    use lawn_compositor::{
        display::{display_manager::DisplayManager, display_runtime::initialize_virtual},
        input::input_manager::InputManager,
        scene::overview_node::{OverviewNode, desk_bar::OverviewDeskBarNode},
        wm::types::ResizeEdge,
    };
    use lawn_toolkit::base::geometry::{Point, PointF};

    let f = Fixture::new();
    let display = Rc::new(DisplayManager::default());
    let input = InputManager::new(
        f.manager.seat().unwrap(),
        f.dispatcher.clone(),
        f._main.event_loop().clone(),
    );
    let left = Rect::new(0, 0, 1000, 800);
    let right = Rect::new(1000, 0, 1000, 800);
    let mut models = [left, right].map(|r| Output {
        name: format!("Overview-{}", r.x()),
        model: format!("Overview-{}", r.x()),
        position: r.top_left(),
        physical_size_mm: Size::new(265, 212),
        pixel_size: r.size(),
        logical_extent: r.size(),
        refresh_milli_hz: 60000,
        preferred: true,
        ..Default::default()
    });
    f._scene.set_size(left.united(right).size());
    f.dispatcher
        .mutate(|t| {
            f.manager.set_display_manager(t, Some(&display));
            f.manager.set_output_bounds(t, left.united(right));
            assert!(initialize_virtual(
                &display,
                &mut models,
                "edge-overview-test",
                &[],
                t,
                &input
            ));
        })
        .unwrap();
    // The actual wl_output globals match the WindowManager's logical displays.
    assert!(f.outputs.remove(&f.server.handle(), f.output).unwrap());
    for model in models {
        f.outputs
            .create(&f.server.handle(), model, f._main.event_loop());
    }
    assert_eq!(f.manager.output_for_new_window(), left);

    let node = f
        ._scene
        .root()
        .add_child(OverviewNode::create(Some(Box::new(|| 1000))))
        .unwrap();
    let bar = f
        ._scene
        .root()
        .add_child(OverviewDeskBarNode::create(node.clone()))
        .unwrap();
    f.dispatcher
        .mutate(|t| {
            f.manager
                .set_desk_overlays(t, vec![node.clone(), bar.clone()])
        })
        .unwrap();
    f.manager
        .overview()
        .set_nodes(Some(node.clone()), Some(bar));

    let (tx, rx) = mpsc::channel();
    let (done, wait) = mpsc::channel();
    let peer = f.peer();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let qh = q.handle();
        let co: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let ls: shell::ZwlrLayerShellV1 = globals.bind(&qh, 1..=1, ()).unwrap();
        let overview: overview::LawnLayerOverviewManagerV1 = globals.bind(&qh, 1..=1, ()).unwrap();
        let surface = co.create_surface(&qh, ());
        let role = ls.get_layer_surface(
            &surface,
            None,
            shell::Layer::Top,
            "right-panel".into(),
            &qh,
            (),
        );
        role.set_size(32, 0);
        role.set_anchor(layer::Anchor::Right | layer::Anchor::Top | layer::Anchor::Bottom);
        role.set_exclusive_zone(32);
        overview.set_behavior(&surface, overview::Behavior::Hide);
        surface.commit();
        let mut state = State::default();
        q.roundtrip(&mut state).unwrap();
        let config = state.configs.pop().unwrap();
        assert_eq!((config.2, config.3), (32, 800));
        role.ack_configure(config.1);
        let pixels = buffer(&shm, &qh, 32, 800);
        surface.attach(Some(&pixels), 0, 0);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
        wait.recv().unwrap();
    });
    f.recv(&rx);
    let panel = f
        .manager
        .windows()
        .into_iter()
        .find(|w| w.role() == WindowRole::Layer)
        .unwrap();
    assert_eq!(panel.bounds(), Rect::new(968, 0, 32, 800));
    assert_eq!(
        f.manager.work_area_for_output(left),
        Rect::new(0, 0, 968, 800)
    );
    assert_eq!(f.manager.overview_output_areas()[0].work_area, left);

    let app = f
        .dispatcher
        .mutate(|t| {
            let surface = t.create_surface();
            t.surface_mut(surface).unwrap().set_server_resize(true);
            let w = f
                .manager
                .create_window(
                    t,
                    Some(surface),
                    WindowInit {
                        requested_size: Size::new(200, 300),
                        output: right,
                        ..Default::default()
                    },
                )
                .unwrap();
            w.set_bounds(t, Rect::new(1010, 100, 200, 300));
            w
        })
        .unwrap();
    let edge = PointF::new(1008., 250.);
    let body = PointF::new(1012., 250.);
    let panel_point = PointF::new(990., 250.);
    assert_eq!(
        f.manager.drawn_window_at(panel_point).unwrap().id(),
        panel.id()
    );
    let assert_adjacent = || {
        assert_eq!(f.manager.drawn_window_at(body).unwrap().id(), app.id());
        let (target, resize) = f
            .dispatcher
            .read(|t| f.manager.resize_handle_at(t, edge, false))
            .unwrap();
        assert_eq!(target.id(), app.id());
        assert_eq!(resize, ResizeEdge::Left);
    };
    assert_adjacent();

    assert!(
        f.dispatcher
            .mutate(|t| f.manager.overview().enter(t))
            .unwrap()
    );
    let advance = |progress, time| {
        node.with(|n| n.behavior::<OverviewNode>().unwrap().jump_to(n, progress))
            .unwrap();
        f.dispatcher
            .mutate(|t| f.manager.on_frame_started_at(t, time))
            .unwrap();
    };
    // Halfway into Overview the panel's *unclipped* geometry overlaps the
    // second monitor and its application's resize edge. It must not steal
    // either the drawn-window hit or the resize handle.
    advance(0.5, 1000.);
    assert_eq!(panel.presentation_offset(), Point::new(16, 0));
    assert!(!panel.is_presentation_hidden());
    assert!(f.manager.drawn_window_at(panel_point).is_none());
    assert_adjacent();
    advance(1., 1200.);
    assert_eq!(panel.presentation_offset(), Point::new(32, 0));
    assert!(panel.is_presentation_hidden());
    assert_adjacent();

    f.dispatcher
        .mutate(|t| f.manager.overview().exit_immediately(t))
        .unwrap();
    advance(0., 1400.);
    assert_eq!(panel.presentation_offset(), Point::default());
    assert!(!panel.is_presentation_hidden());
    assert_eq!(
        f.manager.drawn_window_at(panel_point).unwrap().id(),
        panel.id()
    );
    assert_adjacent();
    done.send(()).unwrap();
    client.join().unwrap();
}
