// Copyright 2026 Jordi Gomez <gnugomez@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use crate::core::preferences::preferences_file;
use lawn_toolkit::base::settings::Settings;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    time::SystemTime,
};
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EffectPreferences {
    pub genie_duration_ms: f64,
    pub genie_grid_resolution: f64,
}
impl Default for EffectPreferences {
    fn default() -> Self {
        Self {
            genie_duration_ms: 490.,
            genie_grid_resolution: 30.,
        }
    }
}
#[derive(Default)]
pub struct Cache {
    path: PathBuf,
    loaded: Option<SystemTime>,
    value: EffectPreferences,
}
impl Cache {
    pub fn read(&mut self, path: &Path) -> EffectPreferences {
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        // Source reads missing files again, and reuses values precisely if
        // the successfully-read timestamp matches. Per-thread config paths
        // can be redirected in tests without leaking another fixture's cache.
        if self.path == path && self.loaded.is_some() && self.loaded == modified {
            return self.value;
        }
        self.loaded = modified;
        self.path = path.to_owned();
        let s = Settings::new(path.to_owned());
        self.value = EffectPreferences {
            genie_duration_ms: s.int_value("Effects/GenieDuration", 490).clamp(50, 5000) as f64,
            genie_grid_resolution: s.int_value("Effects/GenieGridResolution", 30).clamp(4, 200)
                as f64,
        };
        self.value
    }
}
thread_local! {static PREFERENCES:RefCell<Cache>=Default::default();}
pub fn effect_preferences() -> EffectPreferences {
    PREFERENCES.with(|c| c.borrow_mut().read(&preferences_file("compositor")))
}
