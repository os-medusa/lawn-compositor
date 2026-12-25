// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::shell::{
    common::file_thread::{wait_for_file_thread, write_settings},
    dock::pinned_applications::{defaults, load, save},
};
use lawn_toolkit::base::settings::Settings;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "lawn-pins-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        wait_for_file_thread();
        let _ = fs::remove_dir_all(&self.0);
    }
}
#[test]
fn source_pins_missing_empty_order_and_shared_settings() {
    let f = Fixture::new();
    let path = f.0.join("shell.conf");
    assert_eq!(
        defaults(),
        [
            "cutefish-overview",
            "cutefish-filemanager",
            "cutefish-terminal",
            "chromium",
            "cutefish-settings",
            "cutefish-clock",
            "cutefish-calendar",
            "cutefish-calculator",
            "cutefish-debinstaller",
            "cutefish-screenshot",
            "cutefish-videoplayer"
        ]
    );
    assert_eq!(load(&path), None);
    fs::write(
        &path,
        "[Dock]\nIconSize=72\nPinned=terminal, gone, files\n[Other]\nValue=keep\n",
    )
    .unwrap();
    assert_eq!(load(&path).unwrap(), ["terminal", "gone", "files"]);
    save(path.clone(), vec!["/tmp/Bundle.app".into(), "files".into()]);
    write_settings(path.clone(), |settings| {
        settings.set_int("Dock/IconSize", 64)
    });
    wait_for_file_thread();
    assert_eq!(load(&path).unwrap(), ["/tmp/Bundle.app", "files"]);
    let settings = Settings::new(&path);
    assert_eq!(settings.int_value("Dock/IconSize", 0), 64);
    assert_eq!(settings.string_value("Other/Value", ""), "keep");
    save(path.clone(), vec![]);
    wait_for_file_thread();
    assert_eq!(load(&path), Some(vec![]));
}
