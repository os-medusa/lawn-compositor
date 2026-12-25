// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::core::preferences::preferences_file;
use lawn_toolkit::base::{paths, settings::Settings, signal::Signal};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
const SELECTION_KEY: &str = "InputMethod/inputMethod";
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputMethodProvider {
    pub id: String,
    pub path: PathBuf,
    pub command: Vec<String>,
}
fn is_space(c: char) -> bool {
    c == ' ' || ('\t'..='\r').contains(&c)
}
fn unescape(value: &str) -> String {
    let mut result = String::new();
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            result.push(c);
            continue;
        }
        let Some(n) = chars.next() else {
            result.push(c);
            break;
        };
        match n {
            's' => result.push(' '),
            'n' => result.push('\n'),
            't' => result.push('\t'),
            'r' => result.push('\r'),
            '\\' => result.push('\\'),
            _ => {
                result.push('\\');
                result.push(n);
            }
        }
    }
    result
}
fn read_desktop_entry(path: &Path) -> BTreeMap<String, String> {
    let Ok(contents) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let mut entry = BTreeMap::new();
    let mut in_group = false;
    for line in contents.split('\n') {
        let line = line.trim_matches(is_space);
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
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !in_group || key.is_empty() {
            continue;
        }
        let key = key.trim_matches(is_space);
        if !key.contains('[') {
            entry
                .entry(key.to_owned())
                .or_insert_with(|| value.trim_matches(is_space).to_owned());
        }
    }
    entry
}
fn resolve_executable(program: &str) -> Option<PathBuf> {
    if program.is_empty() || !program.starts_with('/') {
        return paths::find_executable(program);
    }
    let path = PathBuf::from(program);
    if fs::metadata(&path).is_ok_and(|m| m.is_file())
        && rustix::fs::access(&path, rustix::fs::Access::EXEC_OK).is_ok()
    {
        Some(path)
    } else {
        None
    }
}
pub fn parse_desktop_exec(exec: &str) -> Vec<String> {
    // Toolkit DesktopEntry parser is intentionally different (single quotes
    // and other escapes); preserve this source launcher's narrower grammar.
    let text = unescape(exec);
    let mut args = vec![];
    let mut current = String::new();
    let mut quoted = false;
    let mut pending = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '\\' && chars.peek().is_some_and(|n| "\"\x60$\\".contains(*n)) {
                current.push(chars.next().unwrap());
            } else if c == '"' {
                quoted = false;
            } else {
                current.push(c);
            }
        } else if c == '"' {
            quoted = true;
            pending = true;
        } else if is_space(c) {
            if pending || !current.is_empty() {
                args.push(std::mem::take(&mut current));
            }
            pending = false;
        } else {
            current.push(c);
        }
    }
    if quoted {
        return vec![];
    }
    if pending || !current.is_empty() {
        args.push(current);
    }
    args.into_iter()
        .filter(|a| !(a.len() == 2 && a.as_bytes()[0] == b'%' && a.as_bytes()[1] != b'%'))
        .map(|a| a.replace("%%", "%"))
        .collect()
}
fn desktop_files(directory: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') {
                continue;
            }
            let kind = entry.file_type()?;
            // The source follows file symlinks for is_regular_file, but
            // recursive_directory_iterator does not follow directory symlinks.
            let path = entry.path();
            let regular = if kind.is_symlink() {
                match fs::metadata(&path) {
                    Ok(metadata) => metadata.is_file(),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                    Err(error) => return Err(error),
                }
            } else {
                kind.is_file()
            };
            if regular && name.to_ascii_lowercase().ends_with(".desktop") {
                out.push(path.clone());
            }
            if kind.is_dir() {
                walk(&path, out)?;
            }
        }
        Ok(())
    }
    let mut out = vec![];
    // Stop enumeration at the first iterator error, as the C++ source does.
    let _ = walk(directory, &mut out);
    out.sort();
    out
}
pub fn find_input_method_providers(application_dirs: &[PathBuf]) -> Vec<InputMethodProvider> {
    let mut out = vec![];
    let mut seen = BTreeSet::new();
    for dir in application_dirs {
        for file in desktop_files(dir) {
            let Ok(relative) = file.strip_prefix(dir) else {
                continue;
            };
            let id = relative.to_string_lossy().replace('/', "-");
            if !seen.insert(id.clone()) {
                continue;
            }
            let e = read_desktop_entry(&file);
            let val = |key: &str| e.get(key).map(String::as_str).unwrap_or("");
            if val("X-KDE-Wayland-VirtualKeyboard") != "true"
                || e.get("Type").is_some_and(|v| v != "Application")
                || val("Hidden") == "true"
            {
                continue;
            }
            let try_exec = unescape(val("TryExec"));
            if !try_exec.is_empty() && resolve_executable(&try_exec).is_none() {
                continue;
            }
            let mut command = parse_desktop_exec(val("Exec"));
            let Some(program) = command.first().and_then(|p| resolve_executable(p)) else {
                continue;
            };
            command[0] = program.to_string_lossy().into_owned();
            out.push(InputMethodProvider {
                id,
                path: file,
                command,
            });
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}
pub fn standard_application_dirs() -> Vec<PathBuf> {
    std::iter::once(paths::data_home())
        .chain(paths::data_directories())
        .map(|d| d.join("applications"))
        .collect()
}
pub struct InputMethodSettings {
    settings: RefCell<Settings>,
    application_dirs: Vec<PathBuf>,
    selected: RefCell<String>,
    running: Cell<bool>,
    pub input_method_changed: Signal<()>,
    pub running_changed: Signal<()>,
    pub command_changed: Signal<()>,
}
impl InputMethodSettings {
    pub fn new(settings_file: Option<PathBuf>, application_dirs: Vec<PathBuf>) -> Self {
        let settings = Settings::new(
            settings_file
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| preferences_file("compositor")),
        );
        let selected = settings.string_value(SELECTION_KEY, "");
        Self {
            settings: RefCell::new(settings),
            application_dirs: if application_dirs.is_empty() {
                standard_application_dirs()
            } else {
                application_dirs
            },
            selected: RefCell::new(selected),
            running: Cell::new(false),
            input_method_changed: Signal::default(),
            running_changed: Signal::default(),
            command_changed: Signal::default(),
        }
    }
    fn provider(&self, id: &str) -> Option<InputMethodProvider> {
        if id.is_empty() {
            return None;
        }
        find_input_method_providers(&self.application_dirs)
            .into_iter()
            .find(|p| p.id == id)
    }
    pub fn input_method(&self) -> String {
        let selected = self.selected.borrow().clone();
        if self.provider(&selected).is_some() {
            selected
        } else {
            String::new()
        }
    }
    pub fn command(&self) -> Vec<String> {
        self.provider(&self.selected.borrow())
            .map(|p| p.command)
            .unwrap_or_default()
    }
    pub fn running(&self) -> bool {
        self.running.get()
    }
    pub fn set_running(&self, running: bool) {
        if self.running.replace(running) != running {
            self.running_changed.emit(());
        }
    }
    pub fn override_input_method(&self, id: &str) {
        self.selected.replace(id.into());
        self.input_method_changed.emit(());
        self.command_changed.emit(());
    }
    pub fn available_input_methods(&self) -> Vec<String> {
        find_input_method_providers(&self.application_dirs)
            .into_iter()
            .map(|p| p.id)
            .collect()
    }
    pub fn set_input_method(&self, id: &str) -> bool {
        if !id.is_empty() && self.provider(id).is_none() {
            return false;
        }
        let changed = self.input_method() != id;
        self.selected.replace(id.into());
        {
            let mut settings = self.settings.borrow_mut();
            settings.set_value(SELECTION_KEY, id);
            if let Err(error) = settings.sync() {
                eprintln!(
                    "Cannot persist input method settings to {:?}: {error}",
                    settings.path()
                );
            }
        }
        if changed {
            self.input_method_changed.emit(());
        }
        self.command_changed.emit(());
        true
    }
}
