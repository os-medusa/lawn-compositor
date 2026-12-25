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
