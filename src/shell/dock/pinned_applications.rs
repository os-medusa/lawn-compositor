// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::shell::common::file_thread::write_settings;
use lawn_toolkit::base::settings::Settings;
use std::path::{Path, PathBuf};

const KEY: &str = "Dock/Pinned";
pub fn defaults() -> &'static [&'static str] {
    &[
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
        "cutefish-videoplayer",
    ]
}
pub fn load(path: &Path) -> Option<Vec<String>> {
    let settings = Settings::new(path);
    settings
        .contains(KEY)
        .then(|| settings.string_list_value(KEY, &[]))
}
pub fn save(path: PathBuf, ids: Vec<String>) {
    write_settings(path, move |settings| settings.set_string_list(KEY, &ids));
}
