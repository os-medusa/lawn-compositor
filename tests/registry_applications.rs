// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::main_loop::MainLoop,
    shell::common::applications::{Applications, RegistryApplications},
};
use lawn_toolkit::base::application_registry::ApplicationRegistry;
use std::{
    cell::Cell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "lawn-registry-apps-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn write(&self, relative: impl AsRef<Path>, text: &str) {
        let p = self.0.join(relative);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn until(main: &MainLoop, condition: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !condition() {
        main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(2));
    }
}
fn plist(name: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>CFBundleName</key><string>{name}</string><key>CFBundleIdentifier</key><string>org.example.{name}</string></dict></plist>\n"
    )
}
fn names(apps: &RegistryApplications) -> Vec<String> {
    apps.applications().iter().map(|e| e.name.clone()).collect()
}
#[test]
fn source_lists_bundles_without_runner_then_replaces_not_duplicates() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    f.write(
        "applications/files.desktop",
        "[Desktop Entry]\nType=Application\nName=Files\nExec=files\n",
    );
    f.write(
        "Applications/Editor.app/Contents/Info.plist",
        &plist("Editor"),
    );
    f.write(
        "Applications/Zebra.app/Contents/Info.plist",
        &plist("Zebra"),
    );
    let registry = ApplicationRegistry::create(
        main.event_loop(),
        vec![f.0.join("applications")],
        vec![f.0.join("Applications")],
    );
    let apps = RegistryApplications::with_registry(main.event_loop(), registry, vec![]);
    until(&main, || {
        !apps.is_loading() && apps.applications().len() == 3
    });
    assert_eq!(names(&apps), ["Editor", "Files", "Zebra"]);
    let editor = f.0.join("Applications/Editor.app");
    assert!(apps.by_path(&editor).unwrap().exec.is_empty());
    assert!(apps.by_id("").is_none());
    assert!(apps.by_path(Path::new("")).is_none());
    f.write("applications/runner.desktop","[Desktop Entry]\nType=Application\nName=Runner\nExec=runner %f\nMimeType=application/x-apple-app;\nNoDisplay=true\n");
    until(&main, || {
        apps.by_path(&editor).is_some_and(|e| !e.exec.is_empty())
    });
    assert_eq!(names(&apps), ["Editor", "Files", "Zebra"]);
}
#[test]
fn source_icon_directory_reload_debounces_and_rebuilds_watch_tree() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    fs::create_dir(f.0.join("applications")).unwrap();
    fs::create_dir(f.0.join("icons")).unwrap();
    let registry =
        ApplicationRegistry::create(main.event_loop(), vec![f.0.join("applications")], vec![]);
    let apps =
        RegistryApplications::with_registry(main.event_loop(), registry, vec![f.0.join("icons")]);
    until(&main, || !apps.is_loading());
    let changes = Rc::new(Cell::new(0));
    let _subscription = apps.changed().connect({
        let c = changes.clone();
        move |_| c.set(c.get() + 1)
    });
    f.write("icons/theme/scalable/apps/demo.svg", "test");
    until(&main, || changes.get() > 0);
    let previous = changes.get();
    f.write("icons/theme/scalable/apps/demo.svg", "updated");
    until(&main, || changes.get() > previous);
    let weak = Rc::downgrade(&apps);
    drop(apps);
    assert!(weak.upgrade().is_none());
}
