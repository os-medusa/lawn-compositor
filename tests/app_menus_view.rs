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
    compositor::menu_model::{MenuItem, MenuModel, MenuSignals},
    shell::menubar::{
        app_menus_model::{AppMenusModel, Kind},
        app_menus_view::{AppMenusView, MenuChoice, UserAction},
        menu_bar_app_menus::MenuBarAppMenusHost,
        power_actions::{Action, PowerActions},
    },
};
use lawn_toolkit::ui::geometry::{PointF, RectF};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
};
#[derive(Default)]
struct Host {
    checked: RefCell<BTreeSet<usize>>,
    opened: RefCell<Vec<PointF>>,
    closures: Cell<usize>,
    panels: Cell<usize>,
    tray: Cell<usize>,
    settings: RefCell<Vec<UserAction>>,
}
impl MenuBarAppMenusHost for Host {
    fn popup_anchor(&self, row: usize) -> Option<PointF> {
        Some(PointF {
            x: 10. + 100. * row as f64,
            y: 30.,
        })
    }
    fn popup_at(&self, _: &MenuChoice, at: PointF, available: Option<RectF>) -> bool {
        assert!(available.is_none());
        self.opened.borrow_mut().push(at);
        true
    }
    fn close_popup(&self, _: &MenuChoice) {
        self.closures.set(self.closures.get() + 1);
    }
    fn close_panels(&self) {
        self.panels.set(self.panels.get() + 1);
    }
    fn close_tray_menu(&self) {
        self.tray.set(self.tray.get() + 1);
    }
    fn set_checked(&self, row: usize, v: bool) {
        if v {
            self.checked.borrow_mut().insert(row);
        } else {
            self.checked.borrow_mut().remove(&row);
        }
    }
    fn entries_changed(&self) {}
    fn open_settings(&self, a: UserAction) {
        self.settings.borrow_mut().push(a);
    }
}
struct Model {
    items: RefCell<BTreeMap<i32, MenuItem>>,
    signals: MenuSignals,
    calls: RefCell<Vec<(i32, bool)>>,
    actions: RefCell<Vec<i32>>,
}
impl Model {
    fn set(&self, id: i32, sub: i32) {
        let item = |id, parent, label: &str| MenuItem {
            id,
            parent,
            label: label.into(),
            ..Default::default()
        };
        self.items.replace(BTreeMap::from([
            (
                0,
                MenuItem {
                    children: vec![id, 2, 3],
                    children_loaded: true,
                    ..Default::default()
                },
            ),
            (
                id,
                MenuItem {
                    children: vec![sub],
                    children_loaded: true,
                    has_submenu: true,
                    ..item(id, 0, "_File")
                },
            ),
            (sub, item(sub, id, "_Open")),
            (
                2,
                MenuItem {
                    children_loaded: true,
                    has_submenu: true,
                    ..item(2, 0, "_Edit")
                },
            ),
            (3, item(3, 0, "_Action")),
        ]));
        self.signals.menu_updated.emit(0);
    }
}
impl MenuModel for Model {
    fn item(&self, id: i32) -> Option<MenuItem> {
        self.items.borrow().get(&id).cloned()
    }
    fn refresh(&self, id: i32) {
        self.signals.menu_updated.emit(id);
    }
    fn prepare(&self, id: i32) {
        self.refresh(id);
    }
    fn opened(&self, id: i32) {
        self.calls.borrow_mut().push((id, true));
    }
    fn closed(&self, id: i32) {
        self.calls.borrow_mut().push((id, false));
    }
    fn activate(&self, id: i32) {
        self.actions.borrow_mut().push(id);
    }
    fn signals(&self) -> &MenuSignals {
        &self.signals
    }
}
#[test]
fn source_user_menu_click_hover_keyboard_navigation_and_plain_action() {
    let f = Fixture::new();
    let tasks = f.tasks();
    f.until(|| tasks.is_ready());
    let m = f
        .dispatcher
        .mutate(|t| {
            AppMenusModel::new(
                t,
                f.main.event_loop(),
                f.dispatcher.clone(),
                f.manager.clone(),
                tasks.clone(),
            )
        })
        .unwrap();
    let h = Rc::new(Host::default());
    let power = PowerActions::new(f.main.event_loop(), None);
    let view = AppMenusView::new(m.clone(), h.clone(), Some(power.clone()));
    assert_eq!(1, m.count());
    view.pointer_clicked(0, 272);
    assert_eq!(view.current_index(), 0);
    assert_eq!(&*h.opened.borrow(), &[PointF { x: 10., y: 36. }]);
    let Some(MenuChoice::User(local)) = view.open_menu() else {
        panic!("user menu")
    };
    assert_eq!(local.with_menu(|m| m.items().len()), 9);
    local.activate_row(0);
    assert_eq!(&*h.settings.borrow(), &[UserAction::About]);
    local.activate_row(4);
    assert_eq!(power.pending(), Action::Reboot);
    power.cancel();
    f.until(|| power.pending() == Action::None);
    view.pointer_clicked(0, 272);
    assert_eq!(view.current_index(), -1);
    let model = Rc::new(Model {
        items: Default::default(),
        signals: Default::default(),
        calls: Default::default(),
        actions: Default::default(),
    });
    model.set(1, 10);
    let _w = f
        .dispatcher
        .mutate(|t| {
            let w = f.open(t, "org.example.Editor", "Draft", 42);
            t.set_main_menu(w.root_surface().unwrap(), Some(model.clone()));
            tasks.task_windows().activate(t, w.id());
            w
        })
        .unwrap();
    f.until(|| m.count() == 5);
    let rows = m.rows();
    assert_eq!(rows[0].kind, Kind::User);
    view.pointer_entered(2);
    assert_eq!(view.current_index(), -1);
    view.pointer_clicked(2, 273);
    assert_eq!(view.current_index(), -1);
    view.pointer_clicked(2, 272);
    assert_eq!(view.current_index(), 2);
    let Some(MenuChoice::Imported(file)) = view.open_menu() else {
        panic!("file menu")
    };
    assert_eq!(file.menu().row_ids(), vec![10]);
    view.pointer_entered(3);
    assert_eq!(view.current_index(), 3);
    assert!(model.calls.borrow().contains(&(1, false)));
    view.step(1);
    assert_eq!(view.current_index(), 0);
    view.pointer_clicked(4, 272);
    assert_eq!(view.current_index(), -1);
    assert_eq!(&*model.actions.borrow(), &[3]);
    assert_eq!(h.panels.get(), h.tray.get());
}
#[test]
fn open_top_level_menu_survives_exporter_renumber_and_preserves_bar_selection() {
    let f = Fixture::new();
    let tasks = f.tasks();
    f.until(|| tasks.is_ready());
    let model = Rc::new(Model {
        items: Default::default(),
        signals: Default::default(),
        calls: Default::default(),
        actions: Default::default(),
    });
    model.set(1, 10);
    let m = f
        .dispatcher
        .mutate(|t| {
            let w = f.open(t, "org.example.Editor", "Draft", 42);
            t.set_main_menu(w.root_surface().unwrap(), Some(model.clone()));
            tasks.task_windows().activate(t, w.id());
            AppMenusModel::new(
                t,
                f.main.event_loop(),
                f.dispatcher.clone(),
                f.manager.clone(),
                tasks.clone(),
            )
        })
        .unwrap();
    let h = Rc::new(Host::default());
    let view = AppMenusView::new(m.clone(), h.clone(), None);
    f.until(|| m.count() == 5);
    view.open(2, false);
    let Some(MenuChoice::Imported(old)) = view.open_menu() else {
        panic!("file")
    };
    model.set(21, 110);
    f.until(|| m.rows()[2].id == 21);
    assert_eq!(view.current_index(), 2);
    assert!(h.checked.borrow().contains(&2));
    let Some(MenuChoice::Imported(new)) = view.open_menu() else {
        panic!("same menu")
    };
    assert!(Rc::ptr_eq(&old, &new));
    assert_eq!(new.menu().row_ids(), vec![110]);
    new.menu().activate_row(0);
    assert_eq!(&*model.actions.borrow(), &[110]);
    view.close();
    assert!(model.calls.borrow().contains(&(21, false)));
}
