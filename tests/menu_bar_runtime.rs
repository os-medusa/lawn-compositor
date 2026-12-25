// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::scene::Scene,
    shell::common::{
        applications::RegistryApplications, process_info::ProcessCommand,
        task_manager::TaskManager, wm_task_windows::WmTaskWindows,
    },
    wm::{
        window::Window,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::{
    application_registry::ApplicationRegistry,
    geometry::{Rect, Size},
};
use std::{
    cell::RefCell,
    fs,
    path::PathBuf,
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
struct Fixture {
    main: MainLoop,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    _scene: Scene,
    path: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "lawn-task-model-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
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
        let f = Self {
            main,
            dispatcher,
            manager,
            _scene: scene,
            path,
        };
        f.editor("Editor");
        fs::write(
            f.path.join("org.example.Viewer.desktop"),
            "[Desktop Entry]\nType=Application\nName=Viewer\nExec=viewer\n",
        )
        .unwrap();
        f
    }
    fn editor(&self, name: &str) {
        fs::write(self.path.join("org.example.Editor.desktop"),format!("[Desktop Entry]\nType=Application\nName={name}\nExec=editor\nIcon=editor\nStartupWMClass=editor-window\n")).unwrap();
    }
    fn tasks(&self) -> Rc<TaskManager> {
        let registry =
            ApplicationRegistry::create(self.main.event_loop(), vec![self.path.clone()], vec![]);
        let apps = RegistryApplications::with_registry(self.main.event_loop(), registry, vec![]);
        let windows = self
            .dispatcher
            .mutate(|t| WmTaskWindows::new(t, self.manager.clone()))
            .unwrap();
        TaskManager::new(
            windows,
            apps,
            Some(Rc::new(|pid| {
                if pid == 200 {
                    ProcessCommand {
                        program: "/usr/bin/org.example.Editor".into(),
                        name: "org.example.Editor".into(),
                    }
                } else {
                    ProcessCommand::default()
                }
            })),
            Some(Rc::new(|pid| match pid {
                105 => 101,
                101 => 100,
                _ => 0,
            })),
        )
    }
    fn open(&self, t: &mut SurfaceHierarchy, app: &str, title: &str, pid: i64) -> Rc<Window> {
        let s = t.create_surface();
        self.manager
            .create_window(
                t,
                Some(s),
                WindowInit {
                    requested_size: Size::new(200, 100),
                    application_id: app.into(),
                    title: title.into(),
                    process_id: pid,
                    ..Default::default()
                },
            )
            .unwrap()
    }
    fn until(&self, condition: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !condition() {
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(2));
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
use lawn_compositor::{
    compositor::{
        menu_model::{MenuItem, MenuModel, MenuSignals},
        shm_pool::ShmPool,
        surface::SurfaceBuffer,
    },
    render::texture::PixelFormat,
    shell::menubar::{
        app_menus_model::Kind,
        menu_bar_runtime::{HEIGHT, MenuBarRuntime},
    },
    wm::{
        status_items::{StatusItem, StatusItemClient},
        types::{FocusPolicy, WindowRole},
    },
};
use lawn_toolkit::{
    base::{geometry::Point, region::Region},
    ui::{
        geometry::{Color, PointF, RectF},
        theme::Theme,
    },
};
use std::{collections::BTreeMap, fs::File};
fn buffer(w: i32, h: i32) -> Rc<dyn SurfaceBuffer> {
    let bytes = w * h * 4;
    let file = File::from(
        rustix::fs::memfd_create("lawn-real-menubar-buffer", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap(),
    );
    file.set_len(bytes as u64).unwrap();
    let pool = ShmPool::create(file.into(), bytes).unwrap();
    Rc::new(
        pool.create_buffer(Size::new(w, h), 0, w * 4, PixelFormat::Bgrx8888)
            .unwrap(),
    )
}
struct Native {
    items: BTreeMap<i32, MenuItem>,
    signals: MenuSignals,
}
impl MenuModel for Native {
    fn item(&self, id: i32) -> Option<MenuItem> {
        self.items.get(&id).cloned()
    }
    fn refresh(&self, _: i32) {}
    fn prepare(&self, _: i32) {}
    fn opened(&self, _: i32) {}
    fn closed(&self, _: i32) {}
    fn activate(&self, _: i32) {}
    fn signals(&self) -> &MenuSignals {
        &self.signals
    }
}
#[test]
fn runtime_owns_actual_panel_and_source_status_items_native_menu_and_material() {
    let f = Fixture::new();
    let tasks = f.tasks();
    f.until(|| tasks.is_ready());
    let shell_conf = f.path.join("shell.conf");
    fs::write(&shell_conf, "[MenuBar]\n").unwrap();
    let bar = f
        .dispatcher
        .mutate(|t| {
            MenuBarRuntime::new(
                t,
                f.main.event_loop(),
                f.dispatcher.clone(),
                f.manager.clone(),
                tasks.clone(),
                100,
                None,
                shell_conf,
                None,
                Theme::default(),
            )
            .unwrap()
        })
        .unwrap();
    assert_eq!(bar.geometry(), Rect::new(0, 0, 1000, HEIGHT));
    assert_eq!(f.manager.work_area(), Rect::new(0, 32, 1000, 768));
    let root = bar.surface().unwrap();
    assert_eq!(f.manager.status_items().bar_surface(), Some(root));
    assert_eq!(f.manager.status_items().height(), 32);
    assert_eq!(f.manager.status_items().max_width(), 333);
    // Test-supplied native SHM from the renderer fixture, not an embedded GPUI surrogate.
    f.dispatcher
        .mutate(|t| {
            let b = buffer(1000, HEIGHT);
            let damage = Region::from(Rect::new(0, 0, 1000, HEIGHT));
            bar.with_window_mut(|w| w.set_buffer(t, b, &damage));
        })
        .unwrap();
    let window = bar.with_window(|w| w.window()).unwrap().unwrap();
    assert_eq!(window.role(), WindowRole::Panel);
    assert_eq!(window.focus_policy(), FocusPolicy::NoFocus);
    assert_eq!(f.manager.activation().active_window().map(|w| w.id()), None);
    let configured = Rc::new(RefCell::new(Vec::new()));
    let cfg = configured.clone();
    let item = f
        .dispatcher
        .mutate(|t| {
            let s = t.create_surface();
            let i = StatusItem::new(
                t,
                f.manager.status_items(),
                s,
                "synthetic-item".into(),
                StatusItemClient {
                    configure: Some(Rc::new(move |h, m| {
                        cfg.borrow_mut().push((h, m));
                        8 + cfg.borrow().len() as u32
                    })),
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(i.acknowledge_configure(9));
            t.surface_mut(s)
                .unwrap()
                .attach(Some(&buffer(37, 32)), Point::default());
            t.commit(s);
            i
        })
        .unwrap();
    assert_eq!(&*configured.borrow(), &[(32, 333)]);
    assert_eq!(bar.status_items().preferred_width(), 43.);
    f.dispatcher
        .mutate(|t| {
            bar.place_status_items(t, PointF { x: 300.25, y: 0. }, 32.);
            t.commit(root);
        })
        .unwrap();
    assert_eq!(item.screen_rect(), Rect::new(303, 0, 37, 32));
    let menu = Rc::new(Native {
        items: BTreeMap::from([
            (
                0,
                MenuItem {
                    children: vec![1],
                    children_loaded: true,
                    ..Default::default()
                },
            ),
            (
                1,
                MenuItem {
                    id: 1,
                    parent: 0,
                    label: "_File".into(),
                    has_submenu: true,
                    children_loaded: true,
                    ..Default::default()
                },
            ),
        ]),
        signals: Default::default(),
    });
    let app = f
        .dispatcher
        .mutate(|t| {
            let w = f.open(t, "org.example.Editor", "Draft", 42);
            let s = w.root_surface().unwrap();
            t.surface_mut(s)
                .unwrap()
                .attach(Some(&buffer(200, 100)), Point::default());
            t.commit(s);
            t.set_main_menu(s, Some(menu.clone()));
            tasks.task_windows().activate(t, w.id());
            w
        })
        .unwrap();
    f.until(|| {
        bar.app_menus()
            .rows()
            .iter()
            .any(|r| r.kind == Kind::Menu && r.id == 1)
    });
    assert_eq!(bar.app_menus().rows()[0].kind, Kind::User);
    bar.backdrop().set_color(Color::rgb(0xf0f0f0));
    bar.menu_bar().set_background_shown(true);
    bar.menu_bar().set_background_tone("dark");
    bar.menu_bar().set_background_opacity(20);
    assert_eq!(bar.look().fill, Color::rgb(0x1e1e1e).with_alpha(0.2));
    assert!(!bar.look().light_contents);
    let rect = || {
        f.dispatcher
            .read(|t| t.surface(root).unwrap().background_blur_rect())
    };
    assert_eq!(rect(), Rect::new(0, 0, 1000, 32));
    bar.menu_bar().set_background_gradient(true);
    assert_eq!(
        bar.look().gradient,
        Some(Color::rgb(0x1e1e1e).with_alpha(0.2))
    );
    assert_eq!(bar.look().fill.a, 0);
    assert!(rect().is_empty());
    f.dispatcher
        .mutate(|t| {
            bar.set_interactive_plate(
                t,
                RectF {
                    x: 35.25,
                    y: 4.,
                    width: 83.5,
                    height: 24.,
                },
            )
        })
        .unwrap();
    assert_eq!(rect(), Rect::new(35, 4, 84, 24));
    f.dispatcher.mutate(|t| app.maximize(t)).unwrap();
    assert!(bar.look().maximized);
    assert_eq!(bar.look().fill, Color::rgb(0));
    assert!(bar.look().light_contents && rect().is_empty());
    f.dispatcher.mutate(|t| app.restore(t)).unwrap();
    assert!(!bar.look().maximized);
    assert!(bar.look().gradient.is_some());
    assert_eq!(rect(), Rect::new(35, 4, 84, 24));
    f.dispatcher
        .mutate(|t| {
            f.manager
                .set_output_bounds(t, Rect::new(100, 50, 1200, 900))
        })
        .unwrap();
    assert_eq!(bar.geometry(), Rect::new(100, 50, 1200, 32));
    assert_eq!(f.manager.status_items().bar_origin(), Point::new(100, 50));
    assert_eq!(f.manager.status_items().max_width(), 400);
    assert_eq!(&*configured.borrow(), &[(32, 333), (32, 400)]);
    drop(bar);
    assert_eq!(f.manager.status_items().bar_surface(), None);
    assert_eq!(f.manager.work_area(), Rect::new(100, 50, 1200, 900));
    assert!(!item.is_placed());
}
#[test]
fn runtime_binds_injected_peer_to_actual_task_menus_and_settings_wire() {
    use lawn_compositor::{
        compositor::surface::MenuAddress,
        shell::menubar::dbus_menu::{Layout, Properties},
    };
    use lawn_toolkit::base::dbus::Connection;
    use std::sync::mpsc;
    use zbus::zvariant::{OwnedValue, Structure, Value};
    struct Ready;
    #[zbus::interface(name = "org.lawn.Ready")]
    impl Ready {
        fn ping(&self) -> bool {
            true
        }
    }
    struct Authority;
    #[zbus::interface(name = "org.freedesktop.DBus")]
    impl Authority {
        fn list_names(&self) -> Vec<String> {
            vec![]
        }
        fn get_name_owner(&self, n: String) -> zbus::fdo::Result<String> {
            if n == ":1.20" {
                Ok(n)
            } else {
                Err(zbus::fdo::Error::NameHasNoOwner(n))
            }
        }
    }
    struct Export;
    #[zbus::interface(name = "com.canonical.dbusmenu")]
    impl Export {
        fn get_layout(&self, id: i32, _depth: i32, _prop: Vec<String>) -> (u32, Layout) {
            let children = if id == 0 {
                vec![
                    OwnedValue::try_from(Structure::from((
                        10i32,
                        Properties::from([
                            (
                                "label".into(),
                                OwnedValue::try_from(Value::from("_File")).unwrap(),
                            ),
                            (
                                "children-display".into(),
                                OwnedValue::try_from(Value::from("submenu")).unwrap(),
                            ),
                        ]),
                        Vec::<OwnedValue>::new(),
                    )))
                    .unwrap(),
                ]
            } else {
                vec![]
            };
            (1, (id, Properties::new(), children))
        }
        fn about_to_show(&self, _id: i32) -> bool {
            false
        }
    }
    let (client, exporter) = async_io::block_on(async {
        use zbus::{
            Guid,
            connection::{Builder, socket::Channel},
        };
        let (a, b) = Channel::pair();
        let guid = Guid::generate();
        let c = Builder::authenticated_socket(a, guid.clone())
            .unwrap()
            .p2p()
            .unique_name(":1.10")
            .unwrap()
            .serve_at("/org/lawn/Ready", Ready)
            .unwrap()
            .build()
            .await
            .unwrap();
        let e = Builder::authenticated_socket(b, guid)
            .unwrap()
            .p2p()
            .unique_name(":1.20")
            .unwrap()
            .serve_at("/MenuBar", Export)
            .unwrap()
            .serve_at("/org/freedesktop/DBus", Authority)
            .unwrap()
            .build()
            .await
            .unwrap();
        (Connection::from_native(c), Connection::from_native(e))
    });
    let ping = async_io::block_on(exporter.native().call_method(
        Some(":1.10"),
        "/org/lawn/Ready",
        Some("org.lawn.Ready"),
        "Ping",
        &(),
    ))
    .unwrap();
    assert!(ping.body().deserialize::<bool>().unwrap());
    let f = Fixture::new();
    let tasks = f.tasks();
    f.until(|| tasks.is_ready());
    let bar = f
        .dispatcher
        .mutate(|t| {
            MenuBarRuntime::new(
                t,
                f.main.event_loop(),
                f.dispatcher.clone(),
                f.manager.clone(),
                tasks.clone(),
                101,
                Some(client),
                f.path.join("shell.conf"),
                None,
                Theme::default(),
            )
            .unwrap()
        })
        .unwrap();
    assert!(bar.register_services());
    assert!(bar.register_services());
    let _editor = f
        .dispatcher
        .mutate(|t| {
            let editor = f.open(t, "org.example.Editor", "Draft", 42);
            let s = editor.root_surface().unwrap();
            let source = t.surface_mut(s).unwrap().add_menu_source();
            t.set_menu_address(
                s,
                source,
                MenuAddress {
                    service: ":1.20".into(),
                    path: "/MenuBar".into(),
                },
            );
            tasks.task_windows().activate(t, editor.id());
            editor
        })
        .unwrap();
    f.until(|| {
        bar.app_menus()
            .rows()
            .iter()
            .any(|r| r.id == 10 && r.title == "File")
    });
    let active = Rc::new(RefCell::new(Vec::new()));
    let a = active.clone();
    let _sub = bar
        .app_menus()
        .activation_requested
        .connect(move |row| a.borrow_mut().push(row));
    async_io::block_on(exporter.emit_signal(
        "/MenuBar",
        "com.canonical.dbusmenu",
        "ItemActivationRequested",
        &(10i32, 0u32),
    ))
    .unwrap();
    f.until(|| !active.borrow().is_empty());
    assert_eq!(&*active.borrow(), &[2]);
    let p = exporter.proxy(":1.10", "/MenuBar", "org.cutefish.MenuBar");
    let (tx, rx) = mpsc::channel();
    let worker = thread::spawn(move || {
        tx.send(async_io::block_on(
            p.call::<_, ()>("setBackgroundShown", &(true,)),
        ))
        .unwrap()
    });
    f.until(|| bar.menu_bar().is_background_shown());
    let ack = std::cell::Cell::new(false);
    f.until(|| {
        if let Ok(r) = rx.try_recv() {
            r.unwrap();
            ack.set(true);
            true
        } else {
            ack.get()
        }
    });
    worker.join().unwrap();
    assert!(bar.menu_bar().is_background_shown());
}
#[test]
fn runtime_follows_primary_named_virtual_output_and_releases_previous_zone() {
    use lawn_compositor::{
        backend::headless::headless_backend::HeadlessBackend,
        compositor::output::Output,
        display::{display_manager::DisplayManager, display_runtime::initialize_virtual},
        input::input_manager::InputManager,
    };
    let f = Fixture::new();
    let tasks = f.tasks();
    f.until(|| tasks.is_ready());
    let display = Rc::new(DisplayManager::default());
    let input = InputManager::new(
        f.manager.seat().unwrap(),
        f.dispatcher.clone(),
        f.main.event_loop().clone(),
    );
    let backend = HeadlessBackend::new(f.dispatcher.clone(), f.main.event_loop(), 2);
    let mut first = Output::default();
    let extra = backend.create_outputs(&mut first);
    let mut models = vec![first];
    models.extend(extra);
    models[1].position = Point::new(1920, 0);
    f.dispatcher
        .mutate(|t| {
            f.manager.set_display_manager(t, Some(&display));
            f.manager.set_output_bounds(t, Rect::new(0, 0, 3840, 1080));
            assert!(initialize_virtual(
                &display,
                &mut models,
                "lawn-menubar-runtime-outputs",
                &[],
                t,
                &input
            ));
        })
        .unwrap();
    let bar = f
        .dispatcher
        .mutate(|t| {
            MenuBarRuntime::new(
                t,
                f.main.event_loop(),
                f.dispatcher.clone(),
                f.manager.clone(),
                tasks.clone(),
                102,
                None,
                f.path.join("shell.conf"),
                None,
                Theme::default(),
            )
            .unwrap()
        })
        .unwrap();
    let left = Rect::new(0, 0, 1920, 1080);
    let right = Rect::new(1920, 0, 1920, 1080);
    assert_eq!(bar.geometry(), Rect::new(0, 0, 1920, 32));
    assert_eq!(
        f.manager.work_area_for_output(left),
        Rect::new(0, 32, 1920, 1048)
    );
    assert_eq!(f.manager.work_area_for_output(right), right);
    let mut applied = display.applied().unwrap();
    applied.revision += 1;
    for o in &mut applied.logical_displays {
        o.primary = o.bounds == right;
    }
    assert!(display.install_applied(applied, None));
    assert_eq!(bar.geometry(), Rect::new(1920, 0, 1920, 32));
    assert_eq!(f.manager.work_area_for_output(left), left);
    assert_eq!(
        f.manager.work_area_for_output(right),
        Rect::new(1920, 32, 1920, 1048)
    );
    assert_eq!(f.manager.status_items().bar_origin(), Point::new(1920, 0));
    assert_eq!(f.manager.status_items().max_width(), 640);
    drop(bar);
    assert_eq!(f.manager.work_area_for_output(right), right);
}

#[test]
fn runtime_source_privacy_indicator_priority_and_replaces_monitor() {
    use lawn_compositor::shell::menubar::device_usage::{DeviceUsage, DeviceUse, Kind};
    use lawn_toolkit::ui::theme::accent;
    use std::cell::Cell;
    let f = Fixture::new();
    let tasks = f.tasks();
    f.until(|| tasks.is_ready());
    let bar = f
        .dispatcher
        .mutate(|t| {
            MenuBarRuntime::new(
                t,
                f.main.event_loop(),
                f.dispatcher.clone(),
                f.manager.clone(),
                tasks,
                120,
                None,
                f.path.join("privacy.conf"),
                None,
                Theme::default(),
            )
            .unwrap()
        })
        .unwrap();
    assert_eq!(bar.privacy_indicator_color(), None);
    let used = |kind| DeviceUse {
        kind,
        pid: 42,
        ..Default::default()
    };
    let usage = DeviceUsage::new(None, None, None);
    let requests = Rc::new(Cell::new(0));
    let counter = requests.clone();
    let _frame = bar
        .frame_requested
        .connect(move |_| counter.set(counter.get() + 1));
    bar.set_device_usage(Some(usage.clone()));
    assert_eq!(requests.get(), 1);
    usage.set_uses_for_testing(vec![used(Kind::SystemAudio)]);
    assert_eq!(bar.privacy_indicator_color(), Some(accent::PURPLE));
    usage.set_uses_for_testing(vec![used(Kind::SystemAudio), used(Kind::Microphone)]);
    assert_eq!(bar.privacy_indicator_color(), Some(accent::ORANGE));
    usage.set_uses_for_testing(vec![used(Kind::Microphone), used(Kind::Camera)]);
    assert_eq!(bar.privacy_indicator_color(), Some(accent::GREEN));
    assert_eq!(requests.get(), 4);
    bar.set_device_usage(None);
    assert_eq!(bar.privacy_indicator_color(), None);
    assert!(bar.device_usage().is_none());
    usage.set_uses_for_testing(vec![]);
    assert_eq!(requests.get(), 5);
}
