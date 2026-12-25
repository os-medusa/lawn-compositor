// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, output::Output},
    core::{
        capture_runtime::{CaptureDependencies, CaptureRuntime},
        main_loop::MainLoop,
        shell_layers::ShellLayers,
    },
    input::{input_manager::InputManager, input_method_settings::InputMethodSettings, seat::Seat},
    scene::scene::Scene,
    session::{
        session_controller::SessionController, session_state::SessionState,
        session_teardown::SessionTeardown,
    },
    wayland::{
        protocol_globals::register_core_globals,
        protocols::ProtocolState,
        restricted_globals::{RestrictedDependencies, RestrictedGlobals},
        security_delegate::SecurityDelegate,
        server::Server,
    },
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::{geometry::Size, uuid::Uuid};
use std::{
    os::unix::net::UnixStream,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_output, wl_registry},
};
use wayland_protocols::ext::{
    image_capture_source::v1::client::{
        ext_image_capture_source_v1 as src, ext_output_image_capture_source_manager_v1 as om,
    },
    image_copy_capture::v1::client::{
        ext_image_copy_capture_manager_v1 as cm, ext_image_copy_capture_session_v1 as sess,
    },
};
#[derive(Default)]
struct Policy {
    control: AtomicBool,
    capture: AtomicBool,
}
impl SecurityDelegate for Policy {
    fn can_manage_clipboard(&self, _: &wayland_server::Client) -> bool {
        false
    }
    fn can_capture_outputs(&self, _: &wayland_server::Client) -> bool {
        self.capture.load(Ordering::SeqCst)
    }
    fn shows_system_dialogs(&self, _: i64) -> bool {
        false
    }
    fn can_control_computer(&self, _: &wayland_server::Client) -> bool {
        self.control.load(Ordering::SeqCst)
    }
}
struct Setup {
    main: MainLoop,
    scene: Rc<Scene>,
    server: Rc<Server<ProtocolState>>,
    restricted: RestrictedGlobals,
    owner: Rc<CaptureRuntime>,
    policy: Arc<Policy>,
    grant: Arc<AtomicBool>,
    dir: PathBuf,
}
impl Setup {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Rc::new(Scene::default());
        let layers = ShellLayers::new(&scene).unwrap();
        let compositor = layers
            .surfaces
            .with(|n| SurfaceDispatcher::with_surface_container(main.event_loop().clone(), n))
            .unwrap();
        let server = ProtocolState::create_server(compositor.clone(), false).unwrap();
        let seat = Seat::new();
        let windows = WindowManager::new(
            compositor.clone(),
            main.event_loop().clone(),
            Some(seat.clone()),
        );
        let input = InputManager::new(seat.clone(), compositor.clone(), main.event_loop().clone());
        let _core = register_core_globals(&server, &seat, &input, &windows).unwrap();
        let policy = Arc::new(Policy::default());
        let dir = std::env::temp_dir().join(format!("lawn-capture-owner-{}", Uuid::generate()));
        std::fs::create_dir(&dir).unwrap();
        let restricted = RestrictedGlobals::register(RestrictedDependencies {
            server: &server,
            seat: &seat,
            manager: &windows,
            security: policy.clone(),
            input_method_popup_layer: layers.input_method.clone(),
            placement_area: None,
            input_method_settings: Rc::new(InputMethodSettings::new(
                Some(dir.join("config")),
                vec![dir.clone()],
            )),
            launch_input_method: false,
            input_method_override: String::new(),
        })
        .unwrap();
        let teardown = SessionTeardown::new(compositor.clone(), &seat, &windows, Some(&input));
        let session = SessionController::new(None, Some(teardown.clone()), SessionState::Active);
        seat.set_session_gate(Some(session.clone()));
        windows.set_session_gate(Some(session.clone()));
        let grant = Arc::new(AtomicBool::new(false));
        let g = grant.clone();
        let owner = CaptureRuntime::register(CaptureDependencies {
            server: &server,
            restricted: &restricted,
            event_loop: main.event_loop(),
            compositor,
            scene: scene.clone(),
            layers: &layers,
            session,
            teardown,
            seat,
            windows,
            cursor: None,
            control_grants: Some(Arc::new(move |_| g.load(Ordering::SeqCst))),
            shadow_bounds: None,
            effects_visible: None,
        })
        .unwrap();
        server
            .with_state(|s| {
                s.outputs.create(
                    &server.handle(),
                    Output {
                        pixel_size: Size::new(24, 12),
                        name: "mock".into(),
                        ..Default::default()
                    },
                    main.event_loop(),
                )
            })
            .unwrap();
        Self {
            main,
            scene,
            server,
            restricted,
            owner,
            policy,
            grant,
            dir,
        }
    }
    fn ordinary(&self) -> UnixStream {
        let (s, c) = UnixStream::pair().unwrap();
        self.server.insert_client(s).unwrap();
        c
    }
    #[track_caller]
    fn wait<T>(&self, rx: &mpsc::Receiver<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(6);
        loop {
            if let Ok(v) = rx.try_recv() {
                return v;
            }
            self.server.dispatch(Duration::ZERO).unwrap();
            self.server.flush().unwrap();
            self.main.event_loop().dispatch().unwrap();
            thread::sleep(Duration::from_millis(1));
            assert!(Instant::now() < deadline);
        }
    }
}
impl Drop for Setup {
    fn drop(&mut self) {
        self.owner.shutdown();
        let _ = self.restricted.shutdown();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
#[derive(Default)]
struct PeerState {
    stopped: u32,
    done: u32,
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for PeerState {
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
delegate_noop!(PeerState: ignore wl_output::WlOutput);
delegate_noop!(PeerState: ignore om::ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(PeerState: ignore src::ExtImageCaptureSourceV1);
delegate_noop!(PeerState: ignore cm::ExtImageCopyCaptureManagerV1);
impl Dispatch<sess::ExtImageCopyCaptureSessionV1, ()> for PeerState {
    fn event(
        s: &mut Self,
        _: &sess::ExtImageCopyCaptureSessionV1,
        e: sess::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            sess::Event::Done => s.done += 1,
            sess::Event::Stopped => s.stopped += 1,
            _ => {}
        }
    }
}
fn registry(stream: UnixStream) -> Vec<String> {
    let conn = Connection::from_socket(stream).unwrap();
    let (g, _) = registry_queue_init::<PeerState>(&conn).unwrap();
    g.contents()
        .clone_list()
        .into_iter()
        .map(|g| g.interface)
        .collect()
}
fn capture_globals(names: &[String]) -> [bool; 4] {
    [
        "ext_output_image_capture_source_manager_v1",
        "ext_image_copy_capture_manager_v1",
        "ext_foreign_toplevel_image_capture_source_manager_v1",
        "ext_foreign_toplevel_list_v1",
    ]
    .map(|name| names.iter().any(|n| n == name))
}
#[test]
fn restricted_source_owner_checks_real_adopted_roles_and_distinguishes_early_visibility() {
    let f = Setup::new();
    let check = |socket, expected| {
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || tx.send(capture_globals(&registry(socket))).unwrap());
        assert_eq!(f.wait(&rx), expected);
        worker.join().unwrap();
    };
    check(f.ordinary(), [false; 4]);
    f.policy.control.store(true, Ordering::SeqCst);
    check(f.ordinary(), [true, true, false, false]);
    f.policy.control.store(false, Ordering::SeqCst);
    check(
        f.restricted.privileged.create_capture_connection().unwrap(),
        [true; 4],
    );
    let (s, c) = UnixStream::pair().unwrap();
    f.restricted.privileged.adopt_shell_connection(s).unwrap();
    check(c, [true; 4]);
    f.policy.capture.store(true, Ordering::SeqCst);
    check(f.ordinary(), [true; 4]);
    f.policy.capture.store(false, Ordering::SeqCst);
    f.grant.store(true, Ordering::SeqCst);
    check(f.ordinary(), [true; 4]);
    f.grant.store(false, Ordering::SeqCst);
    check(f.ordinary(), [false; 4]);
    // Only authorization to bind output/copy: actual create_source/session still fail.
    f.policy.control.store(true, Ordering::SeqCst);
    let socket = f.ordinary();
    let (tx, rx) = mpsc::channel();
    let (go, wait) = mpsc::channel();
    let worker = thread::spawn(move || {
        let conn = Connection::from_socket(socket).unwrap();
        let (g, mut q) = registry_queue_init::<PeerState>(&conn).unwrap();
        let h = q.handle();
        let om: om::ExtOutputImageCaptureSourceManagerV1 = g.bind(&h, 1..=1, ()).unwrap();
        let cm: cm::ExtImageCopyCaptureManagerV1 = g.bind(&h, 1..=1, ()).unwrap();
        let output: wl_output::WlOutput = g.bind(&h, 4..=4, ()).unwrap();
        let mut state = PeerState::default();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
        wait.recv().unwrap();
        let source = om.create_source(&output, &h, ());
        let _session = cm.create_session(&source, cm::Options::empty(), &h, ());
        q.roundtrip(&mut state).unwrap();
        assert_eq!(state.done, 1);
        assert_eq!(state.stopped, 0);
        tx.send(()).unwrap();
        wait.recv().unwrap();
        let denied = om.create_source(&output, &h, ());
        let _session = cm.create_session(&denied, cm::Options::empty(), &h, ());
        q.roundtrip(&mut state).unwrap();
        assert_eq!(state.done, 1);
        assert_eq!(state.stopped, 1);
        tx.send(()).unwrap();
    });
    f.wait(&rx);
    f.grant.store(true, Ordering::SeqCst);
    go.send(()).unwrap();
    f.wait(&rx);
    f.grant.store(false, Ordering::SeqCst);
    go.send(()).unwrap();
    f.wait(&rx);
    worker.join().unwrap();
    assert!(!f.owner.manager.has_pending("mock"));
    let _ = &f.scene;
}
