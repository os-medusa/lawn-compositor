// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher, output::Output, shm_pool::ShmPool, surface::SurfaceBuffer,
        visibility::VisibilityUse,
    },
    core::{
        capture_runtime::{CaptureDependencies, CaptureRuntime, native_shadow_bounds},
        main_loop::MainLoop,
        shell_desks_runtime::ShellDesksRuntime,
        shell_layers::ShellLayers,
    },
    decoration::runtime::DecorationRuntime,
    input::{input_manager::InputManager, input_method_settings::InputMethodSettings, seat::Seat},
    render::{
        egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
        renderer::Renderer, texture::PixelFormat,
    },
    scene::{
        animation_types::DeskFrames,
        desk_switch_node::{DeskSwitchNode, SwitchType},
        overview_node::OverviewNode,
        scene::Scene,
        slide_out_node::SlideOutNode,
    },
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
    wm::window_manager::{WindowInit, WindowManager},
};
use lawn_toolkit::base::{
    geometry::{Point, Rect, Size},
    uuid::Uuid,
};
use std::{
    cell::{Cell, RefCell},
    fs::File,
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
    compositor: SurfaceDispatcher,
    windows: Rc<WindowManager>,
    decoration: Rc<DecorationRuntime>,
    desks: ShellDesksRuntime,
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
        let decoration = DecorationRuntime::with_settings(
            &windows,
            scene.root().reference(),
            main.event_loop(),
            dir.join("theme"),
            None,
            "org.cutefish.Services",
        );
        let desks =
            ShellDesksRuntime::attach(&windows, &layers.surfaces, &decoration.theme).unwrap();
        // Same common runtime wiring as the native shell. CaptureRuntime
        // must preserve this existing owner and its real effect visibility.
        compositor
            .mutate(|tree| tree.set_extra_visibility(Some(desks.visibility_predicate())))
            .unwrap();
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
            compositor: compositor.clone(),
            scene: scene.clone(),
            layers: &layers,
            session,
            teardown,
            seat,
            windows: windows.clone(),
            cursor: None,
            control_grants: Some(Arc::new(move |_| g.load(Ordering::SeqCst))),
            shadow_bounds: Some(native_shadow_bounds(&decoration.shadows)),
            effects_visible: Some(desks.effects_visible_predicate()),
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
            compositor,
            windows,
            decoration,
            desks,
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
#[test]
fn native_shadowed_capture_source_follows_real_shadow_retirement_and_shape() {
    let f = Setup::new();
    let size = Size::new(80, 60);
    let file = File::from(
        rustix::fs::memfd_create("native-capture-shadow", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    let bytes = size.width * size.height * 4;
    file.set_len(bytes as u64).unwrap();
    let pool = ShmPool::create(file.into(), bytes).unwrap();
    let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
        pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
            .unwrap(),
    );
    let window = f
        .compositor
        .mutate(|tree| {
            let id = tree.create_surface();
            let window = f
                .windows
                .create_window(
                    tree,
                    Some(id),
                    WindowInit {
                        requested_size: size,
                        ..Default::default()
                    },
                )
                .unwrap();
            tree.surface_mut(id)
                .unwrap()
                .attach(Some(&buffer), Point::default());
            tree.commit(id);
            window.set_bounds(tree, Rect::new(100, 90, size.width, size.height));
            window
        })
        .unwrap();
    let root = window.root_surface().unwrap();
    let shadow = f.decoration.shadows.shadow_for_window(&window).unwrap();
    let initial = window.bounds().united(shadow.shadow_bounds());
    assert_ne!(
        initial,
        window.bounds(),
        "actual decoration shadow must extend the visible body"
    );
    let source = f
        .compositor
        .read(|tree| f.owner.toplevel.shadowed_source_for(tree, &window).unwrap());
    assert_eq!(source.bounds.get(), initial);
    let changes = Rc::new(Cell::new(0));
    let changed = changes.clone();
    let _subscription = source
        .changed
        .connect(move |_| changed.set(changed.get() + 1));
    f.compositor
        .mutate(|tree| tree.set_casts_shadow(root, false))
        .unwrap();
    assert!(shadow.shadow_bounds().is_empty());
    assert_eq!(source.bounds.get(), window.bounds());
    assert_eq!(changes.get(), 1);
    f.compositor
        .mutate(|tree| tree.set_casts_shadow(root, true))
        .unwrap();
    assert_eq!(source.bounds.get(), initial);
    assert_eq!(changes.get(), 2);
    // A position-only change updates capture mapping without claiming that
    // the pixel constraints changed.
    f.compositor
        .mutate(|tree| window.set_bounds(tree, Rect::new(120, 100, size.width, size.height)))
        .unwrap();
    assert_eq!(
        source.bounds.get(),
        window.bounds().united(shadow.shadow_bounds())
    );
    assert_eq!(changes.get(), 2);
    f.compositor
        .mutate(|tree| f.windows.destroy_window(tree, &window))
        .unwrap();
    assert!(!source.active.get());
    assert!(source.node.borrow().is_none());
}

#[test]
fn native_capture_visibility_tracks_real_overview_desk_and_slide_owners() {
    let f = Setup::new();
    let node = f.scene.root().reference();
    let visible = f.compositor.read(|tree| tree.extra_visibility().unwrap());
    let purposes = [
        VisibilityUse::OnScreen,
        VisibilityUse::TextureUpload,
        VisibilityUse::FrameCallbacks,
    ];
    let all = |expected| {
        assert!(
            purposes
                .iter()
                .all(|purpose| visible(&node, *purpose) == expected)
        )
    };
    all(false);
    f.desks
        .overview
        .with(|n| n.behavior::<OverviewNode>().unwrap().jump_to(n, 1.))
        .unwrap();
    all(true);
    f.desks
        .overview
        .with(|n| n.behavior::<OverviewNode>().unwrap().jump_to(n, 0.))
        .unwrap();
    all(false);
    // Real owned Mesa textures activate the existing effect nodes. No
    // hard-coded "effect visible" boolean or fabricated animation owner.
    let egl = EglContext::create_surfaceless(8).unwrap();
    let size = Size::new(16, 12);
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&egl, size).unwrap(),
    ));
    let mut renderer = EglRenderer::new(egl);
    assert!(renderer.begin_frame(target));
    let mut snapshot = || -> DeskFrames {
        let texture = renderer
            .create_owned_texture(
                size,
                &vec![255; (size.width * size.height * 4) as usize],
                size.width * 4,
                PixelFormat::Rgba8888,
            )
            .unwrap();
        [("mock".into(), Some(texture))].into_iter().collect()
    };
    f.desks
        .switch
        .with(|n| {
            n.behavior::<DeskSwitchNode>().unwrap().start(
                n,
                SwitchType::Quick,
                2,
                0,
                1,
                snapshot(),
                size.width,
            );
        })
        .unwrap();
    all(true);
    f.desks
        .switch
        .with(|n| n.behavior::<DeskSwitchNode>().unwrap().stop(n))
        .unwrap();
    all(false);
    f.desks
        .move_window
        .with(|n| {
            SlideOutNode::slide_out(n, snapshot(), Rect::from(size), Rect::from(size), true);
        })
        .unwrap();
    all(true);
    f.desks.move_window.with(|n| n.finish_retiring()).unwrap();
    all(false);
    renderer.cancel_frame();
    // Shutdown restores the previous desk visibility owner; it does not
    // remove effects policy from the common runtime.
    f.owner.shutdown();
    let restored = f.compositor.read(|tree| tree.extra_visibility().unwrap());
    assert!(!Rc::ptr_eq(&restored, &visible));
    f.desks
        .overview
        .with(|n| n.behavior::<OverviewNode>().unwrap().jump_to(n, 1.))
        .unwrap();
    assert!(purposes.iter().all(|purpose| restored(&node, *purpose)));
    f.desks
        .overview
        .with(|n| n.behavior::<OverviewNode>().unwrap().jump_to(n, 0.))
        .unwrap();
}

#[test]
fn inactive_native_seat_invalidates_pending_capture_epochs_without_granting_access() {
    use lawn_compositor::backend::session::session::{DeviceId, OpenedDevice, Session};
    use lawn_toolkit::base::signal::Signal;
    use std::{
        os::fd::{BorrowedFd, OwnedFd},
        path::Path,
    };
    struct TestSeat {
        active: Cell<bool>,
        changed: Signal<bool>,
    }
    impl TestSeat {
        fn set(&self, active: bool) {
            self.active.set(active);
            self.changed.emit(active);
        }
    }
    impl Session for TestSeat {
        fn seat_name(&self) -> String {
            "fixture".into()
        }
        fn is_active(&self) -> bool {
            self.active.get()
        }
        fn open_device(&self, _: &Path) -> Option<OpenedDevice> {
            None
        }
        fn close_device(&self, _: DeviceId) {}
        fn open_device_owned(&self, _: &Path) -> Result<(DeviceId, OwnedFd), i32> {
            Err(libc::ENODEV)
        }
        fn close_device_owned(&self, _: DeviceId, _: OwnedFd) {}
        fn with_device_fd(&self, _: DeviceId, _: &mut dyn FnMut(BorrowedFd<'_>)) -> bool {
            false
        }
        fn switch_session(&self, _: i32) {}
        fn active_changed(&self) -> &Signal<bool> {
            &self.changed
        }
    }
    let f = Setup::new();
    let seat = Rc::new(TestSeat {
        active: Cell::new(true),
        changed: Signal::default(),
    });
    let session: Rc<dyn Session> = seat.clone();
    f.owner.observe_native_seat(&session);
    assert!(f.owner.allowed());
    let done = Rc::new(Cell::new(0));
    let queue = || {
        let count = done.clone();
        f.owner.manager.capture(
            Some(lawn_compositor::wayland::protocols::image_capture::ImageCaptureManager::output_source("mock")),
            false,
            Box::new(move |image, _| {
                assert!(image.is_null());
                count.set(count.get() + 1);
            }),
        )
    };
    let active_epoch = f.owner.manager.capture_epoch();
    let _inflight = queue();
    assert!(f.owner.manager.has_pending("mock"));
    seat.set(false);
    assert!(!f.owner.allowed());
    assert!(!f.owner.manager.has_pending("mock"));
    assert_ne!(active_epoch, f.owner.manager.capture_epoch());
    f.main.event_loop().dispatch().unwrap();
    assert_eq!(done.get(), 1);
    let inactive_epoch = f.owner.manager.capture_epoch();
    let _while_inactive = queue();
    seat.set(true);
    assert!(f.owner.allowed());
    assert_ne!(inactive_epoch, f.owner.manager.capture_epoch());
    assert!(!f.owner.manager.has_pending("mock"));
    f.main.event_loop().dispatch().unwrap();
    assert_eq!(done.get(), 2);
    assert!(!f.policy.capture.load(Ordering::SeqCst));
    assert!(!f.grant.load(Ordering::SeqCst));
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

#[test]
fn capture_native_output_owner_replaces_global_fallback_and_demand_is_named() {
    use lawn_compositor::wayland::protocols::image_capture::ImageCaptureManager;
    let f = Setup::new();
    assert!(f.owner.allowed());
    let global = Rc::new(Cell::new(0));
    let explicit = Rc::new(Cell::new(0));
    let _signal = f.compositor.read(|tree| {
        tree.repaint_needed.connect({
            let count = global.clone();
            move |_| count.set(count.get() + 1)
        })
    });
    f.owner.set_output_repaint(Some(Rc::new({
        let count = explicit.clone();
        move || count.set(count.get() + 1)
    })));
    let queue = |output| {
        f.owner.manager.capture(
            Some(ImageCaptureManager::output_source(output)),
            false,
            Box::new(|_, _| {}),
        )
    };
    let first = queue("first-output");
    assert!(f.owner.manager.needs_composition("first-output"));
    assert!(!f.owner.manager.needs_composition("second-output"));
    assert_eq!(explicit.get(), 1);
    assert_eq!(
        global.get(),
        0,
        "no duplicate global surface wake after native owner attachment"
    );
    let second = queue("second-output");
    assert!(f.owner.manager.needs_composition("second-output"));
    assert_eq!(explicit.get(), 2);
    assert_eq!(global.get(), 0);
    drop(first);
    assert!(!f.owner.manager.needs_composition("first-output"));
    assert!(f.owner.manager.needs_composition("second-output"));
    assert_eq!(
        global.get(),
        0,
        "capture cancellation also uses the native route"
    );
    f.owner.set_output_repaint(None);
    let count = explicit.get();
    let _fallback = queue("third-output");
    assert!(f.owner.manager.needs_composition("third-output"));
    assert_eq!(explicit.get(), count);
    assert_eq!(
        global.get(),
        1,
        "unbound capture owner retains source fallback"
    );
    drop(second);
}

#[test]
fn native_capture_effect_visibility_forces_real_hidden_shm_debt() {
    use lawn_compositor::{
        render::output_render_context::OutputRenderContext, scene::surface_node::SurfaceNode,
    };
    use std::os::unix::fs::FileExt;

    let f = Setup::new();
    let size = Size::new(16, 12);
    let egl = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&egl, size).unwrap(),
    ));
    let mut renderer = EglRenderer::new(egl);
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: Rect::from(size),
        native_target_size: size,
        output_id: "mock".into(),
        ..Default::default()
    });
    assert!(renderer.begin_frame(target));
    let buffer = |bgra: [u8; 4]| -> Rc<dyn SurfaceBuffer> {
        let file = File::from(
            rustix::fs::memfd_create(
                "native-capture-effect-upload",
                rustix::fs::MemfdFlags::CLOEXEC,
            )
            .unwrap(),
        );
        let bytes = size.width * size.height * 4;
        file.set_len(bytes as u64).unwrap();
        file.write_all_at(&bgra.repeat((bytes / 4) as usize), 0)
            .unwrap();
        let pool = ShmPool::create(file.into(), bytes).unwrap();
        Rc::new(
            pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
                .unwrap(),
        )
    };
    let hidden = f
        .compositor
        .mutate(|tree| {
            let id = tree.create_surface();
            tree.set_hidden(id, true);
            id
        })
        .unwrap();
    let texture = || {
        f.compositor.read(|tree| {
            tree.surface_node(hidden)
                .unwrap()
                .with(|node| node.behavior::<SurfaceNode>().unwrap().texture())
                .unwrap()
        })
    };
    // Use the installed CaptureRuntime/desk predicate, not a substitute
    // visibility flag. Inactive effects leave the original SHM claim queued.
    let first = buffer([0x23, 0x45, 0x67, 0xff]);
    f.compositor
        .mutate(|tree| {
            tree.surface_mut(hidden)
                .unwrap()
                .attach(Some(&first), Point::default());
            tree.commit(hidden);
            assert!(tree.can_defer_texture_upload(hidden));
            tree.update_surface_textures(&mut renderer, None);
        })
        .unwrap();
    assert!(!first.buffer().is_released());
    assert!(texture().is_none());
    f.desks
        .overview
        .with(|node| {
            node.behavior::<OverviewNode>().unwrap().jump_to(node, 1.);
        })
        .unwrap();
    f.compositor
        .mutate(|tree| tree.update_surface_textures(&mut renderer, None))
        .unwrap();
    assert!(first.buffer().is_released());
    let sample = texture().unwrap();
    let pixels = renderer.capture_frame(|r| r.draw_texture(sample.texture(), Rect::from(size), 1.));
    assert_eq!(pixels.pixel(2, 2), 0xff674523);
    f.desks
        .overview
        .with(|node| {
            node.behavior::<OverviewNode>().unwrap().jump_to(node, 0.);
        })
        .unwrap();

    // Capture shutdown restores the existing desk visibility owner. A new
    // hidden attachment still waits when effects are inactive, and that
    // real owner can force its latest pixels without an external capture grant.
    f.owner.shutdown();
    let second = buffer([0x65, 0x43, 0x21, 0xff]);
    f.compositor
        .mutate(|tree| {
            tree.surface_mut(hidden)
                .unwrap()
                .attach(Some(&second), Point::default());
            tree.commit(hidden);
            assert!(tree.can_defer_texture_upload(hidden));
            tree.update_surface_textures(&mut renderer, None);
        })
        .unwrap();
    assert!(!second.buffer().is_released());
    f.desks
        .overview
        .with(|node| {
            node.behavior::<OverviewNode>().unwrap().jump_to(node, 1.);
        })
        .unwrap();
    f.compositor
        .mutate(|tree| tree.update_surface_textures(&mut renderer, None))
        .unwrap();
    assert!(second.buffer().is_released());
    let latest = texture().unwrap();
    let pixels = renderer.capture_frame(|r| r.draw_texture(latest.texture(), Rect::from(size), 1.));
    assert_eq!(pixels.pixel(2, 2), 0xff214365);
    f.desks
        .overview
        .with(|node| {
            node.behavior::<OverviewNode>().unwrap().jump_to(node, 0.);
        })
        .unwrap();
    f.compositor
        .mutate(|tree| tree.destroy_surface(hidden))
        .unwrap();
    renderer.cancel_frame();
}
