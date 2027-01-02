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
    popup_done: Vec<u32>,
    output_names: std::collections::BTreeMap<u32, String>,
    #[cfg(feature = "vulkan")]
    frames: usize,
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
impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        output: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event {
            state.output_names.insert(output.id().protocol_id(), name);
        }
    }
}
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
        resource: &xdg_popup::XdgPopup,
        e: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => s.popup_bounds.push((x, y, width, height)),
            xdg_popup::Event::PopupDone => s.popup_done.push(resource.id().protocol_id()),
            _ => {}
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

#[test]
fn named_layer_reservations_settle_after_same_name_output_replacement() {
    use lawn_compositor::{
        compositor::{
            output::{OutputTransform, OutputView},
            output_scale::OutputScale,
        },
        display::{
            display_manager::DisplayManager,
            display_runtime::initialize_virtual,
            display_types::{DisplayId, DisplayRotation},
        },
        input::input_manager::InputManager,
    };
    use std::collections::BTreeMap;
    use wayland_client::{EventQueue, globals::GlobalList};

    fn named_outputs(
        globals: &GlobalList,
        q: &mut EventQueue<State>,
        state: &mut State,
    ) -> BTreeMap<String, (u32, wl_output::WlOutput)> {
        let qh = q.handle();
        let mut result = BTreeMap::new();
        for global in globals
            .contents()
            .clone_list()
            .into_iter()
            .filter(|g| g.interface == "wl_output")
        {
            let output: wl_output::WlOutput = globals.registry().bind(global.name, 4, &qh, ());
            q.roundtrip(state).unwrap();
            let name = state.output_names[&output.id().protocol_id()].clone();
            assert!(result.insert(name, (global.name, output)).is_none());
        }
        result
    }

    let f = Fixture::new();
    let display = Rc::new(DisplayManager::default());
    let input = InputManager::new(
        f.manager.seat().unwrap(),
        f.dispatcher.clone(),
        f._main.event_loop().clone(),
    );
    let a = Rect::new(0, 0, 1000, 800);
    let b = Rect::new(1000, 0, 600, 800);
    let mut models = [
        Output {
            name: "Geometry-A".into(),
            model: "Geometry-A".into(),
            position: a.top_left(),
            pixel_size: a.size(),
            logical_extent: a.size(),
            physical_size_mm: Size::new(265, 212),
            refresh_milli_hz: 60000,
            preferred: true,
            ..Default::default()
        },
        Output {
            name: "Geometry-B".into(),
            model: "Geometry-B".into(),
            position: b.top_left(),
            pixel_size: Size::new(1200, 900),
            logical_extent: b.size(),
            scale: OutputScale::from_numerator(180).unwrap(),
            transform: OutputTransform::Rotate90,
            physical_size_mm: Size::new(320, 240),
            refresh_milli_hz: 60000,
            preferred: true,
            ..Default::default()
        },
    ];
    f._scene.set_size(a.united(b).size());
    f.dispatcher
        .mutate(|t| {
            f.manager.set_display_manager(t, Some(&display));
            f.manager.set_output_bounds(t, a.united(b));
            assert!(initialize_virtual(
                &display,
                &mut models,
                "native-usable-geometry-test",
                &[],
                t,
                &input,
            ));
            // The virtual initialization uses a normal rotation by default;
            // explicitly publish the selected mixed-scale rotated layout.
            let mut applied = display.applied().unwrap();
            applied.revision += 1;
            applied.logical_displays[1].rotation = DisplayRotation::Rotate90;
            assert!(display.install_applied(applied, None));
        })
        .unwrap();
    assert!(f.outputs.remove(&f.server.handle(), f.output).unwrap());
    let old_a = f
        .outputs
        .create(&f.server.handle(), models[0].clone(), f._main.event_loop());
    let old_b = f
        .outputs
        .create(&f.server.handle(), models[1].clone(), f._main.event_loop());
    let old_b_display = DisplayId::new(&models[1].display_id);
    let a_reserved = Rect::new(0, 32, 1000, 768);
    let b_reserved = Rect::new(1000, 0, 600, 760);
    let work_areas = || {
        f.manager
            .output_areas()
            .into_iter()
            .map(|area| (area.name, area.work_area))
            .collect::<BTreeMap<_, _>>()
    };

    let (tx, rx) = mpsc::channel();
    let (go, wait) = mpsc::channel();
    let peer = f.peer();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let qh = q.handle();
        let mut state = State::default();
        let co: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let ls: shell::ZwlrLayerShellV1 = globals.bind(&qh, 1..=1, ()).unwrap();
        let outputs = named_outputs(&globals, &mut q, &mut state);
        assert_eq!(outputs.len(), 2);
        let surface_a = co.create_surface(&qh, ());
        let role_a = ls.get_layer_surface(
            &surface_a,
            Some(&outputs["Geometry-A"].1),
            shell::Layer::Top,
            "geometry-a".into(),
            &qh,
            (),
        );
        init_panel(&role_a, &surface_a);
        let surface_b = co.create_surface(&qh, ());
        let role_b = ls.get_layer_surface(
            &surface_b,
            Some(&outputs["Geometry-B"].1),
            shell::Layer::Top,
            "geometry-b".into(),
            &qh,
            (),
        );
        role_b.set_size(0, 40);
        role_b.set_anchor(layer::Anchor::Bottom | layer::Anchor::Left | layer::Anchor::Right);
        role_b.set_exclusive_zone(40);
        role_b.set_keyboard_interactivity(layer::KeyboardInteractivity::None);
        surface_b.commit();
        q.roundtrip(&mut state).unwrap();
        let a_cfg = *state
            .configs
            .iter()
            .rev()
            .find(|c| c.0 == role_a.id().protocol_id())
            .unwrap();
        let b_cfg = *state
            .configs
            .iter()
            .rev()
            .find(|c| c.0 == role_b.id().protocol_id())
            .unwrap();
        assert_eq!((a_cfg.2, a_cfg.3), (1000, 32));
        assert_eq!((b_cfg.2, b_cfg.3), (600, 40));
        tx.send(1).unwrap();
        wait.recv().unwrap();

        role_a.ack_configure(a_cfg.1);
        role_b.ack_configure(b_cfg.1);
        let buffer_a = buffer(&shm, &qh, 1000, 32);
        let buffer_b = buffer(&shm, &qh, 600, 40);
        surface_a.attach(Some(&buffer_a), 0, 0);
        surface_a.commit();
        surface_b.attach(Some(&buffer_b), 0, 0);
        surface_b.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(2).unwrap();
        wait.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        assert!(state.closed.is_empty());
        tx.send(3).unwrap();
        wait.recv().unwrap();

        q.roundtrip(&mut state).unwrap();
        assert_eq!(state.closed, [role_b.id().protocol_id()]);
        let current = named_outputs(&globals, &mut q, &mut state);
        assert_eq!(current.len(), 2);
        assert_eq!(current["Geometry-A"].0, outputs["Geometry-A"].0);
        assert_ne!(current["Geometry-B"].0, outputs["Geometry-B"].0);
        let replacement = co.create_surface(&qh, ());
        let new_role = ls.get_layer_surface(
            &replacement,
            Some(&current["Geometry-B"].1),
            shell::Layer::Top,
            "geometry-b-replacement".into(),
            &qh,
            (),
        );
        new_role.set_size(0, 20);
        new_role.set_anchor(layer::Anchor::Bottom | layer::Anchor::Left | layer::Anchor::Right);
        new_role.set_exclusive_zone(20);
        new_role.set_keyboard_interactivity(layer::KeyboardInteractivity::None);
        replacement.commit();
        q.roundtrip(&mut state).unwrap();
        let config = *state
            .configs
            .iter()
            .rev()
            .find(|c| c.0 == new_role.id().protocol_id())
            .unwrap();
        assert_eq!((config.2, config.3), (600, 20));
        tx.send(4).unwrap();
        wait.recv().unwrap();
        new_role.ack_configure(config.1);
        let replacement_buffer = buffer(&shm, &qh, 600, 20);
        replacement.attach(Some(&replacement_buffer), 0, 0);
        replacement.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(5).unwrap();
        wait.recv().unwrap();
    });

    assert_eq!(f.recv(&rx), 1);
    assert_eq!(work_areas()["Geometry-A"], a);
    assert_eq!(work_areas()["Geometry-B"], b);
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 2);
    assert_eq!(work_areas()["Geometry-A"], a_reserved);
    assert_eq!(work_areas()["Geometry-B"], b_reserved);

    // Source color preference updates the applied revision without changing
    // geometry or the actual wl_output resources. No real HDR operation.
    let revision = display.applied().unwrap().revision;
    display.record_hdr_preference(&old_b_display, true);
    assert_eq!(display.applied().unwrap().revision, revision + 1);
    assert_eq!(
        f.outputs.metrics(old_b).unwrap().display_id,
        old_b_display.value()
    );
    assert_eq!(work_areas()["Geometry-A"], a_reserved);
    assert_eq!(work_areas()["Geometry-B"], b_reserved);
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 3);

    let mut new_hardware = display.hardware().unwrap();
    let mut new_applied = display.applied().unwrap();
    new_hardware.topology_generation += 1;
    let new_id = DisplayId::new("geometry-new-b");
    let replaced = new_hardware
        .displays
        .iter_mut()
        .find(|d| d.session_id == old_b_display)
        .unwrap();
    replaced.session_id = new_id.clone();
    replaced.persistent_key = "geometry-new-edid".into();
    new_applied.topology_generation = new_hardware.topology_generation;
    new_applied.revision = 1;
    new_applied.physical_displays = new_hardware.displays.clone();
    let logical = new_applied
        .logical_displays
        .iter_mut()
        .find(|d| d.id == old_b_display)
        .unwrap();
    logical.id = new_id.clone();
    logical.destinations = vec![new_id.clone()];
    new_applied.placements[0].display = new_id.clone();
    models[1].display_id = new_id.value().into();

    let replacement_global = f
        .dispatcher
        .mutate(|t| {
            // A real geometry source transaction holds the tree across publish
            // and output-registry changes. WM and layer removal observers defer
            // to this dispatcher's idle boundary. Characterize the intermediate
            // observation before their real work-area reflow has settled.
            assert!(display.install_hardware(new_hardware, None));
            assert!(display.install_applied(new_applied, None));
            assert!(f.outputs.remove(&f.server.handle(), old_b).unwrap());
            let id = f
                .outputs
                .create(&f.server.handle(), models[1].clone(), f._main.event_loop());
            assert_ne!(id, old_b);
            assert!(f.outputs.metrics(old_b).is_none());
            assert_eq!(f.outputs.metrics(id).unwrap().display_id, new_id.value());
            let views: Vec<_> = models
                .iter()
                .map(|model| OutputView {
                    id: model.display_id.clone(),
                    bounds: model.logical_bounds(),
                    scale: model.scale,
                    wayland_name: model.name.clone(),
                })
                .collect();
            t.set_output_views(views);
            assert_eq!(t.output_views()[1].id, new_id.value());
            assert_eq!(display.applied().unwrap().logical_displays[1].id, new_id);
            assert_eq!(
                work_areas()["Geometry-B"],
                b_reserved,
                "same-name old reservation survives until actual layer reflow"
            );
            id
        })
        .unwrap();
    assert_eq!(
        f.outputs.metrics(old_a).unwrap().display_id,
        models[0].display_id
    );
    assert_eq!(
        f.outputs.metrics(replacement_global).unwrap().display_id,
        models[1].display_id
    );
    assert_eq!(work_areas()["Geometry-A"], a_reserved);
    assert_eq!(work_areas()["Geometry-B"], b);
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 4);
    assert_eq!(
        work_areas()["Geometry-B"],
        b,
        "configure alone doesn't reserve the new output"
    );
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 5);
    assert_eq!(work_areas()["Geometry-A"], a_reserved);
    assert_eq!(work_areas()["Geometry-B"], Rect::new(1000, 0, 600, 780));
    go.send(()).unwrap();
    client.join().unwrap();
}

#[test]
fn passive_top_layer_on_explicit_secondary_output_preserves_focus_and_resting_areas() {
    use lawn_compositor::{
        compositor::output::OutputView,
        display::{
            display_manager::DisplayManager, display_runtime::initialize_virtual,
            display_types::DisplayId,
        },
        input::input_manager::InputManager,
    };
    use std::collections::BTreeMap;
    use wayland_client::EventQueue;

    const CONTENT: Size = Size::new(160, 48);
    const RESERVATION: i32 = 24;

    fn configure_passive(
        role: &layer::ZwlrLayerSurfaceV1,
        surface: &wl_surface::WlSurface,
        q: &mut EventQueue<State>,
        state: &mut State,
    ) {
        state.configs.clear();
        role.set_size(CONTENT.width as u32, CONTENT.height as u32);
        role.set_anchor(layer::Anchor::Top);
        role.set_exclusive_zone(0);
        role.set_keyboard_interactivity(layer::KeyboardInteractivity::None);
        surface.commit();
        q.roundtrip(state).unwrap();
        let config = state.configs.pop().expect("real layer configure");
        assert_eq!(config.0, role.id().protocol_id());
        assert_eq!(
            (config.2, config.3),
            (CONTENT.width as u32, CONTENT.height as u32)
        );
        role.ack_configure(config.1);
    }

    let f = Fixture::new();
    let display = Rc::new(DisplayManager::default());
    let input = InputManager::new(
        f.manager.seat().unwrap(),
        f.dispatcher.clone(),
        f._main.event_loop().clone(),
    );
    let a = Rect::new(0, 0, 1000, 800);
    let b = Rect::new(1000, 0, 600, 800);
    let mut models = [("Passive-A", a), ("Passive-B", b)].map(|(name, bounds)| Output {
        name: name.into(),
        model: name.into(),
        position: bounds.top_left(),
        physical_size_mm: Size::new(265, 212),
        pixel_size: bounds.size(),
        logical_extent: bounds.size(),
        refresh_milli_hz: 60_000,
        preferred: true,
        ..Default::default()
    });
    f._scene.set_size(a.united(b).size());
    f.dispatcher
        .mutate(|t| {
            f.manager.set_display_manager(t, Some(&display));
            f.manager.set_output_bounds(t, a.united(b));
            assert!(initialize_virtual(
                &display,
                &mut models,
                "passive-layer-test",
                &[],
                t,
                &input,
            ));
        })
        .unwrap();
    assert!(f.outputs.remove(&f.server.handle(), f.output).unwrap());
    let output_a = f
        .outputs
        .create(&f.server.handle(), models[0].clone(), f._main.event_loop());
    let output_b = f
        .outputs
        .create(&f.server.handle(), models[1].clone(), f._main.event_loop());
    assert_ne!(output_a, output_b);
    let applied = display.applied().unwrap();
    assert_eq!(applied.logical_displays.len(), 2);
    assert!(applied.logical_displays[0].primary);
    assert!(!applied.logical_displays[1].primary);
    assert_eq!(applied.logical_displays[0].wayland_name, "Passive-A");
    assert_eq!(applied.logical_displays[1].wayland_name, "Passive-B");

    // Existing ordinary WM focus serves as a positive control. This fixture
    // observes activation/grab ownership; it does not inject input or assert
    // physical presentation.
    let app_bounds = Rect::new(100, 120, 220, 180);
    let app = f
        .dispatcher
        .mutate(|t| {
            let w = f
                .manager
                .create_window(
                    t,
                    None,
                    WindowInit {
                        requested_size: app_bounds.size(),
                        output: a,
                        ..Default::default()
                    },
                )
                .unwrap();
            w.set_bounds(t, app_bounds);
            w.activate(t);
            w
        })
        .unwrap();
    let check_app = || {
        assert_eq!(app.role(), WindowRole::Normal);
        assert!(!app.is_retired());
        assert_eq!(app.bounds(), app_bounds);
        assert_eq!(
            f.manager.activation().active_window().unwrap().id(),
            app.id()
        );
        assert!(f.manager.keyboard_grab().is_none());
        assert_eq!(f.manager.output_for_new_window(), a);
    };
    let check_areas = |b_area| {
        assert_eq!(f.manager.resting_work_area_for_output(a), a);
        assert_eq!(f.manager.resting_work_area_for_output(b), b_area);
        let areas: BTreeMap<_, _> = f
            .manager
            .output_areas()
            .into_iter()
            .map(|area| (area.name, area.work_area))
            .collect();
        assert_eq!(
            areas,
            BTreeMap::from([
                ("Passive-A".to_owned(), a),
                ("Passive-B".to_owned(), b_area)
            ])
        );
        assert_eq!(
            display.applied().unwrap(),
            applied,
            "ordinary layer cannot change physical display configuration"
        );
        check_app();
    };
    let layers = || {
        f.manager
            .windows()
            .into_iter()
            .filter(|w| w.role() == WindowRole::Layer)
            .collect::<Vec<_>>()
    };
    let check_mapping = || {
        let windows = layers();
        assert_eq!(windows.len(), 1);
        let w = &windows[0];
        assert!(w.is_visible() && !w.is_retired());
        assert_eq!(w.layer_band(), LayerBand::Top);
        assert_eq!(w.focus_policy(), FocusPolicy::NoFocus);
        assert_eq!(
            w.bounds(),
            Rect::new(1220, 0, CONTENT.width, CONTENT.height)
        );
        assert_eq!(f.manager.output_bounds_for_window(Some(w)), b);
        let root = w.root_surface().expect("mapped real layer root");
        assert_eq!(
            f.manager.shell_metadata(root).unwrap().output_name,
            "Passive-B"
        );
        f.dispatcher.read(|t| {
            let surface = t.surface(root).unwrap();
            assert_eq!(surface.content_size(), CONTENT);
            let applied = surface.buffer().expect("committed SHM attachment");
            assert!(applied.capture_shm().is_some());
            assert_eq!(applied.size(), CONTENT);
        });
        w.clone()
    };
    check_areas(b);

    let (tx, rx) = mpsc::channel();
    let (go, wait) = mpsc::channel();
    let peer = f.peer();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let qh = q.handle();
        let mut state = State::default();
        let co: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let ls: shell::ZwlrLayerShellV1 = globals.bind(&qh, 1..=1, ()).unwrap();
        let mut outputs = BTreeMap::new();
        for global in globals
            .contents()
            .clone_list()
            .into_iter()
            .filter(|g| g.interface == "wl_output")
        {
            let output: wl_output::WlOutput = globals.registry().bind(global.name, 4, &qh, ());
            q.roundtrip(&mut state).unwrap();
            let name = state.output_names[&output.id().protocol_id()].clone();
            assert!(outputs.insert(name, (global.name, output)).is_none());
        }
        assert_eq!(outputs.len(), 2);
        let (global_a, _) = &outputs["Passive-A"];
        let (global_b, selected_b) = &outputs["Passive-B"];
        let checkpoint = |step| {
            tx.send(step).unwrap();
            wait.recv().unwrap();
        };
        let surface = co.create_surface(&qh, ());
        let role = ls.get_layer_surface(
            &surface,
            Some(selected_b),
            shell::Layer::Top,
            "passive-visual".into(),
            &qh,
            (),
        );
        configure_passive(&role, &surface, &mut q, &mut state);
        checkpoint(1);
        let pixels = buffer(&shm, &qh, CONTENT.width, CONTENT.height);
        surface.attach(Some(&pixels), 0, 0);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        checkpoint(2);

        // Sensitivity check: only changing the ordinary reservation of the
        // same live layer now moves the secondary resting work area.
        role.set_exclusive_zone(RESERVATION);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        checkpoint(3);
        role.set_exclusive_zone(0);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        checkpoint(4);

        surface.attach(None, 0, 0);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        assert!(state.closed.is_empty());
        checkpoint(5);
        configure_passive(&role, &surface, &mut q, &mut state);
        let next_pixels = buffer(&shm, &qh, CONTENT.width, CONTENT.height);
        surface.attach(Some(&next_pixels), 0, 0);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        checkpoint(6);
        role.destroy();
        surface.destroy();
        pixels.destroy();
        next_pixels.destroy();
        q.roundtrip(&mut state).unwrap();
        checkpoint(7);

        // A new ordinary passive role on the same actual secondary output
        // is withdrawn by removal of that output, not by an app-side unmap.
        let replacement = co.create_surface(&qh, ());
        let replacement_role = ls.get_layer_surface(
            &replacement,
            Some(selected_b),
            shell::Layer::Top,
            "passive-visual-replacement".into(),
            &qh,
            (),
        );
        configure_passive(&replacement_role, &replacement, &mut q, &mut state);
        let replacement_pixels = buffer(&shm, &qh, CONTENT.width, CONTENT.height);
        replacement.attach(Some(&replacement_pixels), 0, 0);
        replacement.commit();
        q.roundtrip(&mut state).unwrap();
        assert!(state.closed.is_empty());
        checkpoint(8);
        q.roundtrip(&mut state).unwrap();
        assert_eq!(state.closed, [replacement_role.id().protocol_id()]);
        let globals_now = globals.contents().clone_list();
        assert!(
            globals_now
                .iter()
                .any(|g| g.interface == "wl_output" && g.name == *global_a)
        );
        assert!(
            !globals_now
                .iter()
                .any(|g| g.interface == "wl_output" && g.name == *global_b)
        );
        checkpoint(9);
        replacement_role.destroy();
        replacement.destroy();
        replacement_pixels.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(10).unwrap();
    });

    assert_eq!(f.recv(&rx), 1);
    assert!(layers().is_empty());
    check_areas(b);
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 2);
    let first = check_mapping();
    check_areas(b);
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 3);
    assert_eq!(check_mapping().id(), first.id());
    check_areas(Rect::new(1000, RESERVATION, 600, 800 - RESERVATION));
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 4);
    assert_eq!(check_mapping().id(), first.id());
    check_areas(b);
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 5);
    assert!(layers().is_empty());
    assert!(first.is_retired());
    check_areas(b);
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 6);
    let remapped = check_mapping();
    assert_ne!(remapped.id(), first.id());
    check_areas(b);
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 7);
    assert!(layers().is_empty());
    assert!(remapped.is_retired());
    assert!(
        f.server
            .with_state(|state| state.surface_resources.surfaces())
            .unwrap()
            .is_empty()
    );
    check_areas(b);
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 8);
    let replacement = check_mapping();
    assert_ne!(replacement.id(), remapped.id());
    check_areas(b);

    // Coherent synthetic topology publication follows the existing native
    // fixture: retain exact A identity, remove B's display and wl_output
    // together, and let the real layer observers settle at dispatcher idle.
    let a_id = DisplayId::new(&models[0].display_id);
    let mut hardware = display.hardware().unwrap();
    hardware.topology_generation += 1;
    hardware.displays.retain(|d| d.session_id == a_id);
    let mut remaining = applied.clone();
    remaining.topology_generation = hardware.topology_generation;
    remaining.revision = 1;
    remaining.physical_displays = hardware.displays.clone();
    remaining.logical_displays.retain(|d| d.id == a_id);
    remaining.placements.clear();
    f.dispatcher
        .mutate(|t| {
            assert!(display.install_hardware(hardware, None));
            assert!(display.install_applied(remaining.clone(), None));
            assert!(f.outputs.remove(&f.server.handle(), output_b).unwrap());
            t.set_output_views(vec![OutputView {
                id: models[0].display_id.clone(),
                bounds: a,
                scale: models[0].scale,
                wayland_name: models[0].name.clone(),
            }]);
            input.set_topology(t, &[a], a);
        })
        .unwrap();
    let check_remaining = || {
        assert!(layers().is_empty());
        assert!(replacement.is_retired());
        assert_eq!(
            f.outputs.metrics(output_a).unwrap().display_id,
            models[0].display_id
        );
        assert!(f.outputs.metrics(output_b).is_none());
        assert_eq!(display.applied().unwrap(), remaining);
        assert_eq!(f.manager.resting_work_area_for_output(a), a);
        assert_eq!(f.manager.resting_work_area_for_output(b), Rect::default());
        let areas = f.manager.output_areas();
        assert_eq!(areas.len(), 1);
        assert_eq!((&areas[0].name[..], areas[0].work_area), ("Passive-A", a));
        check_app();
    };
    check_remaining();
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 9);
    check_remaining();
    go.send(()).unwrap();
    assert_eq!(f.recv(&rx), 10);
    client.join().unwrap();
    check_remaining();
    assert!(
        f.server
            .with_state(|state| state.surface_resources.surfaces())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn layered_popup_slides_within_explicit_mixed_scale_secondary_and_retires_with_parent() {
    use lawn_compositor::{
        compositor::{output::OutputView, output_scale::OutputScale},
        display::{
            display_manager::DisplayManager, display_runtime::initialize_virtual,
            display_types::DisplayId,
        },
        input::input_manager::InputManager,
    };
    use std::collections::BTreeMap;

    const PARENT: Size = Size::new(160, 48);
    const POPUP: Size = Size::new(120, 80);
    // Raw BottomRight anchor/gravity would put the child at global x1600,
    // wholly beyond the secondary right edge. SlideX alone must move it by
    // exactly 120 logical pixels, not flip, resize or use the primary's scale.
    const RELATIVE: (i32, i32, i32, i32) = (40, 48, 120, 80);
    let f = Fixture::new();
    let display = Rc::new(DisplayManager::default());
    let input = InputManager::new(
        f.manager.seat().unwrap(),
        f.dispatcher.clone(),
        f._main.event_loop().clone(),
    );
    let a = Rect::new(0, 0, 1000, 800);
    let b = Rect::new(1000, 0, 600, 800);
    let secondary_scale = OutputScale::from_numerator(180).unwrap();
    let mut models = [
        Output {
            name: "Popup-A".into(),
            model: "Popup-A".into(),
            position: a.top_left(),
            physical_size_mm: Size::new(265, 212),
            pixel_size: a.size(),
            logical_extent: a.size(),
            refresh_milli_hz: 60_000,
            preferred: true,
            ..Default::default()
        },
        Output {
            name: "Popup-B".into(),
            model: "Popup-B".into(),
            position: b.top_left(),
            physical_size_mm: Size::new(225, 300),
            pixel_size: Size::new(900, 1200),
            logical_extent: b.size(),
            scale: secondary_scale,
            refresh_milli_hz: 60_000,
            preferred: true,
            ..Default::default()
        },
    ];
    f._scene.set_size(a.united(b).size());
    f.dispatcher
        .mutate(|t| {
            f.manager.set_display_manager(t, Some(&display));
            f.manager.set_output_bounds(t, a.united(b));
            assert!(initialize_virtual(
                &display,
                &mut models,
                "mixed-scale-layer-popup",
                &[],
                t,
                &input
            ));
        })
        .unwrap();
    assert!(f.outputs.remove(&f.server.handle(), f.output).unwrap());
    let output_a = f
        .outputs
        .create(&f.server.handle(), models[0].clone(), f._main.event_loop());
    let output_b = f
        .outputs
        .create(&f.server.handle(), models[1].clone(), f._main.event_loop());
    let applied = display.applied().unwrap();
    assert_eq!(applied.logical_displays.len(), 2);
    let da = &applied.logical_displays[0];
    let db = &applied.logical_displays[1];
    assert!(da.primary && !db.primary);
    assert_eq!(
        (&da.wayland_name[..], da.bounds, da.scale),
        ("Popup-A", a, OutputScale::default())
    );
    assert_eq!(
        (&db.wayland_name[..], db.bounds, db.scale),
        ("Popup-B", b, secondary_scale)
    );
    assert_eq!(applied.pixel_size(db, &db.id), Size::new(900, 1200));
    assert_eq!(f.outputs.metrics(output_b).unwrap().scale, secondary_scale);
    let check_two_outputs = || {
        assert_eq!(display.applied().unwrap(), applied);
        assert_eq!(f.manager.resting_work_area_for_output(a), a);
        assert_eq!(f.manager.resting_work_area_for_output(b), b);
        assert_eq!(
            f.outputs.metrics(output_a).unwrap().display_id,
            models[0].display_id
        );
        assert_eq!(
            f.outputs.metrics(output_b).unwrap().display_id,
            models[1].display_id
        );
    };
    check_two_outputs();
    let check_mapped = || {
        let windows = f.manager.windows();
        assert_eq!(windows.len(), 2);
        let parent = windows
            .iter()
            .find(|w| w.role() == WindowRole::Layer)
            .unwrap();
        let child = windows.iter().find(|w| w.is_popup()).unwrap();
        assert!(parent.is_visible() && child.is_visible());
        assert_eq!(parent.layer_band(), LayerBand::Top);
        assert_eq!(
            parent.bounds(),
            Rect::new(1440, 0, PARENT.width, PARENT.height)
        );
        assert_eq!(parent.content_bounds(), parent.bounds());
        assert_eq!(
            child.bounds(),
            Rect::new(1480, 48, POPUP.width, POPUP.height)
        );
        assert!(b.contains_rect(child.bounds()));
        assert_eq!(child.transient_parent().unwrap().id(), parent.id());
        assert_eq!(f.manager.output_bounds_for_window(Some(parent)), b);
        assert_eq!(f.manager.output_bounds_for_window(Some(child)), b);
        let parent_root = parent.root_surface().expect("actual layer root");
        let child_root = child.root_surface().expect("actual popup root");
        assert_ne!(parent_root, child_root);
        let wire_roots = f
            .server
            .with_state(|state| state.surface_resources.surfaces())
            .unwrap();
        assert_eq!(wire_roots.len(), 2);
        assert!(wire_roots.contains(&parent_root) && wire_roots.contains(&child_root));
        assert_eq!(
            f.manager.shell_metadata(parent_root).unwrap().output_name,
            "Popup-B"
        );
        f.dispatcher.read(|t| {
            for (root, size) in [(parent_root, PARENT), (child_root, POPUP)] {
                assert!(
                    t.parent_surface(root).is_none(),
                    "both are independent wl_surface roots"
                );
                let surface = t.surface(root).unwrap();
                assert_eq!(surface.content_size(), size);
                let buffer = surface.buffer().expect("committed real SHM");
                assert!(buffer.capture_shm().is_some());
                assert_eq!(buffer.size(), size);
            }
        });
        (parent.clone(), child.clone())
    };

    let (tx, rx) = mpsc::channel();
    let (go, wait) = mpsc::channel();
    let peer = f.peer();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let qh = q.handle();
        let mut s = State::default();
        let co: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let ls: shell::ZwlrLayerShellV1 = globals.bind(&qh, 1..=1, ()).unwrap();
        let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 5..=5, ()).unwrap();
        let mut outputs = BTreeMap::new();
        for global in globals
            .contents()
            .clone_list()
            .into_iter()
            .filter(|g| g.interface == "wl_output")
        {
            let output: wl_output::WlOutput = globals.registry().bind(global.name, 4, &qh, ());
            q.roundtrip(&mut s).unwrap();
            assert!(
                outputs
                    .insert(
                        s.output_names[&output.id().protocol_id()].clone(),
                        (global.name, output)
                    )
                    .is_none()
            );
        }
        assert_eq!(outputs.len(), 2);
        let (global_a, _) = &outputs["Popup-A"];
        let (global_b, selected_b) = &outputs["Popup-B"];
        let checkpoint = |cycle, phase| {
            tx.send((cycle, phase)).unwrap();
            wait.recv().unwrap();
        };
        // Three fresh ordinary pairs share the same observed geometry, then
        // exercise distinct parent lifetimes and the real output removal.
        // There are no grab requests, simulated child input, or activation.
        for cycle in 1..=3 {
            s.configs.clear();
            s.xdg_serials.clear();
            s.popup_bounds.clear();
            s.popup_done.clear();
            assert!(s.closed.is_empty());
            let parent = co.create_surface(&qh, ());
            let role = ls.get_layer_surface(
                &parent,
                Some(selected_b),
                shell::Layer::Top,
                "ordinary-popup-parent".into(),
                &qh,
                (),
            );
            let role_id = role.id().protocol_id();
            role.set_size(PARENT.width as u32, PARENT.height as u32);
            role.set_anchor(layer::Anchor::Top | layer::Anchor::Right);
            role.set_exclusive_zone(0);
            role.set_keyboard_interactivity(layer::KeyboardInteractivity::None);
            parent.commit();
            q.roundtrip(&mut s).unwrap();
            let config = s.configs.pop().unwrap();
            assert_eq!(
                (config.0, config.2, config.3),
                (role_id, PARENT.width as u32, PARENT.height as u32)
            );
            role.ack_configure(config.1);
            let child = co.create_surface(&qh, ());
            let xdg = wm.get_xdg_surface(&child, &qh, ());
            let pos = wm.create_positioner(&qh, ());
            pos.set_size(POPUP.width, POPUP.height);
            pos.set_anchor_rect(140, 32, 20, 16);
            pos.set_anchor(xdg_positioner::Anchor::BottomRight);
            pos.set_gravity(xdg_positioner::Gravity::BottomRight);
            pos.set_constraint_adjustment(xdg_positioner::ConstraintAdjustment::SlideX);
            let popup = xdg.get_popup(None, &pos, &qh, ());
            let popup_id = popup.id().protocol_id();
            role.get_popup(&popup);
            child.commit();
            q.roundtrip(&mut s).unwrap();
            assert!(
                s.popup_bounds.is_empty() && s.xdg_serials.is_empty() && s.popup_done.is_empty()
            );
            let pb = buffer(&shm, &qh, PARENT.width, PARENT.height);
            parent.attach(Some(&pb), 0, 0);
            parent.commit();
            q.roundtrip(&mut s).unwrap();
            assert_eq!(s.popup_bounds, [RELATIVE]);
            assert_eq!(s.xdg_serials.len(), 1);
            xdg.ack_configure(s.xdg_serials.pop().unwrap());
            let cb = buffer(&shm, &qh, POPUP.width, POPUP.height);
            child.attach(Some(&cb), 0, 0);
            child.commit();
            q.roundtrip(&mut s).unwrap();
            assert!(s.popup_done.is_empty() && s.closed.is_empty());
            checkpoint(cycle, 1);

            match cycle {
                1 => {
                    parent.attach(None, 0, 0);
                    parent.commit();
                }
                2 => {
                    role.destroy();
                    parent.destroy();
                }
                3 => {} // the compositor-side test has removed live B
                _ => unreachable!(),
            }
            q.roundtrip(&mut s).unwrap();
            assert_eq!(
                s.popup_done,
                [popup_id],
                "exact ordinary child dismissal receipt"
            );
            if cycle == 3 {
                assert_eq!(s.closed, [role_id]);
                let current = globals.contents().clone_list();
                assert!(
                    current
                        .iter()
                        .any(|g| g.interface == "wl_output" && g.name == *global_a)
                );
                assert!(
                    !current
                        .iter()
                        .any(|g| g.interface == "wl_output" && g.name == *global_b)
                );
            } else {
                assert!(s.closed.is_empty());
            }
            checkpoint(cycle, 2);
            popup.destroy();
            xdg.destroy();
            child.destroy();
            pos.destroy();
            if cycle != 2 {
                role.destroy();
                parent.destroy();
            }
            pb.destroy();
            cb.destroy();
            q.roundtrip(&mut s).unwrap();
            checkpoint(cycle, 3);
        }
    });

    let a_id = DisplayId::new(&models[0].display_id);
    let mut removed_hardware = display.hardware().unwrap();
    removed_hardware.topology_generation += 1;
    removed_hardware.displays.retain(|d| d.session_id == a_id);
    let mut remaining = applied.clone();
    remaining.topology_generation = removed_hardware.topology_generation;
    remaining.revision = 1;
    remaining.physical_displays = removed_hardware.displays.clone();
    remaining.logical_displays.retain(|d| d.id == a_id);
    remaining.placements.clear();
    let check_remaining = || {
        assert_eq!(
            f.outputs.metrics(output_a).unwrap().display_id,
            models[0].display_id
        );
        assert!(f.outputs.metrics(output_b).is_none());
        assert_eq!(display.applied().unwrap(), remaining);
        assert_eq!(f.manager.resting_work_area_for_output(a), a);
        assert_eq!(f.manager.resting_work_area_for_output(b), Rect::default());
        let areas = f.manager.output_areas();
        assert_eq!(areas.len(), 1);
        assert_eq!((&areas[0].name[..], areas[0].work_area), ("Popup-A", a));
    };
    for cycle in 1..=3 {
        assert_eq!(f.recv(&rx), (cycle, 1));
        let (parent, child) = check_mapped();
        check_two_outputs();
        if cycle == 3 {
            f.dispatcher
                .mutate(|t| {
                    assert!(display.install_hardware(removed_hardware.clone(), None));
                    assert!(display.install_applied(remaining.clone(), None));
                    assert!(f.outputs.remove(&f.server.handle(), output_b).unwrap());
                    t.set_output_views(vec![OutputView {
                        id: models[0].display_id.clone(),
                        bounds: a,
                        scale: models[0].scale,
                        wayland_name: models[0].name.clone(),
                    }]);
                    input.set_topology(t, &[a], a);
                })
                .unwrap();
        }
        go.send(()).unwrap();
        assert_eq!(f.recv(&rx), (cycle, 2));
        assert!(parent.is_retired() && child.is_retired());
        assert!(f.manager.windows().is_empty());
        if cycle == 3 {
            check_remaining();
        } else {
            check_two_outputs();
        }
        go.send(()).unwrap();
        assert_eq!(f.recv(&rx), (cycle, 3));
        assert!(f.manager.windows().is_empty());
        assert!(
            f.server
                .with_state(|state| state.surface_resources.surfaces())
                .unwrap()
                .is_empty()
        );
        if cycle == 3 {
            check_remaining();
        } else {
            check_two_outputs();
        }
        go.send(()).unwrap();
    }
    client.join().unwrap();
}

#[cfg(feature = "vulkan")]
impl Dispatch<wayland_client::protocol::wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wayland_client::protocol::wl_callback::WlCallback,
        event: wayland_client::protocol::wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(
            event,
            wayland_client::protocol::wl_callback::Event::Done { .. }
        ) {
            state.frames += 1;
        }
    }
}

#[cfg(feature = "vulkan")]
#[test]
#[ignore = "requires a real Vulkan ICD; software Vulkan qualification lane"]
fn actual_headless_vulkan_layer_client_frame_callback() {
    use lawn_compositor::{
        core::{
            compositor_options::CompositorOptions,
            headless_shell::{HeadlessShell, HeadlessShellDependencies},
        },
        input::input_method_settings::InputMethodSettings,
    };
    let main = MainLoop::new().unwrap();
    let dir = std::env::temp_dir().join(format!(
        "lawn-vulkan-wire-{}",
        lawn_toolkit::base::uuid::Uuid::generate()
    ));
    std::fs::create_dir(&dir).unwrap();
    let options =
        CompositorOptions::parse(&["lawn-compositor", "--no-drm", "--renderer=vulkan"], false)
            .unwrap();
    let shell = HeadlessShell::new(HeadlessShellDependencies {
        options: &options,
        event_loop: main.event_loop(),
        input_method_settings: Rc::new(InputMethodSettings::new(
            Some(dir.join("compositor.conf")),
            vec![dir.clone()],
        )),
        secure_settings: &dir.join("services.conf"),
        compositor_settings: &dir.join("compositor.conf"),
        keyboard_settings: &dir.join("keyboard.conf"),
        shell_settings: &dir.join("shell.conf"),
        appearance_bus: None,
        dependency_bindir: &dir,
        portal_backend: &dir.join("portal"),
        instance: "vulkan-headless-layer-fixture",
        persistent_keys: &[],
    })
    .unwrap();
    assert!(shell.headless.backend.has_render_hook());
    let server = &shell.wayland.server;
    server.start_on(main.event_loop()).unwrap();
    let (accepted, peer) = UnixStream::pair().unwrap();
    server.insert_client(accepted).unwrap();
    let (tx, rx) = mpsc::channel();
    let (go, stop) = mpsc::channel();
    let child = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let qh = q.handle();
        let mut state = State::default();
        let co: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let ls: shell::ZwlrLayerShellV1 = globals.bind(&qh, 1..=1, ()).unwrap();
        let output: wl_output::WlOutput = globals.bind(&qh, 4..=4, ()).unwrap();
        let surface = co.create_surface(&qh, ());
        let role = ls.get_layer_surface(
            &surface,
            Some(&output),
            shell::Layer::Top,
            "vulkan-fixture".into(),
            &qh,
            (),
        );
        role.set_size(64, 32);
        role.set_anchor(layer::Anchor::Top | layer::Anchor::Left);
        role.set_keyboard_interactivity(layer::KeyboardInteractivity::None);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        let (_, serial, w, h) = state.configs.pop().unwrap();
        assert_eq!((w, h), (64, 32));
        role.ack_configure(serial);
        let fd = rustix::fs::memfd_create("vulkan-layer-fixture", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        let pixels = [0u8, 255, 0, 255].repeat(64 * 32);
        rustix::fs::ftruncate(&fd, pixels.len() as u64).unwrap();
        assert_eq!(rustix::io::pwrite(&fd, &pixels, 0).unwrap(), pixels.len());
        let pool = shm.create_pool(fd.as_fd(), pixels.len() as i32, &qh, ());
        let buffer = pool.create_buffer(0, 64, 32, 64 * 4, wl_shm::Format::Argb8888, &qh, ());
        pool.destroy();
        let _frame = surface.frame(&qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage(0, 0, 64, 32);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        while state.frames == 0 {
            q.blocking_dispatch(&mut state).unwrap();
        }
        tx.send(state.frames).unwrap();
        stop.recv().unwrap();
        role.destroy();
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    let count = loop {
        match rx.try_recv() {
            Ok(count) => break count,
            Err(mpsc::TryRecvError::Disconnected) => {
                panic!("Vulkan layer client disconnected before GPU frame completion")
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
        assert!(
            Instant::now() < deadline,
            "real Vulkan headless frame callback deadline"
        );
        main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(count, 1);
    assert!(
        shell
            .windows
            .windows()
            .iter()
            .any(|w| w.role() == WindowRole::Layer)
    );
    go.send(()).unwrap();
    while !child.is_finished() {
        assert!(
            Instant::now() < deadline,
            "Vulkan layer client teardown deadline"
        );
        main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    child.join().unwrap();
    shell.shutdown().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}
