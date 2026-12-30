// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source CompositorShell keyboard, accelerators, terminal policy and session
// teardown. Real synthetic WM/Input/Seat; no real process/display/session bus.
use lawn_compositor::{
    accelerators::{actions::Action, delegate::AcceleratorDelegate, runtime::AuthKeyboardHooks},
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceId},
    core::{
        main_loop::MainLoop, shell_desks_runtime::ShellDesksRuntime, shell_interaction_runtime::*,
    },
    decoration::decoration_theme::Theme,
    input::{
        evdev_codes::*,
        event_sink::EventSink,
        input_manager::InputManager,
        keyboard::Keyboard,
        keyboard_delegate::{KeyboardDelegate, PressedKeys},
        keyboard_settings::KeyboardSettings,
        seat::Seat,
        types::{
            KeyRepeatSettings, KeyboardModifierLayout, KeyboardModifiers, ShortcutConvention,
            Timestamp,
        },
    },
    scene::scene::Scene,
    session::{
        session_controller::SessionController, session_state::SessionState,
        session_teardown::SessionTeardown,
    },
    wm::{
        types::WindowRole,
        window::Window,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::{
    dbus::Connection,
    geometry::{Rect, Size},
    uuid::Uuid,
};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};
#[derive(Default)]
struct Actions(RefCell<Vec<Action>>);
impl AcceleratorDelegate for Actions {
    fn invoke(&self, a: Action) {
        self.0.borrow_mut().push(a);
    }
    fn run_command(&self, _: &str) {
        panic!("never execute a command");
    }
}
#[derive(Default)]
struct Keys(RefCell<Vec<(u32, bool)>>);
impl KeyboardDelegate for Keys {
    fn can_accept_keyboard_events_for_surface(&self, _: SurfaceId) -> bool {
        true
    }
    fn on_keyboard_enter(&self, _: SurfaceId, _: &PressedKeys) {}
    fn on_keyboard_leave(&self, _: SurfaceId) {}
    fn on_keyboard_key(&self, _: Timestamp, k: u32, p: bool) -> u32 {
        self.0.borrow_mut().push((k, p));
        1
    }
    fn on_keyboard_modifiers(&self, _: KeyboardModifiers) {}
    fn on_key_repeat_settings_changed(&self, _: KeyRepeatSettings) {}
    fn on_keyboard_layout_updated(&self, _: &str) {}
}
impl EventSink for Keys {
    fn on_key(&self, _: Timestamp, k: u32, p: bool) -> bool {
        self.0.borrow_mut().push((k, p));
        true
    }
}
struct F {
    main: MainLoop,
    _scene: Scene,
    t: SurfaceDispatcher,
    m: Rc<WindowManager>,
    seat: Rc<Seat>,
    input: Rc<InputManager>,
    session: Rc<SessionController>,
    teardown: Rc<SessionTeardown>,
    _desks: ShellDesksRuntime,
    prior: Rc<dyn EventSink>,
    dir: PathBuf,
}
impl F {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let size = Size::new(1000, 800);
        scene.set_size(size);
        let t = SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let m = WindowManager::new(t.clone(), main.event_loop().clone(), Some(seat.clone()));
        let input = InputManager::new(seat.clone(), t.clone(), main.event_loop().clone());
        let teardown = SessionTeardown::new(t.clone(), &seat, &m, Some(&input));
        let session = SessionController::new(None, Some(teardown.clone()), SessionState::Active);
        seat.set_session_gate(Some(session.clone()));
        m.set_session_gate(Some(session.clone()));
        t.mutate(|tree| {
            m.set_output_bounds(tree, Rect::from(size));
            input.set_bounds(tree, size);
        })
        .unwrap();
        let theme = Rc::new(Theme::default());
        let desks = ShellDesksRuntime::attach(&m, &scene.root().reference(), &theme).unwrap();
        let sink: Rc<dyn EventSink> = m.clone();
        m.overview().set_next(Some(&sink));
        let prior: Rc<dyn EventSink> = m.overview().clone();
        input.set_event_sink(Some(&prior));
        let dir = std::env::temp_dir().join(format!("lawn-shell-interaction-{}", Uuid::generate()));
        fs::create_dir_all(&dir).unwrap();
        Self {
            main,
            _scene: scene,
            t,
            m,
            seat,
            input,
            session,
            teardown,
            _desks: desks,
            prior,
            dir,
        }
    }
    fn settings(&self) -> InteractionSettings {
        let p = self.dir.join("compositor.conf");
        let mut s = InteractionSettings::new(Some(p.clone()), Some(p.clone()));
        s.keyboard = KeyboardSettings::with_system_files(Some(p), &[] as &[PathBuf]);
        s
    }
    fn attach(
        &self,
        settings: InteractionSettings,
        hooks: InteractionHooks,
        bus: Option<Connection>,
    ) -> Rc<ShellInteractionRuntime> {
        ShellInteractionRuntime::attach(InteractionDependencies {
            event_loop: self.main.event_loop(),
            tree: self.t.clone(),
            manager: &self.m,
            input: &self.input,
            session: &self.session,
            teardown: &self.teardown,
            mode: InteractionMode::default(),
            settings,
            session_bus: bus,
            system_bus: None,
            hooks,
        })
        .unwrap()
    }
    fn window(&self, app: &str, pid: i64, x: i32) -> Rc<Window> {
        self.t
            .mutate(|t| {
                let surface = t.create_surface();
                let w = self
                    .m
                    .create_window(
                        t,
                        Some(surface),
                        WindowInit {
                            application_id: app.into(),
                            process_id: pid,
                            requested_size: Size::new(200, 160),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                w.set_bounds(t, Rect::new(x, 100, 200, 160));
                self.m.activation().activate(t, Some(&w));
                w
            })
            .unwrap()
    }
    fn key(&self, k: u32, p: bool) {
        self.t
            .mutate(|t| self.input.on_key(t, 1, k, p, KeyboardModifierLayout::Pc))
            .unwrap();
    }
    fn chord(&self, m: u32, k: u32) {
        self.key(m, true);
        self.key(k, true);
        self.key(k, false);
        self.key(m, false);
    }
    fn pump<T: Send + 'static>(&self, work: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let thread = std::thread::spawn(move || tx.send(work()).unwrap());
        let end = Instant::now() + Duration::from_secs(4);
        loop {
            match rx.try_recv() {
                Ok(v) => {
                    thread.join().unwrap();
                    return v;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => panic!("peer worker failed"),
                _ => (),
            };
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
impl Drop for F {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
#[test]
fn actual_owner_preserves_overview_keyboard_and_cancels_cycle_on_lock() {
    let f = F::new();
    let settings = f.settings();
    let k = settings.keyboard.clone();
    k.set_num_lock(true);
    assert!(!f.seat.client_xkb_tracker().num_lock());
    let actions = Rc::new(Actions::default());
    let secure = Rc::new(Keys::default());
    let repeat = Rc::new(RefCell::new(vec![]));
    let conventions = Rc::new(RefCell::new(vec![]));
    let abort = Rc::new(Cell::new(0));
    let reset = Rc::new(Cell::new(0));
    let a = abort.clone();
    let r = reset.clone();
    let rr = repeat.clone();
    let cc = conventions.clone();
    let owner = f.attach(
        settings,
        InteractionHooks {
            accelerator_delegate: Some(actions.clone()),
            auth_input: Some(secure.clone()),
            auth_keyboard: AuthKeyboardHooks {
                repeat: Some(Rc::new(move |v| rr.borrow_mut().push(v))),
                convention: Some(Rc::new(move |v| cc.borrow_mut().push(v))),
            },
            capture_abort: Some(Rc::new(move || a.set(a.get() + 1))),
            cursor_reset: Some(Rc::new(move || r.set(r.get() + 1))),
            ..Default::default()
        },
        None,
    );
    assert!(
        !f.seat.client_xkb_tracker().num_lock(),
        "no DRM must not restore saved NumLock"
    );
    k.set_num_lock(false);
    f.seat.set_num_lock(true);
    assert!(!k.num_lock(), "no DRM must not persist changed NumLock");
    k.set_repeat_delay(321);
    assert_eq!(
        repeat.borrow().last().unwrap().delay,
        Duration::from_millis(321)
    );
    k.set_shortcut_convention("pc");
    assert_eq!(conventions.borrow().last(), Some(&ShortcutConvention::Pc));
    assert_eq!(owner.services_registered, None);
    let filter: Rc<dyn EventSink> = owner.shortcuts.filter.clone();
    assert!(Rc::ptr_eq(&f.input.event_sink().unwrap(), &filter));
    let a = f.window("first", 101, 100);
    let b = f.window("second", 102, 400);
    // The real overview previously installed by the shell was not inserted twice.
    f.chord(KEY_LEFTMETA, KEY_TAB);
    assert!(f.m.overview().captures_input());
    f.chord(KEY_LEFTMETA, KEY_TAB);
    assert!(!f.m.overview().captures_input());
    f.t.mutate(|t| f.m.overview().exit_immediately(t)).unwrap();
    f.key(KEY_LEFTALT, true);
    f.key(KEY_TAB, true);
    f.key(KEY_TAB, false);
    assert!(owner.cycle.is_cycling());
    assert!(!owner.cycle.is_view_shown(), "no placeholder switcher");
    f.t.mutate(|t| assert!(f.session.request_lock_in_tree(t)))
        .unwrap();
    assert!(!owner.cycle.is_cycling());
    assert!(owner.screen_saver.get_active());
    assert!(f.seat.selection().is_isolated());
    assert!(f.seat.primary_selection().is_isolated());
    assert!(f.seat.focused_surface().is_none());
    assert_eq!((abort.get(), reset.get()), (1, 1));
    f.key(KEY_LEFTALT, false);
    f.t.mutate(|t| f.session.notify_frame_presented_in_tree(t))
        .unwrap();
    assert_eq!(f.session.state(), SessionState::Locked);
    f.key(KEY_A, true);
    f.key(KEY_A, false);
    assert!(secure.0.borrow().contains(&(KEY_A, true)));
    f.key(115, true);
    f.key(115, false);
    assert_eq!(*actions.0.borrow(), [Action::VolumeUp]);
    f.t.mutate(|t| {
        assert!(f.session.request_unlock_in_tree(t));
        f.session.notify_frame_presented_in_tree(t);
    })
    .unwrap();
    assert_eq!(f.session.state(), SessionState::Active);
    assert!(!owner.screen_saver.get_active());
    assert_eq!(reset.get(), 2);
    assert_eq!(f.m.activation().active_window().unwrap().id(), b.id());
    assert_ne!(a.id(), b.id());
    assert!(!f.seat.selection().is_isolated());
    // Actual configured Meta+L requests the synchronous same session transition.
    f.chord(KEY_LEFTMETA, KEY_L);
    assert_eq!(f.session.state(), SessionState::Locking);
    drop(owner);
    assert!(Rc::ptr_eq(&f.input.event_sink().unwrap(), &f.prior));
}
#[test]
fn terminal_policy_follows_borrowed_focus_not_active_window_and_command_binding_wins() {
    let f = F::new();
    let s = f.settings();
    let owner = f.attach(
        s,
        InteractionHooks {
            accelerator_delegate: Some(Rc::new(Actions::default())),
            binds_command: Some(Rc::new(|pid| pid == 333)),
            ..Default::default()
        },
        None,
    );
    let normal = f.window("reader", 111, 100);
    let terminal = f.window("cutefish-terminal", 222, 400);
    let bound = f.window("cutefish-terminal", 333, 700);
    let keys = Rc::new(Keys::default());
    let _keyboard =
        f.t.mutate(|t| Keyboard::new(t, &f.seat, keys.clone()))
            .unwrap();
    f.t.mutate(|t| f.m.activation().activate(t, Some(&normal)))
        .unwrap();
    assert!(!owner.terminal_focused());
    f.chord(KEY_LEFTALT, KEY_C);
    assert_eq!(
        keys.0.take(),
        [
            (KEY_LEFTCTRL, true),
            (KEY_C, true),
            (KEY_C, false),
            (KEY_LEFTCTRL, false)
        ]
    );
    f.t.mutate(|t| f.m.activation().activate(t, Some(&terminal)))
        .unwrap();
    assert!(owner.terminal_focused());
    f.chord(KEY_LEFTALT, KEY_C);
    assert_eq!(
        keys.0.take(),
        [
            (KEY_LEFTCTRL, true),
            (KEY_LEFTSHIFT, true),
            (KEY_C, true),
            (KEY_C, false),
            (KEY_LEFTSHIFT, false),
            (KEY_LEFTCTRL, false)
        ]
    );
    f.m.send_paste();
    assert_eq!(
        keys.0.take(),
        [
            (KEY_LEFTCTRL, true),
            (KEY_LEFTSHIFT, true),
            (KEY_V, true),
            (KEY_V, false),
            (KEY_LEFTSHIFT, false),
            (KEY_LEFTCTRL, false)
        ]
    );
    f.t.mutate(|t| f.m.activation().activate(t, Some(&bound)))
        .unwrap();
    assert!(owner.binds_command_key());
    assert!(!owner.terminal_focused());
    f.chord(KEY_LEFTALT, KEY_C);
    assert_eq!(
        keys.0.take(),
        [
            (KEY_LEFTCTRL, true),
            (KEY_C, true),
            (KEY_C, false),
            (KEY_LEFTCTRL, false)
        ]
    );
    let picker = f.window("picker", 444, 350);
    f.t.mutate(|t| {
        picker.set_role(t, WindowRole::Picker);
        f.m.activation().activate(t, Some(&terminal));
        f.m.set_keyboard_grab(t, &picker);
    })
    .unwrap();
    assert_eq!(
        f.m.activation().active_window().unwrap().id(),
        terminal.id()
    );
    assert_eq!(owner.focused_window().unwrap().id(), picker.id());
    assert!(!owner.terminal_focused());
    f.chord(KEY_LEFTALT, KEY_C);
    assert_eq!(
        keys.0.take(),
        [
            (KEY_LEFTCTRL, true),
            (KEY_C, true),
            (KEY_C, false),
            (KEY_LEFTCTRL, false)
        ]
    );
    f.t.mutate(|t| f.m.release_keyboard_grab(t)).unwrap();
    assert!(owner.terminal_focused());
}
#[test]
fn no_drm_exports_only_original_services_and_process_actions_use_app_runtime_peer() {
    let f = F::new();
    let (server, client) = async_io::block_on(async {
        use zbus::{
            Guid,
            connection::{Builder, socket::Channel},
        };
        let (a, b) = Channel::pair();
        let guid = Guid::generate();
        let server = Builder::authenticated_socket(a, guid.clone())
            .unwrap()
            .p2p()
            .unique_name(":1.10")
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = Builder::authenticated_socket(b, guid)
            .unwrap()
            .p2p()
            .unique_name(":1.11")
            .unwrap()
            .build()
            .await
            .unwrap();
        (
            Connection::from_native(server),
            Connection::from_native(client),
        )
    });
    let settings = f.settings();
    settings.keyboard.set_shortcut_convention("pc");
    let owner = f.attach(settings, InteractionHooks::default(), Some(server));
    assert_eq!(owner.services_registered, Some(true));
    let c = client.clone();
    let result = f.pump(move || {
        async_io::block_on(async {
            let srv = ":1.10";
            let k = c
                .proxy(
                    srv,
                    "/ru/medusium/lawn/Keyboard",
                    "ru.medusium.lawn.Keyboard1",
                )
                .introspect()
                .await;
            let shortcuts = c
                .proxy(srv, "/org/cutefish/Shortcuts1", "org.cutefish.Shortcuts1")
                .introspect()
                .await
                .unwrap();
            let corners = c
                .proxy(srv, "/org/cutefish/HotCorners1", "org.cutefish.HotCorners1")
                .introspect()
                .await
                .unwrap();
            let screensaver = c
                .proxy(srv, "/ScreenSaver", "org.freedesktop.ScreenSaver")
                .introspect()
                .await
                .unwrap();
            (
                !k.as_ref()
                    .is_ok_and(|x| x.contains("ru.medusium.lawn.Keyboard1")),
                shortcuts.contains("org.cutefish.Shortcuts1"),
                corners.contains("org.cutefish.HotCorners1"),
                screensaver.contains("GetActive"),
            )
        })
    });
    assert_eq!(result, (true, true, true, true));
    let mut stream = zbus::MessageStream::from(client.native());
    let w = f.window("controlled", 7654321, 100);
    f.m.force_quit(&w);
    // Existing native AppRuntime method body, unsigned PID; no process is
    // actually signalled by this test (window has no real client kill callback).
    use futures_lite::StreamExt;
    let msg = async_io::block_on(async {
        futures_lite::future::race(
            async {
                loop {
                    let m = stream.next().await?.ok()?;
                    if m.header()
                        .member()
                        .is_some_and(|s| s.as_str() == "forceQuitByPid")
                    {
                        return Some(m);
                    }
                }
            },
            async {
                async_io::Timer::after(Duration::from_secs(3)).await;
                None
            },
        )
        .await
    })
    .unwrap();
    assert_eq!(msg.body().deserialize::<u32>().unwrap(), 7654321);
    let h = msg.header();
    assert_eq!(h.destination().unwrap().as_str(), "org.cutefish.AppRuntime");
    assert_eq!(h.path().unwrap().as_str(), "/AppRuntime");
    assert!(
        msg.primary_header()
            .flags()
            .contains(zbus::message::Flags::NoReplyExpected)
    );
    // The ordinary quit path closes the synthetic window and only delegates
    // the PID when no application window remains after its grace period.
    let w = f.window("controlled-quit", 7654322, 400);
    let weak = Rc::downgrade(&w);
    let m = Rc::downgrade(&f.m);
    let tree = f.t.clone();
    w.set_close_callback(Some(Rc::new(move || {
        let weak = weak.clone();
        let m = m.clone();
        tree.mutate_when_idle(move |t| {
            if let (Some(w), Some(m)) = (weak.upgrade(), m.upgrade()) {
                m.destroy_window(t, &w);
            }
        });
    })));
    f.m.set_quit_grace_period(Duration::from_millis(1));
    f.t.mutate(|t| f.m.quit_application(t, Some(&w))).unwrap();
    let end = Instant::now() + Duration::from_secs(2);
    while f.m.has_window(&w) {
        f.main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < end);
    }
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(2));
        f.main.event_loop().dispatch().unwrap();
    }
    let m = async_io::block_on(futures_lite::future::race(
        async {
            loop {
                let m = stream.next().await?.ok()?;
                if m.header()
                    .member()
                    .is_some_and(|v| v.as_str() == "quitByPid")
                {
                    return Some(m);
                }
            }
        },
        async {
            async_io::Timer::after(Duration::from_secs(2)).await;
            None
        },
    ))
    .unwrap();
    assert_eq!(m.body().deserialize::<u32>().unwrap(), 7654322);
    assert!(
        m.primary_header()
            .flags()
            .contains(zbus::message::Flags::NoReplyExpected)
    );
    drop(owner);
}

#[test]
fn supplied_system_bus_layout_share_is_exactly_gated_and_never_uses_live_bus() {
    use std::sync::{Arc, Mutex};
    struct DisplayManager(Arc<Mutex<Vec<String>>>);
    #[zbus::interface(name = "org.cutefish.DisplayManager")]
    impl DisplayManager {
        #[zbus(name = "SetKeyboardLayout")]
        fn set_keyboard_layout(&self, layout: String) {
            self.0.lock().unwrap().push(layout);
        }
    }
    for no_drm in [true, false] {
        let f = F::new();
        let seen = Arc::new(Mutex::new(vec![]));
        let rows = seen.clone();
        let bus = async_io::block_on(async move {
            use zbus::{
                Guid,
                connection::{Builder, socket::Channel},
            };
            let (a, b) = Channel::pair();
            let g = Guid::generate();
            let s = Builder::authenticated_socket(a, g.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.10")
                .unwrap()
                .build()
                .await
                .unwrap();
            let c = Builder::authenticated_socket(b, g)
                .unwrap()
                .p2p()
                .unique_name(":1.11")
                .unwrap()
                .serve_at("/org/cutefish/DisplayManager", DisplayManager(rows))
                .unwrap()
                .build()
                .await
                .unwrap();
            (Connection::from_native(s), Connection::from_native(c))
        });
        let settings = f.settings();
        let k = settings.keyboard.clone();
        k.attach_seat_layouts(&f.seat);
        assert!(k.set_layouts(&["us".into(), "de".into()]));
        k.set_num_lock(true);
        let rt = ShellInteractionRuntime::attach(InteractionDependencies {
            event_loop: f.main.event_loop(),
            tree: f.t.clone(),
            manager: &f.m,
            input: &f.input,
            session: &f.session,
            teardown: &f.teardown,
            mode: InteractionMode {
                login: false,
                no_drm,
            },
            settings,
            session_bus: None,
            system_bus: Some(bus.0),
            hooks: Default::default(),
        })
        .unwrap();
        assert_eq!(f.seat.client_xkb_tracker().num_lock(), !no_drm);
        if !no_drm {
            let end = Instant::now() + Duration::from_secs(2);
            while seen.lock().unwrap().is_empty() {
                f.main.event_loop().dispatch().unwrap();
                assert!(Instant::now() < end);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(*seen.lock().unwrap(), ["us"]);
        }
        k.cycle_layout();
        if !no_drm {
            let end = Instant::now() + Duration::from_secs(2);
            while seen.lock().unwrap().len() < 2 {
                f.main.event_loop().dispatch().unwrap();
                assert!(Instant::now() < end);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(*seen.lock().unwrap(), ["us", "de"]);
        } else {
            for _ in 0..10 {
                f.main.event_loop().dispatch().unwrap();
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(seen.lock().unwrap().is_empty());
        }
        drop(rt);
        drop(bus.1);
    }
}
