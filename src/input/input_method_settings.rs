// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::dbus_export::{DBusExport, local};
use crate::{core::preferences::preferences_file, ipc::local_dispatch::LocalProxy};
use lawn_toolkit::base::{
    dbus::Connection, event_loop::EventLoop, paths, settings::Settings, signal::Signal,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    rc::Rc,
};
use zbus::object_server::SignalEmitter;
const SERVICE: &str = "org.cutefish.InputMethod1";
const PATH: &str = "/org/cutefish/InputMethod1";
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
    export: RefCell<Option<DBusExport<Wire, Self>>>,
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
            export: Default::default(),
            input_method_changed: Signal::default(),
            running_changed: Signal::default(),
            command_changed: Signal::default(),
        }
    }
    pub fn register_with_bus(self: &Rc<Self>, ev: &Rc<EventLoop>, connection: Connection) -> bool {
        if self.export.borrow().is_some() {
            return true;
        }
        let Some(export) = DBusExport::publish(
            self,
            ev,
            connection,
            SERVICE,
            PATH,
            "input method settings",
            |owner| Wire { owner },
        ) else {
            return false;
        };
        self.export.replace(Some(export));
        true
    }
    pub fn unregister_service(&self) {
        self.export.take();
    }
    fn notify(&self, signal: &Signal<()>, member: &str) {
        signal.emit(());
        if let Some(export) = self.export.borrow().as_ref() {
            export.emit_signal(member);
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
            self.notify(&self.running_changed, "runningChanged");
        }
    }
    pub fn override_input_method(&self, id: &str) {
        self.selected.replace(id.into());
        self.notify(&self.input_method_changed, "inputMethodChanged");
        self.notify(&self.command_changed, "commandChanged");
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
            self.notify(&self.input_method_changed, "inputMethodChanged");
        }
        self.notify(&self.command_changed, "commandChanged");
        true
    }
}

struct Wire {
    owner: LocalProxy<InputMethodSettings>,
}
#[zbus::interface(name = "org.cutefish.InputMethod1")]
impl Wire {
    #[zbus(property(emits_changed_signal = "false"), name = "inputMethod")]
    async fn input_method(&self) -> zbus::fdo::Result<String> {
        local(&self.owner, |s| s.input_method()).await
    }
    #[zbus(property(emits_changed_signal = "false"), name = "running")]
    async fn running(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, |s| s.running()).await
    }
    #[zbus(name = "availableInputMethods")]
    async fn available_input_methods(&self) -> zbus::fdo::Result<Vec<String>> {
        local(&self.owner, |s| s.available_input_methods()).await
    }
    #[zbus(name = "setInputMethod", out_args("result"))]
    async fn set_input_method(&self, id: String) -> zbus::fdo::Result<bool> {
        local(&self.owner, move |s| s.set_input_method(&id)).await
    }
    #[zbus(signal, name = "inputMethodChanged")]
    async fn input_method_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal, name = "runningChanged")]
    async fn running_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal, name = "commandChanged")]
    async fn command_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

// Real isolated source service. The setting is persisted to a temporary
// file, never launches an input method or connects to the user's bus.
#[cfg(test)]
mod wire_tests {
    use super::*;
    use std::{
        future::Future,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };
    use zbus::{
        Guid,
        connection::{Builder, socket::Channel},
    };

    struct Ready;
    #[zbus::interface(name = "org.lawn.TestReady")]
    impl Ready {
        fn ping(&self) -> bool {
            true
        }
    }

    fn run<T: Send + 'static>(
        ev: &EventLoop,
        future: impl Future<Output = T> + Send + 'static,
    ) -> T {
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let _ = tx.send(async_io::block_on(future));
        });
        let end = Instant::now() + Duration::from_secs(4);
        loop {
            match rx.try_recv() {
                Ok(result) => {
                    worker.join().unwrap();
                    return result;
                }
                Err(mpsc::TryRecvError::Disconnected) => panic!("private input-method peer failed"),
                _ => {}
            }
            ev.dispatch().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn source_input_method_service_properties_and_selection_on_private_peer() {
        struct Temp(PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = Temp(std::env::temp_dir().join(format!(
            "lawn-ime-wire-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        fs::create_dir(&root.0).unwrap();
        fs::write(root.0.join("test.desktop"), "[Desktop Entry]\nType=Application\nName=Fixture\nExec=/bin/true\nX-KDE-Wayland-VirtualKeyboard=true\n").unwrap();
        let settings = Rc::new(InputMethodSettings::new(
            Some(root.0.join("compositor.conf")),
            vec![root.0.clone()],
        ));
        let ev = EventLoop::new().unwrap();
        let (host, peer) = async_io::block_on(async {
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            let host = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.10")
                .unwrap()
                .serve_at("/org/lawn/TestReady", Ready)
                .unwrap()
                .build()
                .await
                .unwrap();
            let peer = Builder::authenticated_socket(b, guid)
                .unwrap()
                .p2p()
                .unique_name(":1.11")
                .unwrap()
                .build()
                .await
                .unwrap();
            (Connection::from_native(host), Connection::from_native(peer))
        });
        assert!(
            async_io::block_on(
                peer.proxy(":1.10", "/org/lawn/TestReady", "org.lawn.TestReady")
                    .call::<_, bool>("Ping", &())
            )
            .unwrap()
        );
        assert!(settings.register_with_bus(&ev, host.clone()));
        let proxy = peer.proxy(":1.10", PATH, SERVICE);
        let p = proxy.clone();
        let entries = run(&ev, async move {
            p.call::<_, Vec<String>>("availableInputMethods", &()).await
        })
        .unwrap();
        assert_eq!(entries, ["test.desktop"]);
        let p = proxy.clone();
        assert!(
            !run(&ev, async move {
                p.call::<_, bool>("setInputMethod", &("missing.desktop",))
                    .await
            })
            .unwrap()
        );
        let p = proxy.clone();
        assert!(
            run(&ev, async move {
                p.call::<_, bool>("setInputMethod", &("test.desktop",))
                    .await
            })
            .unwrap()
        );
        let p = proxy.clone();
        let selected: String = run(&ev, async move { p.get_property("inputMethod").await })
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(selected, "test.desktop");
        settings.set_running(true);
        let p = proxy.clone();
        let running: bool = run(&ev, async move { p.get_property("running").await })
            .unwrap()
            .try_into()
            .unwrap();
        assert!(running);
        settings.unregister_service();
        let removed = run(&ev, async move { proxy.get_property("inputMethod").await });
        assert!(removed.is_err());
    }
}
