// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source LaunchpadView::preloadIcons, real model and shared file icon cache.
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    input::seat::Seat,
    scene::scene::Scene,
    shell::{
        common::{
            applications::{Applications, DesktopEntryPtr},
            file_theme_icon::FileIconCache,
            task_manager::TaskManager,
            wm_task_windows::WmTaskWindows,
        },
        launchpad::{
            launchpad::Launchpad, launchpad_model::LaunchActions, launchpad_view::LaunchpadView,
        },
    },
    wm::window_manager::WindowManager,
};
use lawn_toolkit::{
    base::{
        desktop_entry::DesktopEntry, event_loop::EventLoop, file::TemporaryDirectory,
        geometry::Size, signal::Signal,
    },
    ui::{
        bitmap::{Bitmap, Format},
        icon_theme_lookup::Resolved,
    },
};
use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
#[derive(Default)]
struct Apps {
    entries: RefCell<Vec<DesktopEntryPtr>>,
    changed: Signal<()>,
}
impl Apps {
    fn add(&self, id: &str, icon: &str) {
        let desktop = DesktopEntry::parse_in_language(
            id,
            &format!("/fixture/{id}.desktop"),
            &format!(
                "[Desktop Entry]\nType=Application\nName={id}\nExec=/never-executed\nIcon={icon}\n"
            ),
            "en",
        )
        .unwrap();
        self.entries.borrow_mut().push(Rc::new(desktop));
        self.changed.emit(());
    }
}
impl Applications for Apps {
    fn is_loading(&self) -> bool {
        false
    }
    fn by_id(&self, id: &str) -> Option<DesktopEntryPtr> {
        self.entries.borrow().iter().find(|v| v.id == id).cloned()
    }
    fn by_path(&self, path: &Path) -> Option<DesktopEntryPtr> {
        self.entries
            .borrow()
            .iter()
            .find(|v| Path::new(&v.path) == path)
            .cloned()
    }
    fn resolve_window(&self, id: &str, _: &str, _: &str, _: &str) -> Option<DesktopEntryPtr> {
        self.by_id(id)
    }
    fn applications(&self) -> Vec<DesktopEntryPtr> {
        self.entries.borrow().clone()
    }
    fn changed(&self) -> &Signal<()> {
        &self.changed
    }
}
struct NoLaunch;
impl LaunchActions for NoLaunch {
    fn command(&self, _: &[String], _: &str, _: &str) {
        panic!("fixture must not launch real applications")
    }
    fn open_bundle(&self, _: &str) {
        panic!("fixture must not open real files")
    }
}
fn until(ev: &EventLoop, p: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !p() {
        ev.dispatch().unwrap();
        assert!(
            Instant::now() < deadline,
            "synthetic Launchpad preload timeout"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}
#[test]
fn source_launchpad_preload_all_items_folder_children_dedup_show_sync_and_density() {
    let ev = EventLoop::new().unwrap();
    let scene = Scene::default();
    let tree = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
    let manager = WindowManager::new(tree.clone(), ev.clone(), Some(Seat::new()));
    let windows = tree.mutate(|t| WmTaskWindows::new(t, manager)).unwrap();
    let dir = TemporaryDirectory::new().unwrap();
    let path = dir.path().join("file.png");
    let mut image = Bitmap::new(12, 12, Format::Argb32Premultiplied);
    image.fill(0xff123456);
    assert!(image.save_png(&path));
    let apps = Rc::new(Apps::default());
    apps.add("alpha", "fixture-theme");
    apps.add("beta", path.to_str().unwrap());
    apps.add("gamma", "fixture-theme");
    let tasks = TaskManager::new(
        windows,
        apps.clone(),
        Some(Rc::new(|_| Default::default())),
        Some(Rc::new(|_| 0)),
    );
    let launchpad = Launchpad::new(
        &ev,
        tasks,
        Rc::new(NoLaunch),
        None,
        dir.path().join("shell.conf"),
    );
    until(&ev, || launchpad.applications().count() == 3);
    assert!(
        !launchpad
            .applications()
            .merge("alpha", "beta", "Fixture Folder")
            .is_empty()
    );
    assert_eq!(launchpad.applications().count(), 2);
    let calls = Arc::new(Mutex::new(vec![]));
    let named_path = path.clone();
    let cache = FileIconCache::with_resolver(
        &ev,
        Arc::new({
            let calls = calls.clone();
            move |theme, name, size, scale| {
                calls
                    .lock()
                    .unwrap()
                    .push((theme.to_owned(), name.to_owned(), size, scale));
                Some(Resolved {
                    path: named_path.clone(),
                    ..Default::default()
                })
            }
        }),
    );
    let view = LaunchpadView::new(&ev, launchpad.clone(), Size::new(800, 500));
    let repaints = Rc::new(Cell::new(0));
    view.follow_icon_cache(
        cache.clone(),
        "Fixture".into(),
        1.,
        Rc::new({
            let r = repaints.clone();
            move || r.set(r.get() + 1)
        }),
    );
    launchpad.show();
    until(&ev, || repaints.get() == 1);
    let size = view.metrics().icon_size;
    assert_eq!(
        calls.lock().unwrap().as_slice(),
        [("Fixture".into(), "fixture-theme".into(), size, 1.)]
    );
    assert!(
        cache
            .bitmap("Fixture", path.to_str().unwrap(), size, 1.)
            .is_some()
    );
    // Showing again with the identical names/theme/size/scale must not
    // preload again or issue redundant repaint.
    launchpad.hide();
    launchpad.show();
    ev.dispatch().unwrap();
    assert_eq!(repaints.get(), 1);
    // Filtering must not shrink the preload to the displayed page.
    view.select_category("Favorites");
    ev.dispatch().unwrap();
    assert_eq!(repaints.get(), 1);
    // Native catalog change schedules a zero-turn preload from syncCells.
    view.select_category("All");
    apps.add("delta", "fixture-other");
    until(&ev, || repaints.get() == 2);
    assert_eq!(calls.lock().unwrap().len(), 2);
    // Scale change refreshes the source key and actual cached device pixels.
    view.icon_environment_changed("Fixture".into(), 1.25);
    until(&ev, || repaints.get() == 3);
    let bitmap = cache
        .bitmap("Fixture", path.to_str().unwrap(), size, 1.25)
        .unwrap();
    let px = (f64::from(size) * 1.25).round() as i32;
    assert_eq!(bitmap.size(), Size::new(px, px));
    assert_eq!(calls.lock().unwrap().len(), 4);
}
