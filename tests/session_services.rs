// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source: tests/{screen_saver_service,sleep_lock}_test.cpp. A private
// authenticated Channel pair stands in for both logind and the session bus.
use lawn_compositor::{
    core::main_loop::MainLoop,
    scene::{node::Node, scene::Scene},
    session::{
        screen_saver_service::{PATHS, SERVICE, ScreenSaverService},
        secure_container::{SecureContainer, SecureOutput},
        session_controller::SessionController,
        session_state::SessionState,
        sleep_lock::SleepLock,
    },
};
use lawn_toolkit::base::{
    dbus::{Connection, Error},
    geometry::{Rect, Size},
};
use std::{
    cell::{Cell, RefCell},
    os::fd::OwnedFd,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use zbus::{
    Guid,
    connection::{Builder, socket::Channel},
};
#[derive(Clone, Default)]
struct Logind {
    calls: Arc<Mutex<Vec<[String; 4]>>>,
    readers: Arc<Mutex<Vec<OwnedFd>>>,
    hints: Arc<Mutex<Vec<bool>>>,
    delay: Arc<Mutex<Option<async_channel::Receiver<()>>>>,
}
#[zbus::interface(name = "org.freedesktop.login1.Manager")]
impl Logind {
    async fn inhibit(
        &self,
        what: &str,
        who: &str,
        why: &str,
        mode: &str,
    ) -> zbus::zvariant::OwnedFd {
        self.calls
            .lock()
            .unwrap()
            .push([what.into(), who.into(), why.into(), mode.into()]);
        let delay = self.delay.lock().unwrap().take();
        if let Some(hold) = delay {
            let _ = hold.recv().await;
        }
        let (read, write) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::NONBLOCK).unwrap();
        self.readers.lock().unwrap().push(read);
        write.into()
    }
}
struct LogindSession(Logind);
#[zbus::interface(name = "org.freedesktop.login1.Session")]
impl LogindSession {
    fn set_locked_hint(&self, locked: bool) {
        self.0.hints.lock().unwrap().push(locked);
    }
}
struct Authority(Arc<AtomicBool>);
#[zbus::interface(name = "org.freedesktop.DBus")]
impl Authority {
    fn get_name_owner(&self, name: &str) -> zbus::fdo::Result<String> {
        if name == "org.freedesktop.DBus" && !self.0.load(Ordering::SeqCst) {
            return Err(zbus::fdo::Error::NameHasNoOwner(name.into()));
        }
        Ok("org.freedesktop.DBus".into())
    }
}
// Publish once during Builder::build so zbus has activated the object-server
// receiver before these isolated peers can send their very first message.
struct Ready;
#[zbus::interface(name = "org.lawn.TestReady")]
impl Ready {
    fn ping(&self) -> bool {
        true
    }
}
struct Fixture {
    main: MainLoop,
    _scene: Scene,
    session: Rc<SessionController>,
    host: Connection,
    peer: Connection,
    logind: Logind,
    owner: Arc<AtomicBool>,
}
impl Fixture {
    fn new(state: SessionState) -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let root = scene.root().add_child(Node::new("shield")).unwrap();
        let secure = SecureContainer::with_settings(
            root,
            main.event_loop(),
            std::path::PathBuf::from("/dev/null"),
        );
        let session = SessionController::new(Some(secure), None, state);
        session.set_outputs(vec![output("one", 0), output("two", 16)]);
        let logind = Logind::default();
        let owner = Arc::new(AtomicBool::new(true));
        let (host, peer) = async_io::block_on(async {
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            let peer = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name("org.freedesktop.DBus")
                .unwrap()
                .name("org.freedesktop.login1")
                .unwrap()
                .serve_at("/org/freedesktop/login1", logind.clone())
                .unwrap()
                .serve_at(
                    "/org/freedesktop/login1/session/auto",
                    LogindSession(logind.clone()),
                )
                .unwrap()
                .serve_at("/org/freedesktop/DBus", Authority(owner.clone()))
                .unwrap()
                .build()
                .await
                .unwrap();
            let host = Builder::authenticated_socket(b, guid)
                .unwrap()
                .p2p()
                .unique_name(":1.10")
                .unwrap()
                .serve_at("/org/lawn/TestReady", Ready)
                .unwrap()
                .build()
                .await
                .unwrap();
            (Connection::from_native(host), Connection::from_native(peer))
        });
        Self {
            main,
            _scene: scene,
            session,
            host,
            peer,
            logind,
            owner,
        }
    }
    #[track_caller]
    fn until(&self, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(6);
        while !done() {
            self.main.event_loop().dispatch().unwrap();
            thread::sleep(Duration::from_millis(1));
            assert!(Instant::now() < deadline, "peer event timeout");
        }
    }
    #[track_caller]
    fn wait<T>(&self, r: &mpsc::Receiver<T>) -> T {
        let mut got = None;
        self.until(|| {
            got = r.try_recv().ok();
            got.is_some()
        });
        got.unwrap()
    }
    fn call<B, R>(
        &self,
        path: &'static str,
        member: &'static str,
        body: B,
    ) -> mpsc::Receiver<Result<R, Error>>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
        R: for<'a> zbus::zvariant::DynamicDeserialize<'a> + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let peer = self.peer.clone();
        thread::spawn(move || {
            let r = async_io::block_on(peer.proxy(":1.10", path, SERVICE).call(member, &body));
            let _ = tx.send(r);
        });
        rx
    }
    fn prepare(&self, sleeping: bool) {
        async_io::block_on(self.peer.emit_signal(
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "PrepareForSleep",
            &(sleeping,),
        ))
        .unwrap();
    }
}
fn output(name: &str, x: i32) -> SecureOutput {
    SecureOutput {
        name: name.into(),
        bounds: Rect::new(x, 0, 16, 16),
        scale: 1.,
        primary: x == 0,
        pixel_size: Size::new(16, 16),
    }
}

#[test]
fn input_method_override_does_not_export_persistent_settings_service() {
    use lawn_compositor::{
        compositor::fence_watch::SurfaceDispatcher,
        core::{
            compositor_options::CompositorOptions,
            session_services_runtime::SessionServicesRuntime,
            wayland_initialization::{WaylandDependencies, WaylandInitialization},
        },
        display::display_manager::DisplayManager,
        input::{
            input_manager::InputManager, input_method_settings::InputMethodSettings, seat::Seat,
        },
        wm::window_manager::WindowManager,
    };
    let f = Fixture::new(SessionState::Active);
    let temp =
        lawn_toolkit::base::file::temporary_directory(&std::env::temp_dir(), "lawn-ime-owner-")
            .unwrap();
    std::fs::write(temp.path().join("fixture.desktop"), "[Desktop Entry]\nType=Application\nName=Fixture\nExec=/bin/true\nX-KDE-Wayland-VirtualKeyboard=true\n").unwrap();
    let set_method = || {
        let (tx, rx) = mpsc::channel();
        let peer = f.peer.clone();
        thread::spawn(move || {
            let result = async_io::block_on(
                peer.proxy(
                    ":1.10",
                    "/org/cutefish/InputMethod1",
                    "org.cutefish.InputMethod1",
                )
                .call::<_, bool>("setInputMethod", &("fixture.desktop",)),
            );
            tx.send(result).unwrap();
        });
        f.wait(&rx)
    };
    for (index, (args, configurable)) in [
        (&["lawn"][..], true),
        (&["lawn", "--no-drm"][..], false),
        (&["lawn", "--input-method=fixture.desktop"][..], false),
        (
            &["lawn", "--no-drm", "--input-method=fixture.desktop"][..],
            false,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let options = CompositorOptions::parse(args, false).unwrap();
        let path = temp.path().join(format!("compositor-{index}.conf"));
        let settings = Rc::new(InputMethodSettings::new(
            Some(path.clone()),
            vec![temp.path().to_owned()],
        ));
        let scene = Scene::default();
        let ev = f.main.event_loop();
        let tree = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
        let seat = Seat::new();
        let windows = WindowManager::new(tree.clone(), ev.clone(), Some(seat.clone()));
        let input = InputManager::new(seat.clone(), tree.clone(), ev.clone());
        let popup = scene.root().add_child(Node::new("ime-popup")).unwrap();
        let display = Rc::new(DisplayManager::default());
        let wayland = WaylandInitialization::new(WaylandDependencies {
            options: &options,
            event_loop: ev,
            compositor: &tree,
            seat: &seat,
            input: &input,
            window_manager: &windows,
            display_manager: &display,
            input_method_popup_layer: popup,
            input_method_settings: settings.clone(),
            dependency_bindir: temp.path(),
            portal_backend: &temp.path().join("portal"),
            packed_rgb10_shm: false,
        })
        .unwrap();
        let saver = ScreenSaverService::new(ev, f.session.clone(), None);
        let runtime =
            SessionServicesRuntime::new(ev, Some(f.host.clone()), temp.path(), false, false);
        runtime
            .bind(&wayland, &windows, &f.session, &tree, &saver)
            .unwrap();
        // Exercise the real service owner over its private D-Bus peer. No
        // Wayland listener or input-method process is ever started.
        if configurable {
            assert!(set_method().unwrap());
            assert_eq!(settings.input_method(), "fixture.desktop");
            assert!(path.is_file());
        } else {
            assert!(
                set_method().is_err(),
                "explicit input method override must not export selection settings"
            );
            assert!(settings.input_method().is_empty());
            assert!(!path.exists());
        }
        assert!(!wayland.restricted.input_method.launcher().is_running());
        runtime.stop();
        assert!(
            set_method().is_err(),
            "stopped settings service must be inert"
        );
        wayland.shutdown().unwrap();
    }
}

#[test]
fn screensaver_two_paths_two_outputs_and_rebuild_barrier() {
    let f = Fixture::new(SessionState::Active);
    let s = ScreenSaverService::new(f.main.event_loop(), f.session.clone(), Some(f.host.clone()));
    assert!(s.register_service());
    assert!(s.register_service());
    let dup = ScreenSaverService::new(f.main.event_loop(), f.session.clone(), Some(f.host.clone()));
    assert!(!dup.register_service());
    let changes = Rc::new(RefCell::new(vec![]));
    let c = changes.clone();
    let _local = s.active_changed.connect(move |b| c.borrow_mut().push(b));
    let mut signals = async_io::block_on(f.peer.subscribe(&lawn_toolkit::base::dbus::MatchRule {
        interface: SERVICE.into(),
        member: "ActiveChanged".into(),
        ..Default::default()
    }))
    .unwrap();
    let (tx, rx) = mpsc::channel();
    let _signals = f.peer.spawn(async move {
        use futures_lite::StreamExt;
        while let Some(Ok(m)) = signals.next().await {
            let _ = tx.send((
                m.header().path().unwrap().as_str().to_owned(),
                m.body().deserialize::<bool>().unwrap(),
            ));
        }
    });
    for p in PATHS {
        assert!(!f.wait(&f.call::<_, bool>(p, "GetActive", ())).unwrap());
    }
    let a = f.call::<_, ()>(PATHS[0], "Lock", ());
    let b = f.call::<_, ()>(PATHS[1], "Lock", ());
    f.until(|| f.session.state() == SessionState::Locking);
    let mut actual = vec![f.wait(&rx), f.wait(&rx)];
    actual.sort();
    let mut expected = PATHS.map(|p| (p.to_owned(), true));
    expected.sort();
    assert_eq!(actual, expected);
    f.session.set_outputs(vec![]);
    f.session.notify_frame_presented();
    assert!(matches!(a.try_recv(), Err(mpsc::TryRecvError::Empty)));
    f.session
        .set_outputs(vec![output("one", 0), output("two", 16)]);
    f.session.notify_output_presented("one");
    assert_eq!(f.session.state(), SessionState::Locking);
    assert!(a.try_recv().is_err());
    f.session.notify_output_presented("two");
    f.wait(&a).unwrap();
    f.wait(&b).unwrap();
    assert!(
        f.wait(&f.call::<_, bool>(PATHS[1], "GetActive", ()))
            .unwrap()
    );
    assert!(f.wait(&f.call::<_, ()>(PATHS[0], "Unlock", ())).is_err());
    assert_eq!(f.session.state(), SessionState::Locked);
    f.wait(&f.call::<_, ()>(PATHS[1], "Lock", ())).unwrap();
    assert_eq!(&*changes.borrow(), &[true]);
}
#[test]
fn screensaver_greeter_and_shutting_down_fail_pending() {
    let f = Fixture::new(SessionState::Login);
    let s = ScreenSaverService::new(f.main.event_loop(), f.session.clone(), Some(f.host.clone()));
    assert!(s.register_service());
    assert!(s.get_active());
    assert_eq!(
        f.wait(&f.call::<_, ()>(PATHS[0], "Lock", ()))
            .unwrap_err()
            .name,
        "org.freedesktop.DBus.Error.Failed"
    );
    assert_eq!(
        f.wait(&f.call::<_, u32>(PATHS[1], "Inhibit", ("app", "reason")))
            .unwrap_err()
            .name,
        "org.freedesktop.DBus.Error.NotSupported"
    );
    assert!(f.session.request_unlock());
    f.session.notify_frame_presented();
    let r = f.call::<_, ()>(PATHS[0], "Lock", ());
    f.until(|| f.session.state() == SessionState::Locking);
    drop(s);
    assert_eq!(
        f.wait(&r).unwrap_err().message,
        "Compositor is shutting down"
    );
}
#[test]
fn screensaver_cookies_and_already_departed_owner() {
    let f = Fixture::new(SessionState::Active);
    let s = ScreenSaverService::new(f.main.event_loop(), f.session.clone(), Some(f.host.clone()));
    assert!(s.register_service());
    let count = Rc::new(Cell::new(0));
    let (a, b) = (count.clone(), count.clone());
    s.set_inhibition(
        Some(Rc::new(move || a.set(a.get() + 1))),
        Some(Rc::new(move || b.set(b.get() - 1))),
    );
    let c = f
        .wait(&f.call::<_, u32>(PATHS[1], "Inhibit", ("app", "reason")))
        .unwrap();
    let d = f
        .wait(&f.call::<_, u32>(PATHS[0], "Inhibit", ("app", "reason")))
        .unwrap();
    assert!(c != 0 && c != d);
    assert_eq!(count.get(), 2);
    for (cookie, left) in [(u32::MAX, 2), (c, 1), (c, 1), (d, 0)] {
        f.wait(&f.call::<_, ()>(PATHS[1], "UnInhibit", (cookie,)))
            .unwrap();
        f.until(|| count.get() == left);
    }
    f.owner.store(false, Ordering::SeqCst);
    assert_ne!(
        f.wait(&f.call::<_, u32>(PATHS[1], "Inhibit", ("app", "video")))
            .unwrap(),
        0
    );
    f.until(|| count.get() == 0);
}
#[test]
fn sleep_inhibitor_wire_fd_released_only_after_all_outputs_and_reacquired() {
    let f = Fixture::new(SessionState::Active);
    let s = SleepLock::start_native(f.main.event_loop(), &f.session, f.host.clone()).unwrap();
    assert!(s.start(true));
    assert!(s.start(false));
    f.until(|| s.holds_inhibitor());
    assert_eq!(
        &f.logind.calls.lock().unwrap()[0],
        &[
            "sleep",
            "Cutefish",
            "Lock the screen before sleeping",
            "delay"
        ]
    );
    f.prepare(true);
    f.until(|| f.session.is_sleeping());
    assert_eq!(f.session.state(), SessionState::Locking);
    f.session.set_outputs(vec![]);
    f.session.notify_frame_presented();
    assert!(s.holds_inhibitor());
    f.session
        .set_outputs(vec![output("one", 0), output("two", 16)]);
    f.session.notify_output_presented("one");
    assert_eq!(
        rustix::io::read(&f.logind.readers.lock().unwrap()[0], &mut [0u8; 1]),
        Err(rustix::io::Errno::AGAIN)
    );
    assert!(f.logind.hints.lock().unwrap().is_empty());
    f.session.notify_output_presented("two");
    assert!(!s.holds_inhibitor());
    f.until(|| rustix::io::read(&f.logind.readers.lock().unwrap()[0], &mut [0u8; 1]) == Ok(0));
    f.until(|| f.logind.hints.lock().unwrap().as_slice() == [true]);
    f.prepare(false);
    f.until(|| s.holds_inhibitor());
    assert_eq!(f.logind.calls.lock().unwrap().len(), 2);
    assert!(f.session.request_unlock());
    assert_eq!(f.logind.hints.lock().unwrap().as_slice(), [true]);
    f.session.notify_frame_presented();
    f.until(|| f.logind.hints.lock().unwrap().as_slice() == [true, false]);
}
#[test]
fn sleep_inhibitor_waits_for_worker_and_lock_presentation() {
    use lawn_compositor::{
        backend::drm::{amdgpu_boost::AmdgpuBoost, gpu_boost_policy::GpuBoostPolicy},
        core::session_policies::GpuSleepPolicy,
    };
    let f = Fixture::new(SessionState::Active);
    let (release, wait) = mpsc::channel();
    let peak = Arc::new(AtomicBool::new(false));
    let held = peak.clone();
    let boost = AmdgpuBoost::new(f.main.event_loop(), move |raised| {
        if raised {
            held.store(true, Ordering::SeqCst);
            true
        } else {
            let accepted = wait.recv_timeout(Duration::from_secs(3)).is_ok();
            held.store(false, Ordering::SeqCst);
            accepted
        }
    })
    .unwrap();
    boost.set_active(true);
    boost.set_performance_profile(true);
    let policy = GpuSleepPolicy::new(&f.session);
    policy.set_boost(Some(&boost));
    let lock = SleepLock::new(f.main.event_loop(), f.session.clone(), Some(f.host.clone()));
    lock.set_display_preparation(
        Rc::new({
            let boost = Rc::downgrade(&boost);
            move || {
                boost
                    .upgrade()
                    .is_none_or(|boost| boost.sleep_release_confirmed())
            }
        }),
        &boost.sleep_release_changed,
    );
    assert!(lock.start(true));
    f.until(|| lock.holds_inhibitor());
    for _ in 0..GpuBoostPolicy::MIN_PRESSURE_SAMPLES {
        boost.observe_deadline_pressure(0, true);
        thread::sleep(Duration::from_millis(1));
    }
    f.until(|| peak.load(Ordering::SeqCst));
    f.prepare(true);
    f.until(|| f.session.is_sleeping());
    assert_eq!(f.session.state(), SessionState::Locking);
    f.session.notify_frame_presented();
    assert_eq!(f.session.state(), SessionState::Locked);
    // Lock presentation must finish without waiting on the GPU, but is not
    // itself sufficient to discard the delay fd.
    assert!(lock.holds_inhibitor());
    assert!(!boost.sleep_release_confirmed());
    release.send(()).unwrap();
    f.until(|| boost.sleep_release_confirmed() && !lock.holds_inhibitor());
    f.until(|| rustix::io::read(&f.logind.readers.lock().unwrap()[0], &mut [0u8; 1]) == Ok(0));
}

#[test]
fn display_preparation_timeout_never_bypasses_lock_or_survives_wake() {
    use lawn_toolkit::base::signal::Signal;
    let f = Fixture::new(SessionState::Active);
    let lock = SleepLock::new(f.main.event_loop(), f.session.clone(), Some(f.host.clone()));
    let ready = Rc::new(Cell::new(false));
    let changed = Signal::default();
    lock.set_display_preparation(
        Rc::new({
            let ready = ready.clone();
            move || ready.get()
        }),
        &changed,
    );
    assert!(lock.start(true));
    f.until(|| lock.holds_inhibitor());
    f.prepare(true);
    f.until(|| f.session.is_sleeping());
    assert_eq!(f.session.state(), SessionState::Locking);
    let end = Instant::now() + Duration::from_millis(1100);
    while Instant::now() < end {
        f.main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    assert!(
        lock.holds_inhibitor(),
        "timeout cannot substitute for lock presentation"
    );
    f.session.notify_frame_presented();
    assert!(!lock.holds_inhibitor());
    f.prepare(false);
    f.until(|| lock.holds_inhibitor());
    // The next sleep has its own preparation deadline, even though the screen
    // remains locked. A stale completion cannot release this new inhibitor.
    f.prepare(true);
    f.until(|| f.session.is_sleeping());
    changed.emit(());
    assert!(lock.holds_inhibitor());
    ready.set(true);
    changed.emit(());
    assert!(!lock.holds_inhibitor());
}

#[test]
fn sleep_greeter_marks_sleeping_and_releases_without_lock_or_hint() {
    let f = Fixture::new(SessionState::Login);
    let s = SleepLock::start_native(f.main.event_loop(), &f.session, f.host.clone()).unwrap();
    f.until(|| s.holds_inhibitor());
    assert_eq!(
        &f.logind.calls.lock().unwrap()[0][2],
        "Prepare the display before sleeping"
    );
    f.prepare(true);
    f.until(|| !s.holds_inhibitor());
    assert!(f.session.is_sleeping());
    assert_eq!(f.session.state(), SessionState::Login);
    f.prepare(false);
    f.until(|| s.holds_inhibitor());
    assert!(!f.session.is_sleeping());
    assert!(f.logind.hints.lock().unwrap().is_empty());
}
#[test]
fn power_key_uses_inhibitor_preserves_secure_input_and_filters_boundary_taps() {
    use lawn_compositor::{
        input::{event_sink::EventSink, types::Timestamp},
        session::power_button::PowerButton,
    };
    struct Sink(Cell<u32>);
    impl EventSink for Sink {
        fn on_key(&self, _: Timestamp, _: u32, _: bool) -> bool {
            self.0.set(self.0.get() + 1);
            true
        }
        fn on_secure_key(&self, _: Timestamp, _: u32, _: bool) -> bool {
            self.0.set(self.0.get() + 10);
            true
        }
    }
    let f = Fixture::new(SessionState::Active);
    let sink = Rc::new(Sink(Cell::new(0)));
    let now = Rc::new(Cell::new(Instant::now()));
    let n = now.clone();
    let clock_reads = Rc::new(Cell::new(0));
    let reads = clock_reads.clone();
    let button = PowerButton::with_clock(
        f.main.event_loop(),
        f.session.clone(),
        Some(sink.clone()),
        Some(f.host.clone()),
        Rc::new(move || {
            reads.set(reads.get() + 1);
            n.get()
        }),
    );
    assert!(button.on_key(0, 116, false));
    assert_eq!(sink.0.get(), 1);
    assert_eq!(f.session.state(), SessionState::Active);
    assert!(button.start());
    f.until(|| button.holds_inhibitor());
    assert_eq!(
        &f.logind.calls.lock().unwrap()[0],
        &[
            "handle-power-key",
            "Cutefish",
            "The power button locks the screen",
            "block"
        ]
    );
    assert!(button.on_secure_key(0, 116, false));
    assert!(button.on_key(0, 30, true));
    assert_eq!(sink.0.get(), 12);
    let initial = now.get();
    let previous_reads = clock_reads.get();
    f.prepare(false);
    f.until(|| clock_reads.get() > previous_reads);
    let tap = |ms| {
        now.set(initial + Duration::from_millis(ms));
        assert!(button.on_key(0, 116, true));
        assert!(button.on_key(0, 116, false));
    };
    tap(2000);
    assert_eq!(f.session.state(), SessionState::Active);
    tap(2500);
    assert_eq!(f.session.state(), SessionState::Active);
    tap(3001);
    assert_eq!(f.session.state(), SessionState::Locking);
    assert_eq!(sink.0.get(), 12);
}
#[test]
fn applications_quit_all_concurrent_wire_callers_share_window_result() {
    use lawn_compositor::{
        compositor::fence_watch::SurfaceDispatcher,
        session::applications_service as apps,
        wm::{
            quit_all::QuitAll,
            window_manager::{WindowInit, WindowManager},
        },
    };
    let f = Fixture::new(SessionState::Active);
    let tree =
        SurfaceDispatcher::with_surface_container(f.main.event_loop().clone(), f._scene.root());
    let manager = WindowManager::new(tree.clone(), f.main.event_loop().clone(), None);
    let closed = Rc::new(Cell::new(0));
    let c = closed.clone();
    let w = tree
        .mutate(|t| {
            let surf = t.create_surface();
            manager
                .create_window(
                    t,
                    Some(surf),
                    WindowInit {
                        title: "unit test".into(),
                        application_id: "private.mock".into(),
                        close_callback: Some(Rc::new(move || c.set(c.get() + 1))),
                        ..Default::default()
                    },
                )
                .unwrap()
        })
        .unwrap();
    let clock = Rc::new(Cell::new(0i64));
    let clock_read = clock.clone();
    let quit = QuitAll::new(&manager, Some(Rc::new(move || clock_read.get())));
    let ending = Rc::new(RefCell::new(vec![]));
    let ee = ending.clone();
    let service = apps::ApplicationsService::new(
        f.main.event_loop(),
        quit.clone(),
        tree.clone(),
        Some(Rc::new(move |b| ee.borrow_mut().push(b))),
        Some(f.host.clone()),
    );
    assert!(service.register_service());
    let call = || {
        let p = f.peer.clone();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(async_io::block_on(
                p.proxy(":1.10", apps::PATH, apps::SERVICE)
                    .call::<_, (String, String)>("QuitAll", &()),
            ));
        });
        rx
    };
    let a = call();
    let b = call();
    f.until(|| quit.is_running());
    for _ in 0..10 {
        f.main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(closed.get(), 1);
    clock.set(11_000);
    tree.mutate(|t| quit.update(t)).unwrap();
    for r in [a, b] {
        assert_eq!(
            f.wait(&r).unwrap(),
            ("unresponsive".into(), "private.mock".into())
        );
    }
    assert_eq!(ending.borrow().as_slice(), [true, false]);
    tree.mutate(|t| manager.destroy_window(t, &w)).unwrap();
    let success = call();
    assert_eq!(f.wait(&success).unwrap(), ("quit".into(), String::new()));
    assert_eq!(ending.borrow().as_slice(), [true, false, true]);
}
#[test]
fn debug_wire_describes_mock_window_and_never_enables_input_by_registration() {
    use lawn_compositor::{
        compositor::fence_watch::SurfaceDispatcher,
        session::window_debug_service as debug,
        wm::window_manager::{WindowInit, WindowManager},
    };
    use lawn_toolkit::base::json::Value;
    let f = Fixture::new(SessionState::Active);
    let tree =
        SurfaceDispatcher::with_surface_container(f.main.event_loop().clone(), f._scene.root());
    let manager = WindowManager::new(tree.clone(), f.main.event_loop().clone(), None);
    tree.mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 1280, 720)))
        .unwrap();
    let w = tree
        .mutate(|t| {
            let surf = t.create_surface();
            manager
                .create_window(
                    t,
                    Some(surf),
                    WindowInit {
                        title: "unit-test window".into(),
                        application_id: "unit.test".into(),
                        requested_size: Size::new(32, 24),
                        ..Default::default()
                    },
                )
                .unwrap()
        })
        .unwrap();
    let svc =
        debug::WindowDebugService::new(f.main.event_loop(), manager.clone(), Some(f.host.clone()));
    assert!(svc.register_service());
    svc.set_output_stats(Some(Rc::new(|| vec!["mock output only".into()])));
    macro_rules! call {
        ($method:expr,$args:expr,$ty:ty) => {{
            let peer = f.peer.clone();
            let args = $args;
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let _ = tx.send(async_io::block_on(
                    peer.proxy(":1.10", debug::PATH, debug::SERVICE)
                        .call::<_, $ty>($method, &args),
                ));
            });
            f.wait(&rx).unwrap()
        }};
    }
    assert!(call!("MoveWindow", (w.id(), 7i32, 9i32), bool));
    assert!(call!(
        "SetWindowBounds",
        (w.id(), 11i32, 17i32, 130i32, 64i32),
        bool
    ));
    assert!(!call!(
        "SetWindowBounds",
        (u64::MAX, 1i32, 2i32, 4i32, 8i32),
        bool
    ));
    let text = call!("ListWindows", (), String);
    let js = Value::parse(&text).unwrap();
    let window = &js.to_array()[0];
    assert_eq!(window["title"].as_str(""), "unit-test window");
    assert_eq!(window["id"].as_str(""), w.id().to_string());
    assert_eq!(window["appId"].as_str(""), "unit.test");
    assert!(text.contains("\"surfaces\":"));
    assert!(text.find("\"active\":").unwrap() < text.find("\"appId\":").unwrap());
    assert_eq!(call!("OutputStats", (), Vec<String>), ["mock output only"]);
    assert!(call!("MemoryStats", (), Vec<String>).is_empty());
    assert!(!call!("PointerMotion", (1., 2.), bool));
    assert!(!call!("PointerButton", (1u32, true), bool));
    assert!(!call!("Key", (1u32, false), bool));

    // The production diagnostics are read-only and use the current session
    // admission. Populate real hierarchy debt, not an injected stats callback.
    svc.set_read_only(true);
    let session = Rc::downgrade(&f.session);
    svc.set_window_read_admission(Some(Rc::new(move || {
        session
            .upgrade()
            .is_some_and(|s| !s.is_blocked() && !s.is_sleeping())
    })));
    let baseline = tree.read(|t| t.texture_upload_work());
    let debt = tree
        .mutate(|t| {
            let id = t.create_surface();
            for _ in 0..2 {
                t.surface_mut(id).unwrap().attach(None, Default::default());
                t.commit(id);
            }
            id
        })
        .unwrap();
    let work = tree.read(|t| t.texture_upload_work());
    assert_eq!(
        work.coalesced_applied_updates,
        baseline.coalesced_applied_updates + 1
    );
    assert_eq!(work.pending, baseline.pending + 1);
    let upload_stats = || {
        let peer = f.peer.clone();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(async_io::block_on(
                peer.proxy(":1.10", debug::PATH, debug::SERVICE)
                    .call::<_, std::collections::BTreeMap<String, u64>>("TextureUploadStats", &()),
            ));
        });
        f.wait(&rx)
    };
    let stats = upload_stats().unwrap();
    assert_eq!(stats.len(), 5);
    assert_eq!(stats["indexed_examined"], work.indexed_examined);
    assert_eq!(
        stats["copied_storage_transactions_accepted"],
        work.copied_storage_transactions_accepted
    );
    assert_eq!(stats["deferral_decisions"], work.deferral_decisions);
    assert_eq!(
        stats["coalesced_applied_updates"],
        work.coalesced_applied_updates
    );
    assert_eq!(stats["pending"], work.pending as u64);
    f.session.set_sleeping(true);
    assert_eq!(
        upload_stats().unwrap_err().name,
        "org.freedesktop.DBus.Error.AccessDenied"
    );
    f.session.set_sleeping(false);
    tree.mutate(|t| t.destroy_surface(debt)).unwrap();
    let live = upload_stats().unwrap();
    assert_eq!(live["pending"], baseline.pending as u64);
    assert_eq!(
        live["coalesced_applied_updates"],
        work.coalesced_applied_updates
    );
}
#[test]
fn sleep_during_login_unlock_relocks_on_next_turn_without_opening_barrier() {
    let f = Fixture::new(SessionState::Login);
    let lock = SleepLock::new(f.main.event_loop(), f.session.clone(), Some(f.host.clone()));
    assert!(lock.start(true));
    f.until(|| lock.holds_inhibitor());
    assert!(f.session.request_unlock());
    f.prepare(true);
    f.until(|| f.session.is_sleeping());
    assert_eq!(f.session.state(), SessionState::Unlocking);
    assert!(lock.holds_inhibitor());
    f.session.notify_frame_presented();
    assert_eq!(f.session.state(), SessionState::Active);
    f.until(|| f.session.state() == SessionState::Locking);
    assert!(lock.holds_inhibitor());
    f.session.notify_frame_presented();
    assert!(!lock.holds_inhibitor());
    assert_eq!(f.session.state(), SessionState::Locked);
}
#[test]
fn late_delay_reply_is_closed_while_sleeping_and_next_wake_retries() {
    let f = Fixture::new(SessionState::Active);
    let (release, hold) = async_channel::bounded(1);
    f.logind.delay.lock().unwrap().replace(hold);
    let s = SleepLock::new(f.main.event_loop(), f.session.clone(), Some(f.host.clone()));
    assert!(s.start(true));
    f.until(|| !f.logind.calls.lock().unwrap().is_empty());
    f.prepare(true);
    f.until(|| f.session.is_sleeping());
    assert_eq!(f.session.state(), SessionState::Locking);
    release.try_send(()).unwrap();
    f.until(|| {
        f.logind
            .readers
            .lock()
            .unwrap()
            .first()
            .is_some_and(|r| rustix::io::read(r, &mut [0u8; 1]) == Ok(0))
    });
    assert!(!s.holds_inhibitor());
    f.prepare(false);
    f.until(|| s.holds_inhibitor());
    assert_eq!(f.logind.calls.lock().unwrap().len(), 2);
}
#[test]
fn native_sleep_monitor_survives_unavailable_lock_owner() {
    use lawn_compositor::session::session_state::SessionObserver;
    struct Observer(Rc<SleepLock>, RefCell<Vec<(bool, bool)>>);
    impl SessionObserver for Observer {
        fn on_session_state_changed(&self, _: SessionState) {}
        fn on_session_sleeping_changed(&self, sleeping: bool) {
            self.1
                .borrow_mut()
                .push((sleeping, self.0.holds_inhibitor()));
        }
    }
    let f = Fixture::new(SessionState::Active);
    f.session.set_lock_available(false);
    let lock = SleepLock::start_native(f.main.event_loop(), &f.session, f.host.clone())
        .expect("ordinary native session must still follow logind without an auth owner");
    let observer = Rc::new(Observer(lock.clone(), RefCell::default()));
    let erased: Rc<dyn SessionObserver> = observer.clone();
    f.session.add_observer(&erased);
    f.until(|| lock.holds_inhibitor());
    assert_eq!(
        f.logind.calls.lock().unwrap()[0],
        [
            "sleep",
            "Cutefish",
            "Prepare the display before sleeping",
            "delay"
        ],
    );
    assert!(f.session.allows_capture());
    let epoch = f.session.transition_epoch();
    f.prepare(true);
    f.until(|| f.session.is_sleeping() && !lock.holds_inhibitor());
    assert_eq!(observer.1.borrow().as_slice(), &[(true, true)]);
    assert_ne!(f.session.transition_epoch(), epoch);
    assert_eq!(f.session.state(), SessionState::Active);
    assert!(!f.session.lock_available());
    assert!(!f.session.allows_capture());
    assert!(f.logind.hints.lock().unwrap().is_empty());
    f.until(|| rustix::io::read(&f.logind.readers.lock().unwrap()[0], &mut [0u8; 1]) == Ok(0));
    f.prepare(false);
    f.until(|| !f.session.is_sleeping() && lock.holds_inhibitor());
    assert_eq!(
        observer.1.borrow().as_slice(),
        &[(true, true), (false, false)]
    );
    assert_eq!(f.logind.calls.lock().unwrap().len(), 2);
    assert!(f.session.allows_capture());
    assert!(f.logind.hints.lock().unwrap().is_empty());
    drop(erased);
    drop(observer);
    drop(lock);
    f.until(|| rustix::io::read(&f.logind.readers.lock().unwrap()[1], &mut [0u8; 1]) == Ok(0));
}

#[test]
fn sleep_observers_see_delay_fd_before_greeter_is_allowed_to_sleep() {
    use lawn_compositor::session::session_state::SessionObserver;
    struct Recorder(Rc<SleepLock>, Cell<Option<bool>>);
    impl SessionObserver for Recorder {
        fn on_session_state_changed(&self, _: SessionState) {}
        fn on_session_sleeping_changed(&self, s: bool) {
            if s {
                self.1.set(Some(self.0.holds_inhibitor()));
            }
        }
    }
    let f = Fixture::new(SessionState::Login);
    let s = SleepLock::new(f.main.event_loop(), f.session.clone(), Some(f.host.clone()));
    let recorder = Rc::new(Recorder(s.clone(), Cell::new(None)));
    let observer: Rc<dyn SessionObserver> = recorder.clone();
    f.session.add_observer(&observer);
    assert!(s.start(false));
    f.until(|| s.holds_inhibitor());
    f.prepare(true);
    f.until(|| !s.holds_inhibitor());
    assert_eq!(recorder.1.get(), Some(true));
    assert_eq!(f.session.state(), SessionState::Login);
}
#[zbus::interface(name = "org.freedesktop.ScreenSaver")]
impl Collision {
    fn identity(&self) -> &str {
        "foreign object"
    }
}
struct Collision;
#[test]
fn partial_registration_rolls_back_only_its_own_objects_and_can_retry() {
    use lawn_toolkit::base::dbus::Object;
    let f = Fixture::new(SessionState::Active);
    let second = async_io::block_on(Object::publish(&f.host, PATHS[1], Collision)).unwrap();
    let s = ScreenSaverService::new(f.main.event_loop(), f.session.clone(), Some(f.host.clone()));
    assert!(!s.register_service());
    assert_eq!(
        f.wait(&f.call::<_, String>(PATHS[1], "Identity", ()))
            .unwrap(),
        "foreign object"
    );
    let first = async_io::block_on(Object::publish(&f.host, PATHS[0], Collision)).unwrap();
    async_io::block_on(first.unpublish()).unwrap();
    async_io::block_on(second.unpublish()).unwrap();
    assert!(s.register_service());
    assert!(
        !f.wait(&f.call::<_, bool>(PATHS[0], "GetActive", ()))
            .unwrap()
    );
}
#[test]
fn uninhibit_reply_precedes_release_hook_and_has_no_output_argument() {
    let f = Fixture::new(SessionState::Active);
    let s = ScreenSaverService::new(f.main.event_loop(), f.session.clone(), Some(f.host.clone()));
    assert!(s.register_service());
    let xml = async_io::block_on(f.peer.proxy(":1.10", PATHS[0], SERVICE).introspect()).unwrap();
    let body = xml
        .split("<method name=\"UnInhibit\">")
        .nth(1)
        .unwrap()
        .split("</method>")
        .next()
        .unwrap();
    assert!(body.contains("type=\"u\""));
    assert!(!body.contains("direction=\"out\""));
    type Waiter = mpsc::Receiver<Result<(), Error>>;
    let reply: Rc<RefCell<Option<Waiter>>> = Rc::default();
    let replied = Rc::new(Cell::new(false));
    let rx = reply.clone();
    let observed = replied.clone();
    s.set_inhibition(
        Some(Rc::new(|| {})),
        Some(Rc::new(move || {
            let receiver = rx.borrow_mut().take().unwrap();
            // The owner loop cannot continue until the peer actually receives
            // the D-Bus reply; a reply-after-release implementation fails here.
            let ok = matches!(receiver.recv_timeout(Duration::from_secs(2)), Ok(Ok(())));
            observed.set(ok);
        })),
    );
    let cookie = f
        .wait(&f.call::<_, u32>(PATHS[0], "Inhibit", ("test", "video")))
        .unwrap();
    reply.replace(Some(f.call::<_, ()>(PATHS[1], "UnInhibit", (cookie,))));
    f.until(|| replied.get());
}
