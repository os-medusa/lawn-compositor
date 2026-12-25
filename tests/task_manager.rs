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
#[test]
fn source_waits_first_registry_scan_and_groups_actual_windows() {
    let f = Fixture::new();
    let tasks = f.tasks();
    let events = Rc::new(RefCell::new(vec![]));
    let _a = tasks.application_added.connect({
        let e = events.clone();
        move |a| e.borrow_mut().push(format!("+{a}"))
    });
    let _r = tasks.application_removed.connect({
        let e = events.clone();
        move |a| e.borrow_mut().push(format!("-{a}"))
    });
    let _c = tasks.application_changed.connect({
        let e = events.clone();
        move |a| e.borrow_mut().push(format!("~{a}"))
    });
    let first = f
        .dispatcher
        .mutate(|t| f.open(t, "editor-window", "Draft", 0))
        .unwrap();
    assert!(!tasks.is_ready());
    assert!(events.borrow().is_empty());
    f.until(|| tasks.is_ready());
    assert!(events.borrow().is_empty());
    assert_eq!(tasks.applications(), ["org.example.Editor"]);
    f.dispatcher
        .mutate(|t| {
            let second = f.open(t, "org.example.Editor", "Two", 0);
            let loose = f.open(t, "unknown-app", "Loose", 0);
            assert_eq!(
                tasks.windows("org.example.Editor"),
                [first.id(), second.id()]
            );
            assert!(tasks.entry("unknown-app").is_none());
            assert_eq!(tasks.application_of(loose.id()), "unknown-app");
            events.borrow_mut().clear();
            first.set_title(t, "One!");
            loose.set_title(t, "Loose!");
            assert_eq!(*events.borrow(), ["~unknown-app"]);
            events.borrow_mut().clear();
            t.set_skip_taskbar(loose.root_surface().unwrap(), true);
            assert_eq!(*events.borrow(), ["-unknown-app"]);
            events.borrow_mut().clear();
            second.set_application_id(t, "org.example.Viewer");
            assert_eq!(
                *events.borrow(),
                ["~org.example.Editor", "+org.example.Viewer"]
            );
            events.borrow_mut().clear();
            f.manager.destroy_window(t, &first);
            assert_eq!(*events.borrow(), ["-org.example.Editor"]);
        })
        .unwrap();
}
#[test]
fn source_registry_content_identity_and_process_ancestors() {
    let f = Fixture::new();
    let tasks = f.tasks();
    f.until(|| tasks.is_ready());
    let (editor, _viewer) = f
        .dispatcher
        .mutate(|t| {
            (
                f.open(t, "org.example.Editor", "One", 1),
                f.open(t, "org.example.Viewer", "Main", 100),
            )
        })
        .unwrap();
    let events = Rc::new(RefCell::new(vec![]));
    let _c = tasks.application_changed.connect({
        let e = events.clone();
        move |a| e.borrow_mut().push(a)
    });
    let rescanned = Rc::new(std::cell::Cell::new(false));
    let _rescan = tasks.application_source().changed().connect({
        let r = rescanned.clone();
        move |_| r.set(true)
    });
    f.editor("Editor");
    f.until(|| rescanned.get());
    assert!(events.borrow().is_empty());
    f.editor("Better Editor");
    f.until(|| {
        tasks
            .entry_for_window(editor.id())
            .is_some_and(|e| e.name == "Better Editor")
    });
    assert_eq!(*events.borrow(), ["org.example.Editor"]);
    assert_eq!(
        tasks.entry_for_process(105, "").unwrap().id,
        "org.example.Viewer"
    );
    tasks.claim_process(101, "org.example.Editor");
    assert_eq!(
        tasks.entry_for_process(105, "").unwrap().id,
        "org.example.Editor"
    );
    tasks.release_process(101);
    assert_eq!(
        tasks.entry_for_process(105, "").unwrap().id,
        "org.example.Viewer"
    );
    assert_eq!(
        tasks.resolve_process("", 200, "").unwrap().id,
        "org.example.Editor"
    );
    assert!(tasks.entry_for_process(300, "").is_none());
}

#[test]
fn source_application_menu_native_task_switch_title_and_retained_lifetime() {
    use lawn_compositor::{
        compositor::menu_model::{MenuItem, MenuModel, MenuRole, MenuSignals},
        shell::menubar::application_menu::ApplicationMenu,
    };
    use std::collections::BTreeMap;
    struct NativeMenu {
        items: BTreeMap<i32, MenuItem>,
        signals: MenuSignals,
    }
    impl NativeMenu {
        fn application(label: &str) -> Rc<Self> {
            let root = MenuItem {
                children: vec![1],
                children_loaded: true,
                ..Default::default()
            };
            let item = MenuItem {
                id: 1,
                parent: 0,
                label: label.into(),
                role: MenuRole::Application,
                has_submenu: true,
                ..Default::default()
            };
            Rc::new(Self {
                items: BTreeMap::from([(0, root), (1, item)]),
                signals: MenuSignals::default(),
            })
        }
    }
    impl MenuModel for NativeMenu {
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
    let f = Fixture::new();
    let tasks = f.tasks();
    f.until(|| tasks.is_ready());
    let application = ApplicationMenu::new(f.main.event_loop(), tasks.clone());
    let switches = Rc::new(RefCell::new(Vec::<String>::new()));
    let _sw = application.switched.connect({
        let switches = switches.clone();
        let weak = Rc::downgrade(&application);
        move |_| switches.borrow_mut().push(weak.upgrade().unwrap().title())
    });
    let titles = Rc::new(RefCell::new(Vec::<String>::new()));
    let _title = application.title_changed.connect({
        let titles = titles.clone();
        let weak = Rc::downgrade(&application);
        move |_| titles.borrow_mut().push(weak.upgrade().unwrap().title())
    });
    let menu = NativeMenu::application("_Exported");
    let weak_old = Rc::downgrade(&menu);
    let (editor, viewer) = f
        .dispatcher
        .mutate(|t| {
            let editor = f.open(t, "org.example.Editor", "Draft", 42);
            let viewer = f.open(t, "org.example.Viewer", "Picture", 43);
            t.set_main_menu(editor.root_surface().unwrap(), Some(menu.clone()));
            tasks.task_windows().activate(t, viewer.id());
            tasks.task_windows().activate(t, editor.id());
            (editor, viewer)
        })
        .unwrap();
    assert_eq!(application.title(), "");
    f.until(|| application.title() == "Editor");
    assert_eq!(*switches.borrow(), ["Editor"]);
    let actual = application.menu().unwrap();
    let erased: Rc<dyn MenuModel> = menu.clone();
    assert!(Rc::ptr_eq(&actual, &erased));
    drop(actual);
    drop(erased);
    drop(menu);
    f.dispatcher
        .mutate(|t| editor.set_application_id(t, "org.example.Unknown"))
        .unwrap();
    f.until(|| application.title() == "Exported");
    assert_eq!(*titles.borrow(), ["Exported"]);
    assert_eq!(*switches.borrow(), ["Editor"]);
    let retained = Rc::new(std::cell::Cell::new(false));
    let _retained = application.switched.connect({
        let retained = retained.clone();
        let weak_old = weak_old.clone();
        move |_| {
            retained.set(weak_old.upgrade().is_some());
        }
    });
    f.dispatcher
        .mutate(|t| {
            t.set_main_menu(editor.root_surface().unwrap(), None);
            editor.set_title(t, "Native Window");
        })
        .unwrap();
    f.until(|| application.title() == "Native Window");
    assert!(retained.get());
    assert!(weak_old.upgrade().is_none());
    assert!(application.menu().is_none());
    assert_eq!(*switches.borrow(), ["Editor", "Native Window"]);
    application.set_desktop(true);
    f.until(|| application.title() == lawn_toolkit::base::i18n::tr("Desktop"));
    assert!(application.menu().is_none());
    application.set_desktop(false);
    f.until(|| application.title() == "Native Window");
    f.dispatcher
        .mutate(|t| {
            tasks.task_windows().activate(t, viewer.id());
            application.hide_other_applications(t);
            assert!(tasks.task_windows().window(editor.id()).unwrap().hidden);
            assert!(!tasks.task_windows().window(viewer.id()).unwrap().hidden);
        })
        .unwrap();
    f.until(|| application.title() == "Viewer");
    f.dispatcher
        .mutate(|t| {
            application.hide_application(t);
            assert!(tasks.task_windows().window(viewer.id()).unwrap().hidden);
        })
        .unwrap();
}

#[test]
fn source_app_menus_rows_native_desktop_selection_and_key_hold() {
    use lawn_compositor::{
        compositor::menu_model::{MenuItem, MenuModel, MenuRole, MenuSignals},
        shell::menubar::app_menus_model::{AppMenusModel, Kind, Row},
        wm::{types::WindowRole, window_manager::ShellWindowMetadata},
    };
    use lawn_toolkit::ui::event::{CONTROL_MODIFIER, SHIFT_MODIFIER};
    use std::collections::BTreeMap;
    struct Model {
        items: RefCell<BTreeMap<i32, MenuItem>>,
        signals: MenuSignals,
        activated: RefCell<Vec<i32>>,
    }
    impl Model {
        fn new(items: Vec<MenuItem>) -> Rc<Self> {
            Rc::new(Self {
                items: RefCell::new(items.into_iter().map(|item| (item.id, item)).collect()),
                signals: MenuSignals::default(),
                activated: RefCell::default(),
            })
        }
    }
    impl MenuModel for Model {
        fn item(&self, id: i32) -> Option<MenuItem> {
            self.items.borrow().get(&id).cloned()
        }
        fn refresh(&self, _: i32) {}
        fn prepare(&self, _: i32) {}
        fn opened(&self, _: i32) {}
        fn closed(&self, _: i32) {}
        fn activate(&self, id: i32) {
            self.activated.borrow_mut().push(id);
        }
        fn signals(&self) -> &MenuSignals {
            &self.signals
        }
    }
    let item = |id, label: &str| MenuItem {
        id,
        parent: 0,
        label: label.into(),
        ..Default::default()
    };
    let desktop_menu = Model::new(vec![
        MenuItem {
            children: vec![10],
            children_loaded: true,
            ..Default::default()
        },
        MenuItem {
            has_submenu: true,
            ..item(10, "_Desktop File")
        },
    ]);
    let app_menu = Model::new(vec![
        MenuItem {
            children: vec![1, 2, 4, 5, 6, 7],
            children_loaded: true,
            ..Default::default()
        },
        MenuItem {
            role: MenuRole::Application,
            has_submenu: true,
            ..item(1, "_Exported")
        },
        MenuItem {
            children: vec![3],
            has_submenu: true,
            ..item(2, "_File")
        },
        MenuItem {
            id: 3,
            parent: 2,
            label: "_Save".into(),
            shortcut: vec![vec!["Control".into(), "Shift".into(), "S".into()]],
            ..Default::default()
        },
        item(4, "_Run"),
        MenuItem {
            visible: false,
            ..item(5, "Hidden")
        },
        MenuItem {
            role: MenuRole::Application,
            ..item(6, "_Second")
        },
        MenuItem {
            enabled: false,
            ..item(7, "_Disabled")
        },
    ]);
    let f = Fixture::new();
    let tasks = f.tasks();
    f.until(|| tasks.is_ready());
    let (model, editor) = f
        .dispatcher
        .mutate(|t| {
            let desktop = t.create_surface();
            t.set_main_menu(desktop, Some(desktop_menu.clone()));
            f.manager.set_shell_metadata(
                t,
                desktop,
                ShellWindowMetadata {
                    role: WindowRole::Desktop,
                    ..Default::default()
                },
            );
            f.manager
                .create_window(
                    t,
                    Some(desktop),
                    WindowInit {
                        requested_size: Size::new(1000, 800),
                        ..Default::default()
                    },
                )
                .unwrap();
            let editor = f.open(t, "org.example.Editor", "Draft", 42);
            t.set_main_menu(editor.root_surface().unwrap(), Some(app_menu.clone()));
            tasks.task_windows().activate(t, editor.id());
            let model = AppMenusModel::new(
                t,
                f.main.event_loop(),
                f.dispatcher.clone(),
                f.manager.clone(),
                tasks.clone(),
            );
            (model, editor)
        })
        .unwrap();
    assert!(!model.is_desktop());
    assert_eq!(
        model.rows(),
        [
            Row {
                kind: Kind::User,
                title: "".into(),
                id: -1
            },
            Row {
                kind: Kind::Application,
                title: "Editor".into(),
                id: 1
            },
            Row {
                kind: Kind::Menu,
                title: "File".into(),
                id: 2
            },
            Row {
                kind: Kind::Menu,
                title: "Run".into(),
                id: 4
            },
            Row {
                kind: Kind::Menu,
                title: "Second".into(),
                id: 6
            },
            Row {
                kind: Kind::Menu,
                title: "Disabled".into(),
                id: 7
            },
        ]
    );
    assert!(model.has_menu(0) && model.has_menu(1) && model.has_menu(2));
    assert!(!model.has_menu(3) && !model.has_menu(999));
    model.trigger(1);
    model.trigger(3);
    model.trigger(5);
    assert_eq!(*app_menu.activated.borrow(), [4]);
    let keys = Rc::new(RefCell::new(Vec::new()));
    let _k = model.key_activated.connect({
        let keys = keys.clone();
        move |row| keys.borrow_mut().push(row)
    });
    let releases = Rc::new(std::cell::Cell::new(0));
    let _r = model.key_released.connect({
        let releases = releases.clone();
        move |_| releases.set(releases.get() + 1)
    });
    model.on_key_pressed(
        31,
        Some(&|key, mods| key == "S" && mods == (CONTROL_MODIFIER | SHIFT_MODIFIER)),
    );
    assert_eq!(*keys.borrow(), [2]);
    model.on_key_released(30);
    assert_eq!(releases.get(), 0);
    model.on_key_released(31);
    assert_eq!(releases.get(), 1);
    model.on_key_pressed(
        31,
        Some(&|key, mods| key == "S" && mods == (CONTROL_MODIFIER | SHIFT_MODIFIER)),
    );
    // Source menu updates coalesce on a zero-delay timer, release held row.
    app_menu.items.borrow_mut().get_mut(&2).unwrap().label = "_Edit".into();
    app_menu.signals.item_changed.emit(2);
    app_menu.items.borrow_mut().get_mut(&2).unwrap().label = "_Recent".into();
    app_menu.signals.item_changed.emit(2);
    assert_eq!(model.rows()[2].title, "File");
    f.until(|| model.rows()[2].title == "Recent");
    assert_eq!(releases.get(), 2);
    f.dispatcher
        .mutate(|t| f.manager.activation().activate(t, None))
        .unwrap();
    f.until(|| {
        model.is_desktop()
            && model
                .rows()
                .get(1)
                .is_some_and(|r| r.title == lawn_toolkit::base::i18n::tr("Desktop"))
    });
    assert_eq!(model.rows().last().unwrap().title, "Desktop File");
    let desktop_held: Rc<dyn MenuModel> = desktop_menu.clone();
    assert!(Rc::ptr_eq(&model.shown_menu().unwrap(), &desktop_held));
    f.dispatcher
        .mutate(|t| tasks.task_windows().activate(t, editor.id()))
        .unwrap();
    f.until(|| !model.is_desktop() && model.rows().get(1).is_some_and(|r| r.title == "Editor"));
    assert_eq!(model.rows()[2].title, "Recent");
}
