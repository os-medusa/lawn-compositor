// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::launchpad_model::{LaunchActions, LaunchpadModel, LaunchpadPageModel};
use crate::shell::common::{
    applications::{Applications, DesktopEntryPtr},
    file_thread::wait_for_file_thread,
};
use lawn_toolkit::base::{
    desktop_entry::DesktopEntry, event_loop::EventLoop, settings::Settings, signal::Signal,
};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicU32, Ordering},
    time::{Duration, Instant},
};
#[derive(Default)]
struct Apps {
    loading: Cell<bool>,
    all: RefCell<Vec<DesktopEntryPtr>>,
    changed: Signal<()>,
}
impl Apps {
    fn add(&self, id: &str, name: &str, extra: &str) {
        let d=DesktopEntry::parse_in_language(id,&format!("/fixture/{id}.desktop"),&format!("[Desktop Entry]\nType=Application\nName={name}\nExec=/not-executed {id} %f\n{extra}"),"en").unwrap();
        self.remove(id);
        self.all.borrow_mut().push(Rc::new(d));
    }
    fn remove(&self, id: &str) {
        self.all.borrow_mut().retain(|a| a.id != id);
    }
    fn scan(&self) {
        self.loading.set(false);
        self.changed.emit(());
    }
}
impl Applications for Apps {
    fn is_loading(&self) -> bool {
        self.loading.get()
    }
    fn by_id(&self, id: &str) -> Option<DesktopEntryPtr> {
        self.all.borrow().iter().find(|a| a.id == id).cloned()
    }
    fn by_path(&self, path: &Path) -> Option<DesktopEntryPtr> {
        self.all
            .borrow()
            .iter()
            .find(|a| Path::new(&a.path) == path)
            .cloned()
    }
    fn resolve_window(&self, app: &str, _: &str, _: &str, _: &str) -> Option<DesktopEntryPtr> {
        self.by_id(app)
    }
    fn applications(&self) -> Vec<DesktopEntryPtr> {
        self.all
            .borrow()
            .iter()
            .filter(|a| !a.no_display && !a.hidden)
            .cloned()
            .collect()
    }
    fn changed(&self) -> &Signal<()> {
        &self.changed
    }
}
#[derive(Default)]
struct Launcher {
    cmd: RefCell<Vec<(Vec<String>, String, String)>>,
    opened: RefCell<Vec<String>>,
}
impl LaunchActions for Launcher {
    fn command(&self, a: &[String], d: &str, id: &str) {
        self.cmd
            .borrow_mut()
            .push((a.to_vec(), d.into(), id.into()));
    }
    fn open_bundle(&self, p: &str) {
        self.opened.borrow_mut().push(p.into());
    }
}
struct Fixture {
    ev: Rc<EventLoop>,
    apps: Rc<Apps>,
    launcher: Rc<Launcher>,
    root: PathBuf,
}
impl Fixture {
    fn new(config: &str) -> Self {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "lawn-launchpad-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::write(root.join("shell.conf"), config).unwrap();
        let apps = Rc::new(Apps::default());
        apps.add("zeta", "Zeta", "Categories=Utility;");
        apps.add("alpha", "Alpha", "GenericName=Browser\nCategories=Game;");
        apps.add("mid", "Middle", "Comment=Écran\nCategories=Network;");
        Self {
            ev: EventLoop::new().unwrap(),
            apps,
            launcher: Default::default(),
            root,
        }
    }
    fn start(&self, count: i32) -> Rc<LaunchpadModel> {
        self.apps.loading.set(true);
        let m = LaunchpadModel::new(
            &self.ev,
            self.apps.clone(),
            self.launcher.clone(),
            self.root.join("shell.conf"),
        );
        self.apps.scan();
        let deadline = Instant::now() + Duration::from_secs(4);
        while m.count() != count {
            self.ev.dispatch().unwrap();
            assert!(
                Instant::now() < deadline,
                "never loaded expected {count}, got {}",
                m.count()
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        m
    }
    fn settings(&self) -> Settings {
        Settings::new(self.root.join("shell.conf"))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        wait_for_file_thread();
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn ids(m: &LaunchpadModel) -> Vec<String> {
    m.rows().into_iter().map(|a| a.id).collect()
}
fn children(m: &LaunchpadModel, id: &str) -> Vec<String> {
    m.item(id)
        .unwrap()
        .children
        .into_iter()
        .map(|a| a.id)
        .collect()
}
#[test]
fn first_list_sorts_then_keeps_order_and_new_badges() {
    let f = Fixture::new("");
    let m = f.start(3);
    assert_eq!(ids(&m), ["alpha", "mid", "zeta"]);
    assert!(!m.rows()[0].new_installed);
    m.move_item(2, 0);
    f.apps.add("beta", "Beta", "");
    f.apps.scan();
    assert_eq!(ids(&m), ["zeta", "alpha", "mid", "beta"]);
    assert!(m.rows()[3].new_installed);
    m.clear_new_installed(&["beta".into()]);
    assert!(!m.rows()[3].new_installed);
    drop(m);
    let m = f.start(4);
    assert_eq!(ids(&m), ["zeta", "alpha", "mid", "beta"]);
}
#[test]
fn favorites_keep_insertion_order_and_absent_tiles_never_leak() {
    let f = Fixture::new(
        "[Launchpad]\norder=folder:1, mid\nFolder1/name=Collection\nFolder1/apps=alpha, zeta\n",
    );
    let m = f.start(2);
    for id in ["mid", "zeta", "alpha", "zeta", "folder:1"] {
        m.set_favorite(id, true);
    }
    assert!(!m.is_favorite("folder:1"));
    assert_eq!(m.folder_of("zeta"), "folder:1");
    m.set_category("Favorites");
    assert_eq!(ids(&m), ["mid", "zeta", "alpha"]);
    m.set_favorite("zeta", false);
    m.set_favorite("zeta", true);
    assert_eq!(ids(&m), ["mid", "alpha", "zeta"]);
    drop(m);
    let m = f.start(2);
    m.set_category("Favorites");
    assert_eq!(ids(&m), ["mid", "alpha", "zeta"]);
    f.apps.add("alpha", "Private helper", "NoDisplay=true");
    f.apps.remove("mid");
    f.apps.scan();
    assert_eq!(ids(&m), ["zeta"]);
    m.search("private helper");
    assert!(ids(&m).is_empty());
    m.search("");
    f.apps.add("mid", "Mid restored", "");
    f.apps.add("alpha", "Alpha restored", "");
    f.apps.scan();
    assert_eq!(ids(&m), ["mid", "alpha", "zeta"]);
}
#[test]
fn stored_order_legacy_unknown_and_unicode_search() {
    let f = Fixture::new("[Launchpad]\norder=zeta, gone, mid\nnewAppIds=mid\n");
    let m = f.start(3);
    assert_eq!(ids(&m), ["zeta", "mid", "alpha"]);
    assert!(m.rows()[1].new_installed && m.rows()[2].new_installed);
    m.search(" browser ");
    assert_eq!(ids(&m), ["alpha"]);
    m.search("éC");
    assert_eq!(ids(&m), ["mid"]);
    m.set_category("Game");
    assert_eq!(ids(&m), ["mid"]);
    m.search("");
    assert_eq!(ids(&m), ["alpha"]);
    m.move_item(0, 1);
    m.set_category("All");
    assert_eq!(ids(&m), ["zeta", "mid", "alpha"]);
}
#[test]
fn folders_save_and_ungroup_and_singleton_dissolves() {
    let f = Fixture::new("");
    let m = f.start(3);
    let id = m.merge("zeta", "alpha", "Work");
    assert_eq!(id, "folder:1");
    assert_eq!(children(&m, &id), ["alpha", "zeta"]);
    assert_eq!(m.find_by_id("zeta"), -1);
    assert_eq!(m.merge("zeta", &id, ""), "");
    assert_eq!(m.merge(&id, "mid", ""), "");
    m.search("zeta");
    assert_eq!(ids(&m), ["zeta"]);
    m.search("");
    m.rename_folder(&id, "Games");
    m.move_in_folder(&id, 1, 0);
    m.save();
    wait_for_file_thread();
    assert_eq!(
        f.settings().string_value("Launchpad/Folder1/name", ""),
        "Games"
    );
    assert_eq!(
        f.settings()
            .string_list_value("Launchpad/Folder1/apps", &[]),
        ["zeta", "alpha"]
    );
    drop(m);
    let m = f.start(2);
    assert_eq!(children(&m, &id), ["zeta", "alpha"]);
    m.remove_from_folder("alpha");
    assert_eq!(ids(&m), ["zeta", "alpha", "mid"]);
    assert!(m.item(&id).is_none());
    assert_eq!(m.create_folder("alpha", "One"), "folder:1");
    m.merge("mid", "folder:1", "");
    m.ungroup_folder("folder:1");
    assert_eq!(ids(&m), ["zeta", "alpha", "mid"]);
}
#[test]
fn temporarily_missing_folder_and_children_restore_original_place() {
    let f = Fixture::new(
        "[Launchpad]\norder=zeta, folder:1, mid, folder:2\nFolder1/name=Games\nFolder1/apps=alpha, beta\nFolder2/name=Tools\nFolder2/apps=gamma\n",
    );
    f.apps.add("beta", "Beta", "");
    f.apps.add("gamma", "Gamma", "");
    let m = f.start(4);
    for id in ["alpha", "zeta", "gamma"] {
        f.apps.remove(id);
    }
    f.apps.scan();
    assert_eq!(ids(&m), ["folder:1", "mid"]);
    assert_eq!(children(&m, "folder:1"), ["beta"]);
    m.save();
    wait_for_file_thread();
    assert_eq!(
        f.settings().string_list_value("Launchpad/order", &[]),
        ["zeta", "folder:1", "mid", "folder:2"]
    );
    assert_eq!(
        f.settings()
            .string_list_value("Launchpad/Folder1/apps", &[]),
        ["alpha", "beta"]
    );
    assert_eq!(m.create_folder("mid", "New"), "folder:3");
    m.ungroup_folder("folder:3");
    f.apps.add("gamma", "Gamma", "");
    f.apps.add("zeta", "Zeta", "");
    f.apps.scan();
    f.apps.add("alpha", "Alpha", "");
    f.apps.scan();
    assert_eq!(ids(&m), ["zeta", "folder:1", "mid", "folder:2"]);
    assert_eq!(children(&m, "folder:1"), ["alpha", "beta"]);
    assert_eq!(children(&m, "folder:2"), ["gamma"]);
    assert!(!m.item("gamma").unwrap().new_installed);
}
#[test]
fn neighbors_gone_together_return_in_order_after_move() {
    let f = Fixture::new("[Launchpad]\norder=alpha, beta, mid, zeta\n");
    f.apps.add("beta", "Beta", "");
    let m = f.start(4);
    f.apps.remove("beta");
    f.apps.scan();
    f.apps.remove("mid");
    f.apps.scan();
    m.move_item(0, 1);
    f.apps.add("mid", "Middle", "");
    f.apps.scan();
    assert_eq!(ids(&m), ["zeta", "alpha", "mid"]);
    f.apps.add("beta", "Beta", "");
    f.apps.scan();
    assert_eq!(ids(&m), ["zeta", "alpha", "beta", "mid"]);
}
#[test]
fn pages_follow_rows_and_cancelled_drag_restores_order() {
    let f = Fixture::new("");
    let m = f.start(3);
    let p = LaunchpadPageModel::new(m.clone());
    p.set_limit_count(2);
    assert_eq!(p.count(), 2);
    assert_eq!(p.item(0).unwrap().id, "alpha");
    p.set_start_index(2);
    assert_eq!(p.source_row(0), 2);
    p.set_start_index(0);
    let moved = Rc::new(Cell::new(0));
    let c = moved.clone();
    let _sub = p.signals().row_moved.connect(move |_| c.set(c.get() + 1));
    m.begin_reorder();
    m.move_item(1, 0);
    assert_eq!(moved.get(), 1);
    assert_eq!(p.item(0).unwrap().id, "mid");
    m.end_reorder(false);
    assert_eq!(ids(&m), ["alpha", "mid", "zeta"]);
    assert_eq!(p.item(0).unwrap().id, "alpha");
}
#[test]
fn launch_uses_mock_callbacks_and_send_to_desktop_creates_only_fixture_link() {
    let f = Fixture::new("");
    let bundle = DesktopEntry {
        id: "fixture.app".into(),
        path: "/fixture/Editor.app".into(),
        name: "Editor".into(),
        bundle: true,
        ..Default::default()
    };
    f.apps.all.borrow_mut().push(Rc::new(bundle));
    let m = f.start(4);
    assert!(m.launch("fixture.app"));
    assert_eq!(&*f.launcher.opened.borrow(), &["/fixture/Editor.app"]);
    assert!(m.launch("alpha"));
    assert_eq!(f.launcher.cmd.borrow()[0].0, ["/not-executed", "alpha"]);
    assert!(!m.launch_row(-1));
    assert!(!m.launch("unknown"));
    let desktop = f.root.join("Desktop");
    fs::create_dir(&desktop).unwrap();
    m.send_to_desktop("alpha", desktop.clone());
    wait_for_file_thread();
    assert_eq!(
        fs::read_link(desktop.join("alpha.desktop")).unwrap(),
        PathBuf::from("/fixture/alpha.desktop")
    );
}
#[derive(Default)]
struct Windows {
    list: RefCell<Vec<crate::shell::common::task_windows::TaskWindow>>,
    signals: crate::shell::common::task_windows::TaskWindowSignals,
}
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    shell::common::{
        task_manager::TaskManager,
        task_windows::{TaskWindow, TaskWindowSignals, TaskWindows},
    },
};
impl TaskWindows for Windows {
    fn windows(&self) -> Vec<u64> {
        self.list.borrow().iter().map(|w| w.id).collect()
    }
    fn window(&self, id: u64) -> Option<TaskWindow> {
        self.list.borrow().iter().find(|w| w.id == id).cloned()
    }
    fn active_window(&self) -> u64 {
        0
    }
    fn minimized_snapshot(&self, _: u64) -> Option<lawn_toolkit::ui::bitmap::Bitmap<'static>> {
        None
    }
    fn signals(&self) -> &TaskWindowSignals {
        &self.signals
    }
    fn activate(&self, _: &mut SurfaceHierarchy, _: u64) {}
    fn minimize(&self, _: &mut SurfaceHierarchy, _: u64) {}
    fn set_hidden(&self, _: &mut SurfaceHierarchy, _: u64, _: bool) {}
    fn close(&self, _: u64) {}
    fn quit_application(&self, _: &mut SurfaceHierarchy, _: u64) {}
    fn hide_application(&self, _: &mut SurfaceHierarchy, _: u64) {}
    fn hide_other_applications(&self, _: &mut SurfaceHierarchy, _: u64) {}
}
fn controller(f: &Fixture, windows: Rc<Windows>, count: i32) -> Rc<super::launchpad::Launchpad> {
    use super::launchpad::Launchpad;
    let tasks = TaskManager::new(
        windows,
        f.apps.clone(),
        Some(Rc::new(|_| Default::default())),
        Some(Rc::new(|_| 0)),
    );
    let c = Launchpad::new(
        &f.ev,
        tasks,
        f.launcher.clone(),
        None,
        f.root.join("shell.conf"),
    );
    let limit = Instant::now() + Duration::from_secs(3);
    while c.applications().count() != count {
        f.ev.dispatch().unwrap();
        assert!(Instant::now() < limit);
        std::thread::sleep(Duration::from_millis(1));
    }
    c
}
#[test]
fn view_search_debounce_unicode_keyboard_categories_and_home_page() {
    use super::launchpad_view::LaunchpadView;
    use lawn_toolkit::base::geometry::Size;
    use xkbcommon::xkb::keysyms::*;
    let f = Fixture::new("");
    for i in 0..30 {
        f.apps.add(
            &format!("fixture-{i}"),
            &format!("Fixture {i}"),
            "Categories=Utility;",
        );
    }
    f.apps.add("alpha", "Альфа браузер", "Categories=Game;");
    let c = controller(&f, Rc::new(Windows::default()), 33);
    let v = LaunchpadView::new(&f.ev, c.clone(), Size::new(800, 500));
    c.show();
    v.jump_to_page(1);
    assert_eq!(v.current_page(), 1);
    assert!(v.key(KEY_a, "А", false, false));
    v.flush_search();
    assert_eq!(v.current_page(), 0);
    assert_eq!(v.grid_title(), "Search results");
    assert_eq!(ids(c.applications()), ["alpha"]);
    v.set_search_text("");
    assert_eq!(v.current_page(), 1);
    assert_eq!(v.selected_index(), -1);
    v.select_category("Game");
    assert_eq!(v.current_page(), 0);
    assert_eq!(v.grid_title(), "Games");
    assert_eq!(ids(c.applications()), ["alpha"]);
    v.select_category("All");
    assert_eq!(v.current_page(), 1);
    v.select_category("Favorites");
    assert!(v.empty_favorites());
    c.applications().set_favorite("alpha", true);
    assert_eq!(ids(c.applications()), ["alpha"]);
    assert!(!v.empty_favorites());
    v.key(KEY_Return, "", false, false);
    assert!(c.is_shown());
    v.key(KEY_Down, "", false, false);
    v.key(KEY_Return, "", false, false);
    assert!(!c.is_shown());
    assert_eq!(f.launcher.cmd.borrow().len(), 1);
    assert_eq!(c.applications().category(), "All");
    c.show();
    assert_eq!(v.selected_index(), -1);
}
#[test]
fn folder_pages_only_launch_visible_selected_and_controller_deactivation() {
    use super::launchpad_view::LaunchpadView;
    use lawn_toolkit::base::geometry::Size;
    use xkbcommon::xkb::keysyms::*;
    let f = Fixture::new("");
    for i in 0..14 {
        f.apps.add(&format!("a{i}"), &format!("A{i}"), "");
    }
    let c = controller(&f, Rc::new(Windows::default()), 17);
    let m = c.applications();
    let folder = m.create_folder("alpha", "Collection");
    for i in 0..14 {
        m.merge(&format!("a{i}"), &folder, "");
    }
    let v = LaunchpadView::new(&f.ev, c.clone(), Size::new(800, 500));
    c.show();
    assert!(v.open_folder(&folder, false));
    let fstate = v.folder_snapshot();
    assert_eq!(fstate.page_total(m, &v.metrics()), 2);
    v.key(KEY_Down, "", false, false);
    assert_eq!(v.folder_snapshot().selected_index(m, &v.metrics()), 0);
    v.folder_go_to_page(1);
    assert_eq!(v.folder_snapshot().selected_index(m, &v.metrics()), -1);
    v.key(KEY_Return, "", false, false);
    assert!(f.launcher.cmd.borrow().is_empty());
    v.key(KEY_Down, "", false, false);
    assert_eq!(v.folder_snapshot().selected_index(m, &v.metrics()), 12);
    v.key(KEY_Escape, "", false, false);
    assert!(!v.folder_snapshot().is_open());
    assert!(c.is_shown());
    c.set_dragging(true);
    c.deactivated();
    assert!(c.is_shown());
    c.set_dragging(false);
    c.deactivated();
    assert!(!c.is_shown());
}
#[test]
fn dbus_facade_exact_lowercase_methods_dispatch_on_main_loop_and_own_lifetime() {
    use lawn_toolkit::base::dbus::Connection;
    use std::{sync::mpsc, thread};
    use zbus::{
        Guid,
        connection::{Builder, socket::Channel},
    };
    struct Ready;
    #[zbus::interface(name = "org.lawn.Ready")]
    impl Ready {
        fn ping(&self) -> bool {
            true
        }
    }
    let f = Fixture::new("");
    let a = controller(&f, Rc::new(Windows::default()), 3);
    let (server, client) = async_io::block_on(async {
        let (s, c) = Channel::pair();
        let guid = Guid::generate();
        let server = Builder::authenticated_socket(s, guid.clone())
            .unwrap()
            .p2p()
            .unique_name(":1.31")
            .unwrap()
            .serve_at("/org/lawn/Ready", Ready)
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = Builder::authenticated_socket(c, guid)
            .unwrap()
            .p2p()
            .unique_name(":1.32")
            .unwrap()
            .build()
            .await
            .unwrap();
        (
            Connection::from_native(server),
            Connection::from_native(client),
        )
    });
    assert!(!a.register_service(None));
    assert!(a.register_service(Some(&server)));
    assert!(a.register_service(None));
    let other = controller(&f, Rc::new(Windows::default()), 3);
    assert!(!other.register_service(Some(&server)));
    let call = |method: &'static str| {
        let client = client.clone();
        let (send, recv) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let result: lawn_toolkit::base::dbus::Reply<()> = async_io::block_on(
                client
                    .proxy(":1.31", "/Launchpad", "org.cutefish.Launchpad")
                    .call(method, &()),
            );
            let _ = send.send(result);
        });
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match recv.try_recv() {
                Ok(result) => {
                    worker.join().unwrap();
                    break result;
                }
                Err(mpsc::TryRecvError::Disconnected) => panic!("peer closed"),
                _ => {}
            }
            f.ev.dispatch().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(1));
        }
    };
    assert!(!a.is_shown());
    call("show").unwrap();
    assert!(a.is_shown());
    call("toggle").unwrap();
    assert!(!a.is_shown());
    call("toggle").unwrap();
    assert!(a.is_shown());
    call("hide").unwrap();
    assert!(!a.is_shown());
    assert!(call("Show").is_err());
    drop(a);
    assert!(call("show").is_err());
    assert!(other.register_service(Some(&server)));
    call("show").unwrap();
    assert!(other.is_shown());
}
#[test]
fn drag_geometry_reorder_cancel_and_deferred_drop_merge_follow_source() {
    use super::{
        launchpad_cell::icon_rect,
        launchpad_drag::{LaunchpadDrag, Target, grid_target},
        launchpad_metrics::LaunchpadMetrics,
    };
    use lawn_toolkit::base::geometry::{PointF, Size};
    let f = Fixture::new("");
    let c = controller(&f, Rc::new(Windows::default()), 3);
    c.show();
    let m = c.applications();
    let d = LaunchpadDrag::new(&f.ev, c.clone());
    let metrics = LaunchpadMetrics::compute(Size::new(800, 500));
    assert!(!d.start("zeta", "", false, false));
    assert!(d.start("zeta", "", false, true));
    let slot = metrics.cell_rect(0);
    let icon = icon_rect(&metrics);
    let p = PointF::new(
        slot.x() as f64 + icon.x() + 2.,
        slot.y() as f64 + icon.y() + 2.,
    );
    let t = grid_target(&metrics, &m.rows(), true, false, false, 0, 1, 0., "zeta", p);
    assert_eq!(t.merge, "alpha");
    assert!(t.hovered.is_empty());
    d.update(Target {
        hovered: "alpha".into(),
        ..Default::default()
    });
    let until = Instant::now() + Duration::from_secs(3);
    while ids(m)[0] != "zeta" {
        f.ev.dispatch().unwrap();
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(2));
    }
    d.finish(false);
    assert_eq!(ids(m), ["alpha", "mid", "zeta"]);
    assert!(d.start("zeta", "", false, true));
    d.drop_target(t);
    d.finish(true);
    f.ev.dispatch().unwrap();
    assert_eq!(ids(m), ["folder:1", "mid"]);
    assert_eq!(children(m, "folder:1"), ["alpha", "zeta"]);
    assert!(d.start("zeta", "folder:1", false, true));
    d.leave_folder();
    assert!(d.detached());
    assert_eq!(ids(m), ["alpha", "zeta", "mid"]);
    d.finish(false);
    assert_eq!(children(m, "folder:1"), ["alpha", "zeta"]);
}
#[test]
fn view_owned_drag_is_cancelled_by_hiding_and_edge_timer_changes_page() {
    use super::{launchpad_drag::Target, launchpad_view::LaunchpadView};
    use lawn_toolkit::base::geometry::Size;
    let f = Fixture::new("");
    for i in 0..30 {
        f.apps.add(&format!("app-{i}"), &format!("App {i}"), "");
    }
    let c = controller(&f, Rc::new(Windows::default()), 33);
    c.show();
    let v = LaunchpadView::new(&f.ev, c.clone(), Size::new(800, 500));
    assert_eq!(v.current_page(), 0);
    assert!(v.begin_cell_drag("zeta", true));
    v.drag_controller().update(Target {
        edge: 1,
        ..Default::default()
    });
    let until = Instant::now() + Duration::from_secs(3);
    while v.current_page() == 0 {
        f.ev.dispatch().unwrap();
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(v.current_page(), 1);
    c.hide();
    assert!(!c.is_dragging());
    assert!(v.drag_controller().dragged_id().is_empty());
}
#[test]
fn context_actions_preserve_favorites_separate_from_dock_and_disallow_filtered_reorder() {
    use super::{
        launchpad_menu::{Action, allows},
        launchpad_view::LaunchpadView,
    };
    use lawn_toolkit::base::geometry::Size;
    let f = Fixture::new("");
    let c = controller(&f, Rc::new(Windows::default()), 3);
    let v = LaunchpadView::new(&f.ev, c.clone(), Size::new(800, 500));
    c.show();
    let m = c.applications();
    assert!(allows(&v.context_entries("alpha"), &Action::NewFolder));
    assert!(v.context_action("alpha", Action::NewFolder, None));
    assert!(v.folder_snapshot().name_focus());
    assert_eq!(m.folder_of("alpha"), "folder:1");
    v.close_folder();
    assert!(allows(
        &v.context_entries("zeta"),
        &Action::MoveToFolder("folder:1".into())
    ));
    assert!(v.context_action("zeta", Action::MoveToFolder("folder:1".into()), None));
    assert!(v.context_action("zeta", Action::SetFavorite(true), None));
    assert!(m.is_favorite("zeta"));
    assert!(!c.is_pinned_in_dock("zeta"));
    v.select_category("Favorites");
    assert!(!allows(
        &v.context_entries("zeta"),
        &Action::RemoveFromFolder
    ));
    assert!(!v.context_action("zeta", Action::RemoveFromFolder, None));
    assert!(v.context_action("zeta", Action::SetFavorite(false), None));
    assert!(!m.is_favorite("zeta"));
    assert!(v.empty_favorites());
    v.select_category("All");
    assert!(v.context_action("folder:1", Action::Ungroup, None));
    assert_eq!(ids(m), ["alpha", "zeta", "mid"]);
}
