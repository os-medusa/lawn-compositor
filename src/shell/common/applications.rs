// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::{
    base::{
        application_registry::ApplicationRegistry,
        desktop_entry::DesktopEntry,
        event_loop::EventLoop,
        file_watcher::FileWatch,
        locale::Locale,
        paths,
        signal::{Signal, Subscription},
        timer::Timer,
    },
    ui::icon::reload_theme_icons,
};
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::Duration,
};
pub type DesktopEntryPtr = Rc<DesktopEntry>;
pub trait Applications {
    fn is_loading(&self) -> bool;
    fn by_id(&self, id: &str) -> Option<DesktopEntryPtr>;
    fn by_path(&self, path: &Path) -> Option<DesktopEntryPtr>;
    fn resolve_window(
        &self,
        app_id: &str,
        window_class: &str,
        executable_path: &str,
        executable_name: &str,
    ) -> Option<DesktopEntryPtr>;
    fn applications(&self) -> Vec<DesktopEntryPtr>;
    fn changed(&self) -> &Signal<()>;
}
pub struct RegistryApplications {
    this: Weak<Self>,
    registry: Rc<ApplicationRegistry>,
    applications: RefCell<Vec<DesktopEntryPtr>>,
    changed: Signal<()>,
    subscription: RefCell<Option<Subscription>>,
    icon_roots: Vec<PathBuf>,
    icon_watches: RefCell<Vec<FileWatch>>,
    ev: Rc<EventLoop>,
    icon_reload_timer: Rc<Timer>,
}
impl RegistryApplications {
    pub fn new(ev: &Rc<EventLoop>) -> Rc<Self> {
        Self::with_registry(
            ev,
            ApplicationRegistry::instance(ev),
            vec![
                paths::data_home().join("icons"),
                paths::home().join(".icons"),
            ],
        )
    }
    pub fn with_registry(
        ev: &Rc<EventLoop>,
        registry: Rc<ApplicationRegistry>,
        icon_roots: Vec<PathBuf>,
    ) -> Rc<Self> {
        let apps = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            registry,
            applications: RefCell::default(),
            changed: Signal::default(),
            subscription: RefCell::default(),
            icon_roots,
            icon_watches: RefCell::default(),
            ev: ev.clone(),
            icon_reload_timer: Timer::new(ev),
        });
        apps.update();
        apps.icon_reload_timer.set_single_shot(true);
        apps.icon_reload_timer.on_timeout({
            let weak = apps.this.clone();
            move |_| {
                if let Some(a) = weak.upgrade() {
                    a.watch_icon_directories();
                    reload_theme_icons();
                    a.changed.emit(());
                }
            }
        });
        apps.watch_icon_directories();
        let weak = apps.this.clone();
        let subscription = apps.registry.changed.connect(move |_| {
            if let Some(a) = weak.upgrade() {
                reload_theme_icons();
                a.update();
                a.changed.emit(());
            }
        });
        *apps.subscription.borrow_mut() = Some(subscription);
        apps
    }
    fn update(&self) {
        let mut applications = self.registry.applications();
        let locale = Locale::system();
        for entry in self.registry.entries() {
            if !entry.bundle || !entry.exec.is_empty() || entry.hidden || entry.no_display {
                continue;
            }
            let position = applications.partition_point(|other| {
                locale.compare(&entry.name, &other.name) != std::cmp::Ordering::Less
            });
            applications.insert(position, entry);
        }
        self.applications.replace(applications);
    }
    fn schedule_icon_reload(&self) {
        let _ = self
            .icon_reload_timer
            .start_with(Duration::from_millis(200));
    }
    fn add_watch(&self, path: &Path) {
        let weak = self.this.clone();
        let overflow = weak.clone();
        if let Ok(watch) = FileWatch::directory(
            &self.ev,
            path,
            move |_| {
                if let Some(a) = weak.upgrade() {
                    a.schedule_icon_reload();
                }
            },
            Some(Rc::new(move || {
                if let Some(a) = overflow.upgrade() {
                    a.schedule_icon_reload();
                }
            })),
        ) {
            self.icon_watches.borrow_mut().push(watch);
        }
    }
    fn watch_icon_directories(&self) {
        self.icon_watches.borrow_mut().clear();
        for root in &self.icon_roots {
            if !root.is_dir() {
                if let Some(parent) = root.parent()
                    && !parent.as_os_str().is_empty()
                    && parent.is_dir()
                {
                    self.add_watch(parent);
                }
                continue;
            }
            self.add_watch(root);
            let mut stack = vec![(root.clone(), 0)];
            while let Some((dir, depth)) = stack.pop() {
                if depth >= 3 {
                    continue;
                }
                for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        self.add_watch(&path);
                        stack.push((path, depth + 1));
                    }
                }
            }
        }
    }
}
impl Applications for RegistryApplications {
    fn is_loading(&self) -> bool {
        self.registry.is_loading()
    }
    fn by_id(&self, id: &str) -> Option<DesktopEntryPtr> {
        if id.is_empty() {
            None
        } else {
            self.registry.by_id(id)
        }
    }
    fn by_path(&self, path: &Path) -> Option<DesktopEntryPtr> {
        if path.as_os_str().is_empty() {
            None
        } else {
            self.registry.by_path(path)
        }
    }
    fn resolve_window(
        &self,
        app_id: &str,
        window_class: &str,
        executable_path: &str,
        executable_name: &str,
    ) -> Option<DesktopEntryPtr> {
        self.registry
            .resolve_window(app_id, window_class, executable_path, executable_name)
    }
    fn applications(&self) -> Vec<DesktopEntryPtr> {
        self.applications.borrow().clone()
    }
    fn changed(&self) -> &Signal<()> {
        &self.changed
    }
}
