// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source DockModel with the optional RunningApplications catalogue.
use super::{dock_settings::BASE_ICON_SIZE, pinned_applications};
use crate::compositor::{menu_model::MenuModel, sub_surface::SurfaceHierarchy};
use crate::shell::common::{
    app_launcher::ApplicationLauncher, applications::DesktopEntryPtr,
    file_thread::run_on_file_thread, list_model::ListModelSignals,
    running_applications::RunningApplications, task_manager::TaskManager, task_windows::TaskWindow,
    text_match::to_lower,
};
use lawn_toolkit::{
    base::{
        application_bundle::bundle_path,
        desktop_entry::DesktopEntry,
        event_loop::EventLoop,
        i18n::tr,
        signal::{Signal, Subscription},
        thread_pool::Job,
        timer::Timer,
    },
    ui::{icon::theme_icon_path, theme::Theme},
};
use std::{
    cell::{Cell, RefCell},
    path::{Component, Path, PathBuf},
    rc::{Rc, Weak},
    time::Duration,
};

pub const LAUNCHPAD_ID: &str = "cutefish-launchpad";
pub const QUIT_GRACE: Duration = Duration::from_millis(3000);
pub const UNINSTALL_GRACE: Duration = Duration::from_millis(3000);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DockItem {
    pub id: String,
    pub icon_name: String,
    pub visible_name: String,
    pub desktop_path: String,
    pub windows: Vec<u64>,
    pub running: bool,
    pub current_active: usize,
    pub is_active: bool,
    pub is_pinned: bool,
    pub fixed: bool,
    pub uninstalled: bool,
    pub missing: bool,
}
impl DockItem {
    pub fn pinnable(&self) -> bool {
        !self.fixed && !self.desktop_path.is_empty() && !self.uninstalled
    }
    fn update_from_entry(&mut self, entry: &DesktopEntry) {
        self.id = entry.id.clone();
        if !entry.icon.is_empty() {
            self.icon_name = entry.icon.clone();
        } else if entry.bundle {
            self.icon_name = "application-x-executable".into();
        }
        if !entry.name.is_empty() {
            self.visible_name = entry.name.clone();
        }
        self.desktop_path = entry.path.clone();
        if entry.should_show() || entry.bundle {
            self.uninstalled = false;
            self.missing = false;
        }
    }
    fn show_missing_bundle(&mut self) {
        self.uninstalled = true;
        self.missing = true;
    }
}
fn absolute_path(path: &str) -> PathBuf {
    let p = std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path));
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            v => out.push(v.as_os_str()),
        }
    }
    out
}
fn window_icon(theme: &Theme, client: Option<&TaskWindow>, application: &str) -> String {
    if let Some(client) = client
        && !client.icon_file.is_empty()
    {
        return client.icon_file.clone();
    }
    let lower = to_lower(application);
    if !lower.starts_with('/')
        && theme_icon_path(&theme.icon_theme, &lower, BASE_ICON_SIZE, 1.).is_some()
    {
        return lower;
    }
    "application-x-executable".into()
}
pub struct DockModel {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    hide_launchpad: RefCell<Option<Rc<dyn Fn()>>>,
    toggle_launchpad: RefCell<Option<Rc<dyn Fn()>>>,
    launched: RefCell<Option<Rc<dyn Fn(&str)>>>,
    quit_timers: RefCell<Vec<Rc<Timer>>>,
    tasks: Rc<TaskManager>,
    running: Rc<RunningApplications>,
    launcher: Rc<ApplicationLauncher>,
    pins_path: PathBuf,
    theme: RefCell<Theme>,
    items: RefCell<Vec<DockItem>>,
    loaded: Cell<bool>,
    saved_pins: RefCell<Option<Option<Vec<String>>>>,
    installed_timer: Rc<Timer>,
    pins_job: RefCell<Job>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub signals: ListModelSignals,
    pub sections_changed: Signal<()>,
    pub loaded_signal: Signal<()>,
}
impl DockModel {
    pub fn new(
        ev: &Rc<EventLoop>,
        tasks: Rc<TaskManager>,
        launcher: Rc<ApplicationLauncher>,
        pins_path: PathBuf,
        theme: Theme,
    ) -> Rc<Self> {
        let running = RunningApplications::new(ev, tasks.clone());
        let m = Rc::new_cyclic(|weak| Self {
            running: running.clone(),
            this: weak.clone(),
            ev: ev.clone(),
            hide_launchpad: RefCell::default(),
            toggle_launchpad: RefCell::default(),
            launched: RefCell::default(),
            quit_timers: RefCell::default(),
            tasks,
            launcher,
            pins_path,
            theme: RefCell::new(theme),
            items: RefCell::default(),
            loaded: Cell::new(false),
            saved_pins: RefCell::default(),
            installed_timer: Timer::new(ev),
            pins_job: RefCell::default(),
            subscriptions: RefCell::default(),
            signals: ListModelSignals::default(),
            sections_changed: Signal::default(),
            loaded_signal: Signal::default(),
        });
        m.installed_timer.set_single_shot(true);
        m.installed_timer.on_timeout({
            let weak = m.this.clone();
            move |_| {
                if let Some(m) = weak.upgrade() {
                    m.check_installed();
                }
            }
        });
        m.subscriptions
            .borrow_mut()
            .push(m.tasks.ready_changed.connect({
                let weak = m.this.clone();
                move |_| {
                    if let Some(m) = weak.upgrade() {
                        m.load();
                    }
                }
            }));
        for signal in [
            &m.tasks.application_added,
            &m.tasks.application_removed,
            &m.tasks.application_changed,
        ] {
            m.subscriptions.borrow_mut().push(signal.connect({
                let weak = m.this.clone();
                move |app| {
                    if let Some(m) = weak.upgrade() {
                        m.sync_application(&app);
                    }
                }
            }));
        }
        m.subscriptions.borrow_mut().push(
            m.tasks
                .task_windows()
                .signals()
                .active_window_changed
                .connect({
                    let weak = m.this.clone();
                    move |id| {
                        if let Some(m) = weak.upgrade() {
                            m.on_active_changed(id);
                        }
                    }
                }),
        );
        m.subscriptions
            .borrow_mut()
            .push(m.tasks.application_source().changed().connect({
                let weak = m.this.clone();
                move |_| {
                    if let Some(m) = weak.upgrade() {
                        m.on_applications_changed();
                    }
                }
            }));
        let weak = m.this.clone();
        m.subscriptions
            .borrow_mut()
            .push(running.changed.connect(move |app| {
                if let Some(m) = weak.upgrade() {
                    m.sync_application(&app);
                }
            }));
        let path = m.pins_path.clone();
        let weak = m.this.clone();
        let job = run_on_file_thread(
            ev,
            move || pinned_applications::load(&path),
            move |saved| {
                if let Some(m) = weak.upgrade() {
                    m.saved_pins.replace(Some(saved));
                    m.load();
                }
            },
        );
        drop(m.pins_job.replace(job));
        m
    }
    pub fn running_applications(&self) -> &Rc<RunningApplications> {
        &self.running
    }
    pub fn is_loaded(&self) -> bool {
        self.loaded.get()
    }
    pub fn items(&self) -> Vec<DockItem> {
        self.items.borrow().clone()
    }
    pub fn count(&self) -> i32 {
        self.items.borrow().len() as i32
    }
    pub fn at(&self, row: i32) -> Option<DockItem> {
        self.items.borrow().get(row as usize).cloned()
    }
    pub fn index_of(&self, id: &str) -> i32 {
        self.items
            .borrow()
            .iter()
            .position(|i| i.id == id)
            .map_or(-1, |i| i as i32)
    }
    fn find_by_window(&self, id: u64) -> Option<DockItem> {
        self.items
            .borrow()
            .iter()
            .find(|i| i.windows.contains(&id))
            .cloned()
    }
    fn find_by_desktop(&self, desktop_file: &str) -> (i32, Option<DesktopEntryPtr>) {
        let found = self
            .tasks
            .application_source()
            .by_path(Path::new(desktop_file))
            .or_else(|| self.tasks.application_source().by_id(desktop_file));
        let row = if let Some(entry) = &found {
            self.index_of(&entry.id)
        } else {
            if !desktop_file.is_empty() {
                let path = absolute_path(desktop_file);
                let row = self.items.borrow().iter().position(|item| {
                    !item.desktop_path.is_empty() && absolute_path(&item.desktop_path) == path
                });
                if let Some(row) = row {
                    return (row as i32, None);
                }
            }
            self.index_of(desktop_file)
        };
        (row, found)
    }
    pub fn pinned_count(&self) -> i32 {
        self.items
            .borrow()
            .iter()
            .filter(|item| item.fixed || item.is_pinned)
            .count() as i32
    }
    pub fn first_movable_row(&self) -> i32 {
        self.items
            .borrow()
            .iter()
            .take_while(|item| item.fixed)
            .count() as i32
    }
    fn changed(&self, row: i32) {
        if row >= 0 && row < self.count() {
            self.signals.data_changed.emit((row, row));
            self.sections_changed.emit(());
        }
    }
    fn load(&self) {
        if self.loaded.get() || !self.tasks.is_ready() || self.saved_pins.borrow().is_none() {
            return;
        }
        self.loaded.set(true);
        let saved = self.saved_pins.borrow().clone().unwrap();
        self.load_pins(saved);
        for app in self.tasks.applications() {
            self.sync_application(&app);
        }
        for app in self.running.applications() {
            self.sync_application(&app);
        }
        self.check_installed();
        self.loaded_signal.emit(());
    }
    fn load_pins(&self, saved: Option<Vec<String>>) {
        let mut items = vec![DockItem {
            id: LAUNCHPAD_ID.into(),
            icon_name: LAUNCHPAD_ID.into(),
            visible_name: tr("Apps"),
            fixed: true,
            ..Default::default()
        }];
        let ids = saved.clone().unwrap_or_else(|| {
            pinned_applications::defaults()
                .iter()
                .map(|s| s.to_string())
                .collect()
        });
        for id in &ids {
            let entry = self.tasks.application_source().by_id(id);
            let listed = items.iter().any(|item| item.id == *id);
            let bundle = bundle_path(id);
            if (entry.is_none() && bundle.is_none()) || listed {
                continue;
            }
            let mut item = DockItem::default();
            if let Some(entry) = entry {
                item.update_from_entry(&entry);
            } else if let Some(bundle) = bundle {
                item.id = bundle.to_string_lossy().into_owned();
                item.desktop_path = item.id.clone();
                item.visible_name = bundle
                    .file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                item.show_missing_bundle();
            }
            item.is_pinned = true;
            items.push(item);
        }
        let first = self.count();
        let added = items.len() as i32;
        self.items.borrow_mut().extend(items);
        self.signals.rows_inserted.emit((first, added));
        self.sections_changed.emit(());
        if saved.is_some_and(|saved| ((added - 1) as usize) < saved.len()) {
            self.save_pins();
        }
    }
    fn save_pins(&self) {
        let ids = self
            .items
            .borrow()
            .iter()
            .filter(|item| item.is_pinned)
            .map(|item| item.id.clone())
            .collect();
        pinned_applications::save(self.pins_path.clone(), ids);
    }
    fn on_applications_changed(&self) {
        if !self.loaded.get() || self.tasks.application_source().is_loading() {
            return;
        }
        // Snapshot ids; lookup may synchronously notify another consumer.
        let ids = self
            .items
            .borrow()
            .iter()
            .filter(|i| !i.fixed)
            .map(|i| (i.id.clone(), i.windows.is_empty()))
            .collect::<Vec<_>>();
        for (id, empty) in ids {
            let entry = if empty {
                self.tasks.application_source().by_id(&id)
            } else {
                None
            };
            let row = self.index_of(&id);
            if row < 0 {
                continue;
            }
            if let Some(entry) = entry {
                self.items.borrow_mut()[row as usize].update_from_entry(&entry);
            }
            self.changed(row);
        }
        let _ = self.installed_timer.start_with(UNINSTALL_GRACE);
    }
    fn check_installed(&self) {
        if self.tasks.application_source().is_loading() {
            return;
        }
        for row in (0..self.count()).rev() {
            let Some(item) = self.at(row) else {
                continue;
            };
            if item.fixed || item.desktop_path.is_empty() {
                continue;
            }
            let entry = self
                .tasks
                .application_source()
                .by_path(Path::new(&item.desktop_path))
                .or_else(|| self.tasks.application_source().by_id(&item.id));
            let bundle = bundle_path(&item.desktop_path).is_some();
            let uninstalled = entry.as_ref().is_none_or(|e| !e.bundle && !e.should_show());
            if item.uninstalled == uninstalled {
                continue;
            }
            let row = self.index_of(&item.id);
            if row < 0 {
                continue;
            }
            if bundle && item.is_pinned {
                if uninstalled {
                    self.items.borrow_mut()[row as usize].show_missing_bundle();
                } else if let Some(entry) = entry {
                    self.items.borrow_mut()[row as usize].update_from_entry(&entry);
                }
                self.changed(row);
                continue;
            }
            self.items.borrow_mut()[row as usize].uninstalled = uninstalled;
            if uninstalled && item.is_pinned {
                self.un_pin_at(row, self.pinned_count() - 1);
            } else {
                self.changed(row);
            }
        }
    }
    fn sync_application(&self, application: &str) {
        if !self.loaded.get() {
            return;
        }
        let windows = self.tasks.windows(application);
        let row = self.index_of(application);
        let runs_without_windows = windows.is_empty() && self.running.shows_in_dock(application);
        if windows.is_empty() && !runs_without_windows {
            let Some(item) = self.at(row) else {
                return;
            };
            if item.fixed {
                return;
            }
            if item.is_pinned {
                let mut items = self.items.borrow_mut();
                let item = &mut items[row as usize];
                item.windows.clear();
                item.running = false;
                item.current_active = 0;
                item.is_active = false;
                drop(items);
                self.changed(row);
            } else {
                self.items.borrow_mut().remove(row as usize);
                self.signals.rows_removed.emit((row, 1));
                self.sections_changed.emit(());
            }
            return;
        }
        let created = row < 0;
        let mut item = self.at(row).unwrap_or_else(|| DockItem {
            id: application.into(),
            ..Default::default()
        });
        item.windows = windows;
        item.running = true;
        let active = self.tasks.task_windows().active_window();
        let active_index = item.windows.iter().position(|id| *id == active);
        item.is_active = active_index.is_some();
        if let Some(index) = active_index {
            item.current_active = index;
        } else if item.current_active >= item.windows.len() {
            item.current_active = 0;
        }
        let entry = self.tasks.entry(application).or_else(|| {
            if runs_without_windows {
                self.running.entry(application)
            } else {
                None
            }
        });
        if let Some(entry) = entry {
            item.update_from_entry(&entry);
        } else if runs_without_windows {
            if item.visible_name.is_empty() {
                item.visible_name = application.into();
            }
            if item.icon_name.is_empty() {
                item.icon_name = to_lower(application);
            }
        } else if item.desktop_path.is_empty() {
            let client = self.tasks.task_windows().window(item.windows[0]);
            item.visible_name = client
                .as_ref()
                .filter(|c| !c.title.is_empty())
                .map_or_else(|| application.to_owned(), |c| c.title.clone());
            item.icon_name = window_icon(&self.theme.borrow(), client.as_ref(), application);
        }
        if created {
            self.items.borrow_mut().push(item);
            self.signals.rows_inserted.emit((self.count() - 1, 1));
            self.sections_changed.emit(());
        } else {
            self.items.borrow_mut()[row as usize] = item;
            self.changed(row);
        }
    }
    fn on_active_changed(&self, window: u64) {
        let count = self.count();
        for row in 0..count {
            let changed = {
                let mut items = self.items.borrow_mut();
                let Some(item) = items.get_mut(row as usize) else {
                    continue;
                };
                let active = item.windows.iter().position(|id| *id == window);
                if let Some(index) = active {
                    item.current_active = index;
                }
                let changed = item.is_active != active.is_some();
                item.is_active = active.is_some();
                changed
            };
            if changed {
                self.signals.data_changed.emit((row, row));
            }
        }
    }
    pub fn on_theme_changed(&self, theme: Theme) {
        self.theme.replace(theme);
        for row in 0..self.count() {
            let Some(item) = self.at(row) else {
                continue;
            };
            if !item.desktop_path.is_empty() || item.windows.is_empty() {
                continue;
            }
            let client = self.tasks.task_windows().window(item.windows[0]);
            let icon = window_icon(&self.theme.borrow(), client.as_ref(), &item.id);
            if icon != item.icon_name {
                self.items.borrow_mut()[row as usize].icon_name = icon;
                self.signals.data_changed.emit((row, row));
            }
        }
    }
    pub fn retranslate(&self) {
        let row = self.index_of(LAUNCHPAD_ID);
        if row >= 0 {
            self.items.borrow_mut()[row as usize].visible_name = tr("Apps");
            self.changed(row);
        }
    }
    pub fn icon_name_for_window(&self, window: u64) -> String {
        if let Some(item) = self.find_by_window(window) {
            return item.icon_name;
        }
        self.tasks
            .task_windows()
            .window(window)
            .map_or_else(String::new, |client| {
                window_icon(&self.theme.borrow(), Some(&client), &client.app_id)
            })
    }
    pub fn app_id_for_window(&self, window: u64) -> String {
        self.find_by_window(window)
            .map_or_else(String::new, |item| item.id)
    }
    pub fn add_item(&self, desktop_file: &str) {
        self.insert(desktop_file, self.count(), -1);
    }
    pub fn remove_item(&self, desktop_file: &str) {
        let (row, _) = self.find_by_desktop(desktop_file);
        if let Some(item) = self.at(row) {
            self.un_pin(&item.id);
        }
    }
    pub fn is_desktop_pinned(&self, desktop_file: &str) -> bool {
        self.at(self.find_by_desktop(desktop_file).0)
            .is_some_and(|item| item.is_pinned)
    }
    pub fn desktop_row(&self, desktop_file: &str) -> i32 {
        let (row, entry) = self.find_by_desktop(desktop_file);
        if row >= 0
            && let Some(entry) = entry
        {
            self.items.borrow_mut()[row as usize].update_from_entry(&entry);
            self.changed(row);
        }
        row
    }
    pub fn pin(&self, id: &str) {
        let row = self.index_of(id);
        if self.at(row).is_some_and(|i| !i.fixed && !i.is_pinned) {
            self.pin_at(row, self.pinned_count());
        }
    }
    pub fn un_pin(&self, id: &str) {
        let row = self.index_of(id);
        if self.at(row).is_some_and(|i| !i.fixed && i.is_pinned) {
            self.un_pin_at(row, self.pinned_count() - 1);
        }
    }
    fn un_pin_at(&self, from: i32, row: i32) {
        if from < self.first_movable_row() || from >= self.count() {
            return;
        }
        let (running, id) = {
            let mut items = self.items.borrow_mut();
            let item = &mut items[from as usize];
            item.is_pinned = false;
            (item.running, item.id.clone())
        };
        if !running {
            self.items.borrow_mut().remove(from as usize);
            self.signals.rows_removed.emit((from, 1));
            self.sections_changed.emit(());
        } else {
            self.move_item(from, row.clamp(self.pinned_count(), self.count() - 1));
            self.changed(self.index_of(&id));
        }
        self.save_pins();
    }
    pub fn pin_at(&self, from: i32, row: i32) -> bool {
        if from < self.first_movable_row() || from >= self.count() {
            return false;
        }
        let item = self.at(from).unwrap();
        if item.desktop_path.is_empty() || item.uninstalled {
            return false;
        }
        let end = self.pinned_count() - i32::from(item.is_pinned);
        self.items.borrow_mut()[from as usize].is_pinned = true;
        self.move_item(
            from,
            row.clamp(self.first_movable_row(), self.first_movable_row().max(end)),
        );
        self.changed(self.index_of(&item.id));
        self.save_pins();
        true
    }
    pub fn move_row(&self, from: i32, to: i32, commit: bool) {
        let first = self.first_movable_row();
        let count = self.count();
        if from < first || from >= count || to < first || to >= count {
            return;
        }
        let boundary = self.pinned_count();
        let pinned = self.at(from).unwrap().is_pinned;
        if pinned != (to < boundary) {
            if commit && !pinned {
                self.pin_at(from, to);
            }
            return;
        }
        self.move_item(from, to);
    }
    fn move_item(&self, from: i32, to: i32) {
        if from == to || from < 0 || to < 0 || from >= self.count() || to >= self.count() {
            return;
        }
        let mut items = self.items.borrow_mut();
        if items[from as usize].fixed || items[to as usize].fixed {
            return;
        }
        let item = items.remove(from as usize);
        items.insert(to as usize, item);
        drop(items);
        self.signals.row_moved.emit((from, to));
        self.sections_changed.emit(());
    }
    pub fn drop_application(&self, id: &str, row: i32, pinned: bool) -> bool {
        let from = self.index_of(id);
        let Some(item) = self.at(from) else {
            return false;
        };
        if item.fixed || (item.is_pinned && !pinned) {
            return false;
        }
        let to = if from < row { row - 1 } else { row };
        if pinned {
            if item.desktop_path.is_empty() {
                return false;
            }
            self.pin_at(from, to);
        } else {
            self.move_item(from, to.clamp(self.pinned_count(), self.count() - 1));
            self.save_pins();
        }
        true
    }
    pub fn insert(&self, desktop_file: &str, row: i32, existing_row: i32) -> bool {
        let (mut existing, entry) = self.find_by_desktop(desktop_file);
        if existing_row >= 0 {
            if existing_row < self.first_movable_row() || existing_row >= self.count() {
                return false;
            }
            existing = existing_row;
        }
        let row = row.clamp(
            self.first_movable_row(),
            self.first_movable_row().max(self.pinned_count()),
        );
        if existing >= 0 {
            if let Some(entry) = entry {
                self.items.borrow_mut()[existing as usize].update_from_entry(&entry);
            }
            return self.pin_at(existing, if existing < row { row - 1 } else { row });
        }
        let Some(entry) = entry else {
            return false;
        };
        let mut item = DockItem::default();
        item.update_from_entry(&entry);
        item.is_pinned = true;
        self.items.borrow_mut().insert(row as usize, item);
        self.signals.rows_inserted.emit((row, 1));
        self.sections_changed.emit(());
        self.save_pins();
        true
    }
    pub fn launcher(&self) -> &Rc<ApplicationLauncher> {
        &self.launcher
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub id: u64,
    pub title: String,
    pub active: bool,
}
impl DockModel {
    pub fn set_hide_launchpad(&self, callback: impl Fn() + 'static) {
        self.hide_launchpad.replace(Some(Rc::new(callback)));
    }
    pub fn set_toggle_launchpad(&self, callback: impl Fn() + 'static) {
        self.toggle_launchpad.replace(Some(Rc::new(callback)));
    }
    pub fn set_launched(&self, callback: impl Fn(&str) + 'static) {
        self.launched.replace(Some(Rc::new(callback)));
    }
    fn hide_launchpad(&self) {
        let callback = self.hide_launchpad.borrow().clone();
        if let Some(f) = callback {
            f();
        }
    }
    fn item_by_id(&self, id: &str) -> Option<DockItem> {
        self.at(self.index_of(id))
    }
    fn set_current_active(&self, id: &str, index: usize) {
        let row = self.index_of(id);
        if row >= 0 {
            self.items.borrow_mut()[row as usize].current_active = index;
        }
    }
    fn unhide(&self, t: &mut SurfaceHierarchy, item: &DockItem) -> bool {
        let mut hidden = false;
        for id in &item.windows {
            if self
                .tasks
                .task_windows()
                .window(*id)
                .is_some_and(|w| w.hidden)
            {
                self.tasks.task_windows().set_hidden(t, *id, false);
                hidden = true;
            }
        }
        hidden
    }
    pub fn clicked(&self, t: &mut SurfaceHierarchy, id: &str) {
        let Some(item) = self.item_by_id(id) else {
            return;
        };
        if item.id != LAUNCHPAD_ID {
            self.hide_launchpad();
        }
        if item.windows.is_empty() {
            self.open_new_instance(id);
            return;
        }
        if self.unhide(t, &item) {
            if let Some(item) = self.item_by_id(id)
                && !item.windows.is_empty()
            {
                let active = if item.current_active >= item.windows.len() {
                    0
                } else {
                    item.current_active
                };
                self.set_current_active(id, active);
                self.tasks.task_windows().activate(t, item.windows[active]);
            }
        } else if item.windows.len() > 1 {
            let active = (item.current_active + 1) % item.windows.len();
            self.set_current_active(id, active);
            self.tasks.task_windows().activate(t, item.windows[active]);
        } else {
            self.tasks.task_windows().activate(t, item.windows[0]);
        }
    }
    pub fn raise_window(&self, t: &mut SurfaceHierarchy, id: &str) {
        let Some(item) = self.item_by_id(id).filter(|i| !i.windows.is_empty()) else {
            return;
        };
        let index = if item.current_active >= item.windows.len() {
            0
        } else {
            item.current_active
        };
        self.set_current_active(id, index);
        self.hide_launchpad();
        self.unhide(t, &item);
        self.tasks.task_windows().activate(t, item.windows[index]);
    }
    pub fn activate_window(&self, t: &mut SurfaceHierarchy, window: u64) {
        let Some(item) = self.find_by_window(window) else {
            return;
        };
        self.hide_launchpad();
        if let Some(index) = item.windows.iter().position(|id| *id == window) {
            self.set_current_active(&item.id, index);
        }
        self.tasks.task_windows().activate(t, window);
    }
    pub fn windows(&self, id: &str) -> Vec<WindowInfo> {
        let Some(item) = self.item_by_id(id) else {
            return vec![];
        };
        let active = self.tasks.task_windows().active_window();
        item.windows
            .iter()
            .map(|id| {
                let title = self
                    .tasks
                    .task_windows()
                    .window(*id)
                    .map(|w| w.title)
                    .filter(|t| !t.is_empty())
                    .unwrap_or_else(|| item.visible_name.clone());
                WindowInfo {
                    id: *id,
                    title,
                    active: *id == active,
                }
            })
            .collect()
    }
    pub fn dock_menu(&self, id: &str) -> Option<Rc<dyn MenuModel>> {
        let item = self.item_by_id(id)?;
        item.windows
            .into_iter()
            .find_map(|id| self.tasks.task_windows().window(id)?.dock_menu)
    }
    pub fn open_new_instance(&self, id: &str) -> bool {
        let Some(item) = self.item_by_id(id) else {
            return false;
        };
        if item.id == LAUNCHPAD_ID {
            let callback = self.toggle_launchpad.borrow().clone();
            if let Some(f) = callback {
                f();
            }
            return true;
        }
        self.hide_launchpad();
        let entry = self.tasks.application_source().by_id(&item.id);
        match &entry {
            None if item.missing => {
                let bundle = DesktopEntry {
                    id: item.desktop_path.clone(),
                    ..Default::default()
                };
                self.launcher.launch(&bundle, &[], |_| {});
            }
            Some(e) if e.bundle && e.exec.is_empty() => {
                ApplicationLauncher::open_in_file_manager(&e.path);
            }
            Some(e) => {
                self.launcher.launch(e, &[], |_| {});
            }
            None => return false,
        }
        if !item.running && entry.as_ref().is_none_or(|e| e.startup_notify) {
            let callback = self.launched.borrow().clone();
            if let Some(f) = callback {
                f(&item.id);
            }
        }
        true // source reports dispatch; actual launch completion belongs to launcher
    }
    pub fn opens_files(&self, id: &str, mime_types: &[String]) -> bool {
        let Some(entry) = self
            .item_by_id(id)
            .and_then(|item| self.tasks.application_source().by_id(&item.id))
        else {
            return false;
        };
        !entry.exec.is_empty()
            && !mime_types.is_empty()
            && mime_types.iter().all(|ty| {
                entry.mime_types.iter().any(|listed| {
                    listed == ty
                        || lawn_toolkit::base::mime_database::inherits(ty, listed)
                        || listed
                            .strip_suffix("/*")
                            .is_some_and(|prefix| ty.starts_with(&format!("{prefix}/")))
                })
            })
    }
    pub fn open_files(&self, id: &str, paths: &[String]) -> bool {
        let Some(entry) = self
            .item_by_id(id)
            .and_then(|item| self.tasks.application_source().by_id(&item.id))
        else {
            return false;
        };
        if entry.exec.is_empty() || paths.is_empty() {
            return false;
        }
        self.hide_launchpad();
        self.launcher.launch(&entry, paths, |_| {});
        true
    }
    pub fn quit(&self, t: &mut SurfaceHierarchy, id: &str) {
        let Some(item) = self.item_by_id(id) else {
            return;
        };
        if item.windows.is_empty() {
            if item.running {
                self.running.quit(&item.id);
            }
            return;
        }
        let mut quit_ids = Vec::new();
        let mut any_process = false;
        for window in item.windows {
            let Some(client) = self.tasks.task_windows().window(window) else {
                continue;
            };
            any_process |= client.pid != 0;
            let app_id = to_lower(&client.app_id);
            if !app_id.is_empty() {
                if quit_ids.contains(&app_id) {
                    continue;
                }
                quit_ids.push(app_id);
            }
            self.tasks.task_windows().quit_application(t, window);
        }
        if any_process {
            return;
        }
        let Some(runtime_id) = self
            .tasks
            .application_source()
            .by_path(Path::new(&item.desktop_path))
            .map(|entry| entry.id.clone())
            .filter(|id| !id.is_empty())
        else {
            return;
        };
        let timer = Timer::new(&self.ev);
        timer.set_single_shot(true);
        let weak = self.this.clone();
        let id = id.to_owned();
        timer.on_timeout(move |_| {
            if let Some(m) = weak.upgrade()
                && m.item_by_id(&id).is_none_or(|i| i.windows.is_empty())
            {
                m.launcher.quit_application(&runtime_id);
            }
        });
        let _ = timer.start_with(QUIT_GRACE);
        let mut timers = self.quit_timers.borrow_mut();
        timers.retain(|timer| timer.is_active());
        timers.push(timer);
    }
}
#[cfg(test)]
mod running_integration_tests {
    use super::*;
    use crate::{
        compositor::sub_surface::SurfaceHierarchy,
        shell::common::{
            applications::Applications,
            file_thread::wait_for_file_thread,
            task_windows::{TaskWindowSignals, TaskWindows},
        },
    };
    use std::{
        fs,
        sync::atomic::{AtomicU32, Ordering},
        time::Instant,
    };
    #[derive(Default)]
    struct Registry {
        changed: Signal<()>,
    }
    impl Applications for Registry {
        fn is_loading(&self) -> bool {
            false
        }
        fn by_id(&self, id: &str) -> Option<DesktopEntryPtr> {
            (id == "fixture-desktop").then(|| {
                Rc::new(DesktopEntry {
                    id: id.into(),
                    path: "/fixture/Foo.desktop".into(),
                    icon: "application-x-executable".into(),
                    name: "Fixture App".into(),
                    exec: "/never-executed".into(),
                    ..Default::default()
                })
            })
        }
        fn by_path(&self, path: &Path) -> Option<DesktopEntryPtr> {
            (path == Path::new("/fixture/Foo.desktop"))
                .then(|| self.by_id("fixture-desktop"))
                .flatten()
        }
        fn resolve_window(&self, app: &str, _: &str, _: &str, _: &str) -> Option<DesktopEntryPtr> {
            (app == "fixture-app")
                .then(|| self.by_id("fixture-desktop"))
                .flatten()
        }
        fn applications(&self) -> Vec<DesktopEntryPtr> {
            self.by_id("fixture-desktop").into_iter().collect()
        }
        fn changed(&self) -> &Signal<()> {
            &self.changed
        }
    }
    #[derive(Default)]
    struct Windows {
        signals: TaskWindowSignals,
    }
    impl TaskWindows for Windows {
        fn windows(&self) -> Vec<u64> {
            vec![]
        }
        fn window(&self, _: u64) -> Option<TaskWindow> {
            None
        }
        fn active_window(&self) -> u64 {
            0
        }
        fn minimized_snapshot(&self, _: u64) -> Option<lawn_toolkit::ui::bitmap::Bitmap<'static>> {
            None
        }
        fn signals(&self) -> &TaskWindowSignals {
            &self.signals
        }
        fn activate(&self, _: &mut SurfaceHierarchy, _: u64) {}
        fn minimize(&self, _: &mut SurfaceHierarchy, _: u64) {}
        fn set_hidden(&self, _: &mut SurfaceHierarchy, _: u64, _: bool) {}
        fn close(&self, _: u64) {}
        fn quit_application(&self, _: &mut SurfaceHierarchy, _: u64) {}
        fn hide_application(&self, _: &mut SurfaceHierarchy, _: u64) {}
        fn hide_other_applications(&self, _: &mut SurfaceHierarchy, _: u64) {}
    }
    #[test]
    fn runtime_only_apps_keep_pins_and_appear_without_toplevel_then_disappear() {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        struct Dir(PathBuf);
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = Dir(std::env::temp_dir().join(format!(
            "lawn-dock-runtime-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir(&root.0).unwrap();
        let path = root.0.join("shell.conf");
        let mut settings = lawn_toolkit::base::settings::Settings::new(&path);
        settings.set_string_list::<&str>("Dock/Pinned", &[]);
        settings.sync().unwrap();
        drop(settings);
        let ev = EventLoop::new().unwrap();
        let windows = Rc::new(Windows::default());
        let registry = Rc::new(Registry::default());
        let tasks = TaskManager::new(
            windows,
            registry,
            Some(Rc::new(|_| Default::default())),
            Some(Rc::new(|_| 0)),
        );
        let model = DockModel::new(
            &ev,
            tasks,
            Rc::new(ApplicationLauncher::new(&ev, None)),
            path,
            Theme::default(),
        );
        let until = Instant::now() + Duration::from_secs(3);
        while !model.is_loaded() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
        let running = model.running_applications();
        let app = "org.cutefish.Application.Test";
        assert_eq!(model.count(), 1);
        running.fixture_instance(app, "fixture-app", 555, true);
        let row = model.index_of("fixture-desktop");
        assert!(row >= 0);
        let item = model.at(row).unwrap();
        assert!(item.running);
        assert!(item.windows.is_empty());
        assert_eq!(item.visible_name, "Fixture App");
        assert_eq!(item.icon_name, "application-x-executable");
        model.pin("fixture-desktop");
        assert!(
            model
                .at(model.index_of("fixture-desktop"))
                .unwrap()
                .is_pinned
        );
        running.fixture_remove(app);
        let item = model.at(model.index_of("fixture-desktop")).unwrap();
        assert!(!item.running && item.is_pinned);
        model.un_pin("fixture-desktop");
        assert_eq!(model.index_of("fixture-desktop"), -1);
        running.fixture_instance(app, "unclaimed", 555, true);
        let row = model.index_of("unclaimed");
        assert_eq!(model.at(row).unwrap().visible_name, "unclaimed");
        running.fixture_remove(app);
        assert_eq!(model.index_of("unclaimed"), -1);
        drop(model);
        wait_for_file_thread();
    }
}
