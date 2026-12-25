// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::main_loop::MainLoop, shell::common::app_launcher::ApplicationLauncher,
};
use lawn_toolkit::base::desktop_entry::DesktopEntry;
use std::{
    cell::Cell,
    fs,
    path::PathBuf,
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
            "lawn-launch-{}-{}",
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
fn wait_for(path: &std::path::Path) -> String {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(text) = fs::read_to_string(path)
            && !text.is_empty()
        {
            return text;
        }
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(2));
    }
}
#[test]
fn source_detached_launch_preserves_token_workdir_and_argument() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    let launcher = ApplicationLauncher::new(
        main.event_loop(),
        Some(Rc::new(|| "lawn-test-token".into())),
    );
    let done = Rc::new(Cell::new(None));
    launcher.launch_command(
        &[
            "/bin/sh".into(),
            "-c".into(),
            "printf '%s|%s|%s' \"$XDG_ACTIVATION_TOKEN\" \"$PWD\" \"$1\" > result".into(),
            "sh".into(),
            "a b".into(),
        ],
        f.0.to_str().unwrap(),
        "test",
        {
            let done = done.clone();
            move |ok| done.set(Some(ok))
        },
    );
    assert_eq!(done.get(), Some(true));
    assert_eq!(
        wait_for(&f.0.join("result")),
        format!("lawn-test-token|{}|a b", f.0.display())
    );
    launcher.launch_command(&[], f.0.to_str().unwrap(), "test", {
        let done = done.clone();
        move |ok| done.set(Some(ok))
    });
    assert_eq!(done.get(), Some(false));
    let entry = DesktopEntry {
        exec: "".into(),
        ..Default::default()
    };
    launcher.launch(&entry, &[], {
        let done = done.clone();
        move |ok| done.set(Some(ok))
    });
    assert_eq!(done.get(), Some(false));
    assert!(!launcher.quit_application("test"));
    assert!(!ApplicationLauncher::open_in_file_manager("test"));
}
