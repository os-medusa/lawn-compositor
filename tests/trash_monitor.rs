// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{core::main_loop::MainLoop, shell::dock::trash_monitor::TrashMonitor};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "lawn-trash-scan-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn line(point: &Path, kind: &str) -> String {
    format!(
        "36 35 98:0 / {} rw - {kind} /dev/sda1 rw\n",
        point.to_string_lossy().replace(' ', "\\040")
    )
}
use std::{
    cell::RefCell,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};
fn until(main: &MainLoop, condition: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !condition() {
        main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < end, "monitor condition timed out");
        thread::sleep(Duration::from_millis(2));
    }
}
fn run_for(main: &MainLoop, duration: Duration) {
    let end = Instant::now() + duration;
    while Instant::now() < end {
        main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(2));
    }
}
#[test]
fn source_watch_any_trash_with_real_worker_and_directory_watches() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    let home = f.0.join("Trash");
    let volume = f.0.join("volume");
    fs::create_dir(&volume).unwrap();
    let mount = f.0.join("mountinfo");
    fs::write(&mount, line(&volume, "ext4")).unwrap();
    let monitor = TrashMonitor::new(main.event_loop(), mount, home.clone());
    let transitions = Rc::new(RefCell::new(vec![]));
    let _subscription = monitor.empty_changed.connect({
        let weak = Rc::downgrade(&monitor);
        let t = transitions.clone();
        move |_| {
            t.borrow_mut().push(weak.upgrade().unwrap().is_empty());
        }
    });
    run_for(&main, Duration::from_millis(100));
    assert!(monitor.is_empty());
    let files = volume.join(format!(
        ".Trash-{}/files",
        rustix::process::getuid().as_raw()
    ));
    fs::create_dir_all(&files).unwrap();
    fs::write(files.join("note.txt"), "x").unwrap();
    until(&main, || !monitor.is_empty());
    fs::remove_file(files.join("note.txt")).unwrap();
    until(&main, || monitor.is_empty());
    fs::create_dir_all(home.join("files")).unwrap();
    run_for(&main, Duration::from_millis(100));
    fs::write(home.join("files/old.txt"), "x").unwrap();
    until(&main, || !monitor.is_empty());
    fs::remove_file(home.join("files/old.txt")).unwrap();
    until(&main, || monitor.is_empty());
    assert_eq!(*transitions.borrow(), [false, true, false, true]);
    assert!(!monitor.is_retrying());
    let weak = Rc::downgrade(&monitor);
    drop(monitor);
    assert!(weak.upgrade().is_none());
    fs::write(home.join("files/late.txt"), "x").unwrap();
    run_for(&main, Duration::from_millis(70));
    assert_eq!(*transitions.borrow(), [false, true, false, true]);
}
#[test]
fn source_execute_only_parent_is_not_a_retrying_watch() {
    if rustix::process::getuid().as_raw() == 0 {
        return;
    }
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    let volume = f.0.join("hidden");
    let home = f.0.join("Trash");
    let files = volume.join(format!(
        ".Trash-{}/files",
        rustix::process::getuid().as_raw()
    ));
    fs::create_dir_all(&files).unwrap();
    fs::write(files.join("note"), "x").unwrap();
    fs::set_permissions(&volume, fs::Permissions::from_mode(0o100)).unwrap();
    struct Restore(PathBuf);
    impl Drop for Restore {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }
    let _restore = Restore(volume.clone());
    let mount = f.0.join("mountinfo");
    fs::write(&mount, line(&volume, "ext4")).unwrap();
    let monitor = TrashMonitor::new(main.event_loop(), mount, home);
    until(&main, || !monitor.is_empty());
    assert!(!monitor.is_retrying());
    fs::remove_file(files.join("note")).unwrap();
    until(&main, || monitor.is_empty());
    assert!(!monitor.is_retrying());
}
