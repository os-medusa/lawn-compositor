// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Source remembered_apps.cpp: executable identity is a specific file, not
//! just a path or arbitrary interpreter. No default process filesystem or
//! settings file; only the host may supply these.
mod service;
use lawn_toolkit::base::{
    dbus::Connection, event_loop::EventLoop, json::Value, settings::Settings, signal::Signal,
};
use std::rc::Rc;
use std::{
    cell::RefCell,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
const KEY: &str = "ComputerControl/AllowedApps";
const RUNS_ANYTHING: [&str; 20] = [
    "bash", "bun", "busybox", "dash", "deno", "env", "fish", "ksh", "lua", "node", "nodejs",
    "perl", "php", "python", "ruby", "sh", "sudo", "systemd", "tcsh", "zsh",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentApplication {
    pub path: String,
    pub file: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AllowedApp {
    pub path: String,
    pub name: String,
    pub app_id: String,
}
#[derive(Clone, Debug)]
struct Entry {
    application: AgentApplication,
    name: String,
    app_id: String,
}
pub fn parent_process_from_stat(text: &str) -> Option<i64> {
    let rest = text.rsplit_once(')')?.1;
    let mut fields = rest.split_ascii_whitespace();
    fields.next()?;
    fields.next()?.parse().ok()
}
fn runs_anything(name: &str) -> bool {
    let stem = name
        .split(|c: char| c.is_ascii_digit() || matches!(c, '.' | '-'))
        .next()
        .unwrap_or("");
    RUNS_ANYTHING.contains(&stem)
}
/// The host supplies the process identity source; fixtures can use a private
/// fake proc directory. The parent, not an agent-supplied app label, is checked.
pub struct ProcessIdentity {
    root: PathBuf,
}
impl ProcessIdentity {
    pub fn new(proc_root: PathBuf) -> Self {
        Self { root: proc_root }
    }
    pub fn application_of(&self, pid: i64) -> Option<AgentApplication> {
        if pid <= 0 {
            return None;
        }
        let stat = self.root.join(pid.to_string()).join("stat");
        let parent = parent_process_from_stat(&fs::read_to_string(stat).ok()?)?;
        if parent <= 1 {
            return None;
        }
        let exe = self.root.join(parent.to_string()).join("exe");
        let target = fs::read_link(&exe).ok()?;
        let path = target.to_str()?.to_owned();
        if path.is_empty()
            || !target.is_absolute()
            || path.ends_with(" (deleted)")
            || runs_anything(target.file_name()?.to_str()?)
        {
            return None;
        }
        let file = fs::metadata(&exe).ok()?;
        if !file.is_file() || fs::read_link(exe).ok()? != target {
            return None;
        }
        Some(AgentApplication {
            path,
            file: format!(
                "{}:{}:{}.{}",
                file.dev(),
                file.ino(),
                file.ctime(),
                file.ctime_nsec()
            ),
        })
    }
}
pub struct RememberedApps {
    settings: RefCell<Settings>,
    service: RefCell<Option<service::Service>>,
    entries: RefCell<Vec<Entry>>,
    pub changed: Signal<()>,
}
impl RememberedApps {
    pub fn new(path: impl AsRef<Path>) -> Self {
        let settings = Settings::new(path.as_ref());
        let mut entries = vec![];
        if let Some(Value::Array(stored)) = Value::parse(&settings.string_value(KEY, "")) {
            for v in stored {
                let path = v["path"].as_str("").to_owned();
                let file = v["file"].as_str("").to_owned();
                if !path.is_empty() && !file.is_empty() {
                    entries.push(Entry {
                        application: AgentApplication { path, file },
                        name: v["name"].as_str("").into(),
                        app_id: v["app_id"].as_str("").into(),
                    });
                }
            }
        }
        Self {
            settings: settings.into(),
            service: Default::default(),
            entries: entries.into(),
            changed: Default::default(),
        }
    }
    /// Optional explicit host bus; no ambient system settings exported.
    pub fn register_service(self: &Rc<Self>, ev: &Rc<EventLoop>, bus: Option<&Connection>) -> bool {
        if self.service.borrow().is_some() {
            return true;
        }
        let Some(bus) = bus else {
            return false;
        };
        let Some(service) = service::Service::register(self, ev, bus) else {
            return false;
        };
        self.service.replace(Some(service));
        true
    }
    pub fn allows(&self, application: &AgentApplication) -> bool {
        !application.path.is_empty()
            && !application.file.is_empty()
            && self
                .entries
                .borrow()
                .iter()
                .any(|e| e.application == *application)
    }
    /// Only call after the trusted user-facing prompt returned an explicit
    /// persistent permission choice. No model-side auto-remembering.
    pub fn remember(&self, application: &AgentApplication, name: &str, app_id: &str) {
        if application.path.is_empty() || application.file.is_empty() {
            return;
        }
        let mut entries = self.entries.borrow_mut();
        let e = Entry {
            application: application.clone(),
            name: name.into(),
            app_id: app_id.into(),
        };
        if let Some(old) = entries
            .iter_mut()
            .find(|old| old.application.path == application.path)
        {
            *old = e;
        } else {
            entries.push(e);
        }
        drop(entries);
        self.save();
    }
    pub fn forget(&self, path: &str) {
        let mut entries = self.entries.borrow_mut();
        let n = entries.len();
        entries.retain(|e| e.application.path != path);
        let changed = entries.len() != n;
        drop(entries);
        if changed {
            self.save();
        }
    }
    pub fn allowed_apps(&self) -> Vec<AllowedApp> {
        self.entries
            .borrow()
            .iter()
            .map(|e| AllowedApp {
                path: e.application.path.clone(),
                name: e.name.clone(),
                app_id: e.app_id.clone(),
            })
            .collect()
    }
    fn save(&self) {
        let values = Value::Array(
            self.entries
                .borrow()
                .iter()
                .map(|e| {
                    Value::object(vec![
                        ("path".into(), Value::String(e.application.path.clone())),
                        ("file".into(), Value::String(e.application.file.clone())),
                        ("name".into(), Value::String(e.name.clone())),
                        ("app_id".into(), Value::String(e.app_id.clone())),
                    ])
                })
                .collect(),
        );
        let mut s = self.settings.borrow_mut();
        if values.to_array().is_empty() {
            s.remove(KEY);
        } else {
            s.set_value(KEY, &values.serialize(true));
        }
        let _ = s.sync();
        drop(s);
        self.changed.emit(());
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        os::unix::fs::symlink,
        rc::Rc,
        sync::atomic::{AtomicU32, Ordering},
    };
    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "lawn-consent-fixture-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn application_is_specific_parent_executable_and_not_interpreter_or_replaced_file() {
        assert_eq!(parent_process_from_stat("3 (a ) name) S 27 0"), Some(27));
        assert_eq!(parent_process_from_stat("bad"), None);
        let d = Dir::new();
        let child = d.0.join("17");
        let parent = d.0.join("7");
        fs::create_dir(&child).unwrap();
        fs::create_dir(&parent).unwrap();
        fs::write(child.join("stat"), "17 (test synthetic) S 7 0 0").unwrap();
        let exe = d.0.join("fixture-agent");
        fs::write(&exe, "synthetic").unwrap();
        symlink(&exe, parent.join("exe")).unwrap();
        let identity = ProcessIdentity::new(d.0.clone());
        assert_eq!(identity.application_of(0), None);
        assert_eq!(identity.application_of(1), None);
        let a = identity.application_of(17).unwrap();
        assert_eq!(Path::new(&a.path), exe);
        let remembered = RememberedApps::new(d.0.join("compositor.conf"));
        remembered.remember(&a, "Synthetic name", "mock-app");
        let moved = d.0.join("old");
        fs::rename(&exe, &moved).unwrap();
        fs::write(&exe, "different fixture").unwrap();
        let b = identity.application_of(17).unwrap();
        assert_eq!(a.path, b.path);
        assert_ne!(a.file, b.file);
        assert!(!remembered.allows(&b));
        fs::remove_file(parent.join("exe")).unwrap();
        let interpreter = d.0.join("python3.13");
        fs::write(&interpreter, "not a real executable").unwrap();
        symlink(&interpreter, parent.join("exe")).unwrap();
        assert!(identity.application_of(17).is_none());
        fs::remove_file(parent.join("exe")).unwrap();
        let deleted = d.0.join("fixture (deleted)");
        fs::write(&deleted, "fixture").unwrap();
        symlink(&deleted, parent.join("exe")).unwrap();
        assert!(identity.application_of(17).is_none());
    }
    #[test]
    fn remembered_file_identity_across_instances_and_forget_emits_once() {
        let d = Dir::new();
        let path = d.0.join("compositor.conf");
        let app = AgentApplication {
            path: "/fixture/agent".into(),
            file: "1:2:3.4".into(),
        };
        {
            let a = RememberedApps::new(&path);
            assert!(!a.allows(&app));
            a.remember(&app, "Fixture", "app");
            assert!(a.allows(&app));
        }
        let a = RememberedApps::new(&path);
        assert!(a.allows(&app));
        assert!(!a.allows(&AgentApplication {
            path: app.path.clone(),
            file: "1:5:3.4".into()
        }));
        assert_eq!(
            a.allowed_apps(),
            [AllowedApp {
                path: app.path.clone(),
                name: "Fixture".into(),
                app_id: "app".into()
            }]
        );
        let changes = Rc::new(Cell::new(0));
        let c = changes.clone();
        let _sub = a.changed.connect(move |_| c.set(c.get() + 1));
        a.forget(&app.path);
        a.forget(&app.path);
        assert_eq!(changes.get(), 1);
        assert!(!RememberedApps::new(&path).allows(&app));
    }
}
