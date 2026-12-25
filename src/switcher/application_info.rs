// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::base::{
    application_registry::ApplicationRegistry, locale::Locale, lru_cache::LruCache, strings,
};
use std::{
    collections::HashMap,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
pub const FALLBACK_ICON: &str = "application-x-desktop";
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApplicationInfo {
    pub name: String,
    pub icon: String,
}
#[derive(Default)]
struct DesktopEntry {
    name: String,
    icon: String,
    startup_wm_class: String,
}
impl DesktopEntry {
    fn valid(&self) -> bool {
        !self.name.is_empty()
    }
}
fn read_desktop_entry(path: &Path) -> DesktopEntry {
    let Ok(contents) = fs::read_to_string(path) else {
        return DesktopEntry::default();
    };
    let locale = Locale::system().name();
    let language = locale.split('_').next().unwrap_or_default();
    let full = format!("Name[{locale}]");
    let short = format!("Name[{language}]");
    let (mut entry, mut localized, mut language_only, mut in_group) =
        (DesktopEntry::default(), String::new(), String::new(), false);
    for line in contents.lines().map(strings::trimmed) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            if in_group {
                break;
            }
            in_group = line == "[Desktop Entry]";
            continue;
        }
        if !in_group {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.is_empty() {
            continue;
        }
        let (k, v) = (strings::trimmed(k), strings::trimmed(v));
        match k {
            "Name" => entry.name = v.into(),
            "Icon" => entry.icon = v.into(),
            "StartupWMClass" => entry.startup_wm_class = v.into(),
            k if k == full => localized = v.into(),
            k if k == short => language_only = v.into(),
            _ => {}
        }
    }
    if !localized.is_empty() {
        entry.name = localized;
    } else if !language_only.is_empty() {
        entry.name = language_only;
    }
    entry
}
fn desktop_files(dir: &Path) -> Vec<PathBuf> {
    let mut names = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.path().is_file())
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            !name.starts_with('.') && name.ends_with(".desktop")
        })
        .collect::<Vec<_>>();
    names.sort_by_cached_key(|p| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_ascii_lowercase()
    });
    names
}
pub struct ApplicationInfoCache {
    dirs: Vec<PathBuf>,
    stamp: i64,
    cache: LruCache<String, ApplicationInfo>,
    wm_classes: Option<HashMap<String, PathBuf>>,
}
impl Default for ApplicationInfoCache {
    fn default() -> Self {
        Self::new(ApplicationRegistry::desktop_paths())
    }
}
impl ApplicationInfoCache {
    pub fn new(dirs: Vec<PathBuf>) -> Self {
        Self {
            dirs,
            stamp: -1,
            cache: LruCache::new(256),
            wm_classes: None,
        }
    }
    fn applications_stamp(&self) -> i64 {
        self.dirs
            .iter()
            .filter_map(|p| fs::metadata(p).ok())
            .map(|m| m.mtime().saturating_mul(1000) + m.mtime_nsec() / 1_000_000)
            .max()
            .unwrap_or(0)
            .max(0)
    }
    pub fn refresh(&mut self) {
        let stamp = self.applications_stamp();
        if self.stamp != stamp {
            self.stamp = stamp;
            self.cache.clear();
            self.wm_classes = None;
        }
    }
    pub fn lookup(&mut self, application_id: &str, fallback_name: &str) -> ApplicationInfo {
        if application_id.is_empty() {
            return ApplicationInfo {
                name: fallback_name.into(),
                icon: FALLBACK_ICON.into(),
            };
        }
        if self.stamp < 0 {
            self.refresh();
        }
        let key = application_id.to_owned();
        if let Some(v) = self.cache.find(&key) {
            return v.clone();
        }
        let mut entry = DesktopEntry::default();
        // IDs are client-provided, not filesystem paths. Restrict the source's
        // name lookup to desktop entries in the configured directories.
        if !application_id.contains('/') && application_id != "." && application_id != ".." {
            for candidate in [
                application_id.to_owned(),
                application_id.to_ascii_lowercase(),
            ] {
                for dir in &self.dirs {
                    let path = dir.join(format!("{candidate}.desktop"));
                    if path.is_file() {
                        entry = read_desktop_entry(&path);
                        break;
                    }
                }
                if entry.valid() {
                    break;
                }
            }
        }
        if !entry.valid()
            && let Some(path) = self.wm_classes().get(&application_id.to_ascii_lowercase())
        {
            entry = read_desktop_entry(path);
        }
        let info = ApplicationInfo {
            name: if entry.valid() {
                entry.name.clone()
            } else {
                key.clone()
            },
            icon: if entry.valid() && !entry.icon.is_empty() {
                entry.icon
            } else {
                FALLBACK_ICON.into()
            },
        };
        self.cache.insert(key, info.clone(), 1);
        info
    }
    fn wm_classes(&mut self) -> &HashMap<String, PathBuf> {
        self.wm_classes.get_or_insert_with(|| {
            let mut map = HashMap::new();
            for dir in self.dirs.iter().rev() {
                for path in desktop_files(dir) {
                    let e = read_desktop_entry(&path);
                    if e.valid() && !e.startup_wm_class.is_empty() {
                        map.insert(e.startup_wm_class.to_ascii_lowercase(), path);
                    }
                }
            }
            map
        })
    }
}
