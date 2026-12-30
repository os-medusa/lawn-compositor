// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::base::paths;
use std::{cell::RefCell, path::PathBuf};
thread_local! {static TEST_CONFIG_HOME:RefCell<PathBuf>=RefCell::default();}
fn config_home() -> PathBuf {
    TEST_CONFIG_HOME.with(|home| {
        let home = home.borrow();
        if home.as_os_str().is_empty() {
            paths::config_home()
        } else {
            home.clone()
        }
    })
}
pub fn preferences_directory() -> PathBuf {
    config_home().join("cutefish")
}
pub fn lawn_preferences_directory() -> PathBuf {
    config_home().join("medusium")
}
pub fn lawn_input_preferences_file(device: &str) -> PathBuf {
    lawn_preferences_directory().join(format!("ru.medusium.lawn.{device}.conf"))
}
pub fn preferences_file(process: &str) -> PathBuf {
    preferences_directory().join(format!("{process}.conf"))
}
pub fn set_config_home_for_testing(home: PathBuf) {
    TEST_CONFIG_HOME.with(|p| p.replace(home));
}
