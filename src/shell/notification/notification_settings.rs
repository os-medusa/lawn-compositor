// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::shell::common::{
    applications::Applications,
    file_thread::{run_on_file_thread, write_settings},
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    locale::Locale,
    settings::Settings,
    signal::{Signal, Subscription},
    thread_pool::Job,
    url,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::PathBuf,
    rc::Rc,
};
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum ApplicationMode {
    #[default]
    Banners = 0,
    CenterOnly = 1,
    Off = 2,
}
impl ApplicationMode {
    fn from_number(v: i64) -> Self {
        match v {
            1 => Self::CenterOnly,
            2 => Self::Off,
            _ => Self::Banners,
        }
    }
}
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Application {
    pub key: String,
    pub name: String,
    pub icon: String,
    pub mode: ApplicationMode,
}
pub struct NotificationSettings {
    apps: Rc<dyn Applications>,
    path: PathBuf,
    is_ready: Cell<bool>,
    disturb: Cell<bool>,
    entries: RefCell<BTreeMap<String, Application>>,
    load: RefCell<Job>,
    apps_changed: RefCell<Subscription>,
    pub ready: Signal<()>,
    pub do_not_disturb_changed: Signal<()>,
    pub applications_changed: Signal<()>,
}
const GROUP: &str = "Notifications/Applications";
fn application_group(key: &str) -> String {
    format!("{GROUP}/{}", url::percent_encoded(key.as_bytes(), ""))
}
fn load(path: PathBuf) -> (bool, BTreeMap<String, Application>) {
    let settings = Settings::new(path);
    let mut entries = BTreeMap::new();
    for group in settings.child_groups(GROUP) {
        let prefix = format!("{GROUP}/{group}/");
        let key = String::from_utf8_lossy(&url::percent_decoded(group)).into_owned();
        let app = Application {
            key: key.clone(),
            name: settings.string_value(&format!("{prefix}Name"), ""),
            icon: settings.string_value(&format!("{prefix}Icon"), ""),
            mode: ApplicationMode::from_number(settings.int_value(&format!("{prefix}Mode"), 0)),
        };
        entries.entry(key).or_insert(app);
    }
    (
        settings.bool_value("Notifications/DoNotDisturb", false),
        entries,
    )
}
impl NotificationSettings {
    pub fn new(ev: &Rc<EventLoop>, apps: Rc<dyn Applications>, path: PathBuf) -> Rc<Self> {
        let s = Rc::new(Self {
            apps: apps.clone(),
            path: path.clone(),
            is_ready: Default::default(),
            disturb: Default::default(),
            entries: Default::default(),
            load: Default::default(),
            apps_changed: Default::default(),
            ready: Default::default(),
            do_not_disturb_changed: Default::default(),
            applications_changed: Default::default(),
        });
        let weak = Rc::downgrade(&s);
        *s.load.borrow_mut() = run_on_file_thread(
            ev,
            move || load(path),
            move |(d, entries)| {
                let Some(s) = weak.upgrade() else {
                    return;
                };
                for (k, v) in entries {
                    s.entries.borrow_mut().entry(k).or_insert(v);
                }
                if !s.is_ready.get() {
                    s.disturb.set(s.disturb.get() || d);
                }
                s.is_ready.set(true);
                s.ready.emit(());
                if s.disturb.get() {
                    s.do_not_disturb_changed.emit(());
                }
                s.applications_changed.emit(());
            },
        );
        let weak = Rc::downgrade(&s);
        *s.apps_changed.borrow_mut() = apps.changed().connect(move |()| {
            if let Some(s) = weak.upgrade() {
                s.applications_changed.emit(());
            }
        });
        s
    }
    pub fn is_ready(&self) -> bool {
        self.is_ready.get()
    }
    pub fn do_not_disturb(&self) -> bool {
        self.disturb.get()
    }
    pub fn set_do_not_disturb(&self, v: bool) {
        if self.disturb.replace(v) == v {
            return;
        }
        write_settings(self.path.clone(), move |s| {
            s.set_bool("Notifications/DoNotDisturb", v)
        });
        self.do_not_disturb_changed.emit(());
    }
    pub fn application_mode(&self, key: &str) -> ApplicationMode {
        self.entries
            .borrow()
            .get(key)
            .map(|a| a.mode)
            .unwrap_or_default()
    }
    pub fn set_application_mode(&self, key: &str, mode: i32) {
        let mode = ApplicationMode::from_number(i64::from(mode));
        let mut entries = self.entries.borrow_mut();
        let Some(a) = entries.get_mut(key) else {
            return;
        };
        if key.is_empty() || a.mode == mode {
            return;
        }
        a.mode = mode;
        drop(entries);
        let group = application_group(key);
        write_settings(self.path.clone(), move |s| {
            s.set_int(&format!("{group}/Mode"), mode as i32)
        });
        self.applications_changed.emit(());
    }
    pub fn note_application(&self, key: &str, name: &str, icon: &str) {
        if key.is_empty() || !self.apps.by_id(key).is_some_and(|e| !e.hidden) {
            return;
        }
        let mut entries = self.entries.borrow_mut();
        let a = entries.entry(key.into()).or_insert_with(|| Application {
            key: key.into(),
            ..Default::default()
        });
        if a.name == name && a.icon == icon {
            return;
        }
        a.name = name.into();
        a.icon = icon.into();
        drop(entries);
        let (group, name, icon) = (application_group(key), name.to_owned(), icon.to_owned());
        write_settings(self.path.clone(), move |s| {
            s.set_value(&format!("{group}/Name"), &name);
            s.set_value(&format!("{group}/Icon"), &icon);
        });
        self.applications_changed.emit(());
    }
    pub fn applications(&self) -> Vec<Application> {
        let mut rows: Vec<_> = self
            .entries
            .borrow()
            .iter()
            .filter_map(|(key, stored)| {
                let e = self.apps.by_id(key).filter(|e| !e.hidden)?;
                let mut a = stored.clone();
                if !e.no_display {
                    a.name = e.name.clone();
                }
                if !e.icon.is_empty() {
                    a.icon = e.icon.clone();
                }
                if a.name.is_empty() {
                    a.name = key.clone();
                }
                Some(a)
            })
            .collect();
        let locale = Locale::system();
        rows.sort_by(|a, b| locale.compare(&a.name, &b.name));
        rows
    }
}
