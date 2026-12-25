// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    applications::{Applications, DesktopEntryPtr},
    process_info::{ProcessCommand, parent_process, process_command},
    task_windows::*,
};
use lawn_toolkit::base::signal::{Signal, Subscription};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};
#[derive(Default)]
struct Window {
    app_id: String,
    title: String,
    pid: i64,
    program: String,
    program_name: String,
    task_list: bool,
    entry: Option<DesktopEntryPtr>,
    claimed_by: String,
    application: String,
}
pub type CommandReader = Rc<dyn Fn(i64) -> ProcessCommand>;
pub type ParentReader = Rc<dyn Fn(i64) -> i64>;
pub struct TaskManager {
    task_windows: Rc<dyn TaskWindows>,
    application_source: Rc<dyn Applications>,
    command_reader: CommandReader,
    parent_reader: ParentReader,
    windows: RefCell<BTreeMap<u64, Window>>,
    arrival: RefCell<Vec<u64>>,
    groups: RefCell<BTreeMap<String, Vec<u64>>>,
    order: RefCell<Vec<String>>,
    claims: RefCell<BTreeMap<i64, String>>,
    registry_scanned: Cell<bool>,
    ready: Cell<bool>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub ready_changed: Signal<()>,
    pub application_added: Signal<String>,
    pub application_removed: Signal<String>,
    pub application_changed: Signal<String>,
    pub window_entry_changed: Signal<u64>,
}
impl TaskManager {
    pub fn new(
        windows: Rc<dyn TaskWindows>,
        applications: Rc<dyn Applications>,
        command_reader: Option<CommandReader>,
        parent_reader: Option<ParentReader>,
    ) -> Rc<Self> {
        let scanned = !applications.is_loading();
        let tasks = Rc::new(Self {
            task_windows: windows,
            application_source: applications,
            command_reader: command_reader.unwrap_or_else(|| Rc::new(process_command)),
            parent_reader: parent_reader.unwrap_or_else(|| Rc::new(parent_process)),
            windows: RefCell::default(),
            arrival: RefCell::default(),
            groups: RefCell::default(),
            order: RefCell::default(),
            claims: RefCell::default(),
            registry_scanned: Cell::new(scanned),
            ready: Cell::new(false),
            subscriptions: RefCell::default(),
            ready_changed: Signal::default(),
            application_added: Signal::default(),
            application_removed: Signal::default(),
            application_changed: Signal::default(),
            window_entry_changed: Signal::default(),
        });
        let signals = tasks.task_windows.signals();
        let weak = Rc::downgrade(&tasks);
        tasks
            .subscriptions
            .borrow_mut()
            .push(signals.window_added.connect(move |id| {
                if let Some(t) = weak.upgrade() {
                    t.on_window_added(id);
                }
            }));
        let weak = Rc::downgrade(&tasks);
        tasks
            .subscriptions
            .borrow_mut()
            .push(signals.window_changed.connect(move |(id, changes)| {
                if let Some(t) = weak.upgrade() {
                    t.on_window_changed(id, changes);
                }
            }));
        let weak = Rc::downgrade(&tasks);
        tasks
            .subscriptions
            .borrow_mut()
            .push(signals.window_removed.connect(move |id| {
                if let Some(t) = weak.upgrade() {
                    t.on_window_removed(id);
                }
            }));
        let weak = Rc::downgrade(&tasks);
        tasks
            .subscriptions
            .borrow_mut()
            .push(tasks.application_source.changed().connect(move |_| {
                if let Some(t) = weak.upgrade() {
                    t.on_applications_changed();
                }
            }));
        for id in tasks.task_windows.windows() {
            tasks.on_window_added(id);
        }
        tasks.update_ready();
        tasks
    }
    pub fn task_windows(&self) -> &Rc<dyn TaskWindows> {
        &self.task_windows
    }
    pub fn application_source(&self) -> &Rc<dyn Applications> {
        &self.application_source
    }
    pub fn is_ready(&self) -> bool {
        self.ready.get()
    }
    pub fn applications(&self) -> Vec<String> {
        self.order.borrow().clone()
    }
    pub fn windows(&self, app: &str) -> Vec<u64> {
        self.groups.borrow().get(app).cloned().unwrap_or_default()
    }
    pub fn entry(&self, app: &str) -> Option<DesktopEntryPtr> {
        let id = self.groups.borrow().get(app)?.first().copied()?;
        self.entry_for_window(id)
    }
    pub fn application_of(&self, id: u64) -> String {
        self.windows
            .borrow()
            .get(&id)
            .map(|w| w.application.clone())
            .unwrap_or_default()
    }
    pub fn entry_for_window(&self, id: u64) -> Option<DesktopEntryPtr> {
        self.windows.borrow().get(&id)?.entry.clone()
    }
    pub fn resolve_process(&self, app: &str, pid: i64, class: &str) -> Option<DesktopEntryPtr> {
        let command = (self.command_reader)(pid);
        self.application_source
            .resolve_window(app, class, &command.program, &command.name)
    }
    pub fn entry_for_process(&self, pid: i64, app: &str) -> Option<DesktopEntryPtr> {
        if !app.is_empty() {
            return self.resolve_process(app, pid, "");
        }
        let mut process = pid;
        for _ in 0..32 {
            if process <= 1 {
                break;
            }
            let claim = self.claims.borrow().get(&process).cloned();
            if let Some(claim) = claim
                && let Some(entry) = self.application_source.by_id(&claim)
            {
                return Some(entry);
            }
            if let Some(entry) = self.windows.borrow().values().find_map(|w| {
                if w.pid == process {
                    w.entry.clone()
                } else {
                    None
                }
            }) {
                return Some(entry);
            }
            process = (self.parent_reader)(process);
        }
        self.resolve_process("", pid, "")
    }
    pub fn claim_process(&self, pid: i64, desktop_id: &str) {
        self.claims.borrow_mut().insert(pid, desktop_id.into());
    }
    pub fn release_process(&self, pid: i64) {
        self.claims.borrow_mut().remove(&pid);
    }
    fn on_window_added(&self, id: u64) {
        if self.windows.borrow().contains_key(&id) {
            self.on_window_changed(id, APP_ID_CHANGE | PID_CHANGE | TITLE_CHANGE | STATE_CHANGE);
            return;
        }
        let Some(client) = self.task_windows.window(id) else {
            return;
        };
        let command = (self.command_reader)(client.pid.max(0));
        let window = Window {
            task_list: client.is_task_list_window(),
            app_id: client.app_id,
            title: client.title,
            pid: client.pid,
            program: command.program,
            program_name: command.name,
            ..Default::default()
        };
        self.windows.borrow_mut().insert(id, window);
        self.arrival.borrow_mut().push(id);
        self.resolve(id);
        self.regroup(id, false);
    }
    fn on_window_changed(&self, id: u64, changes: u32) {
        if !self.windows.borrow().contains_key(&id) {
            self.on_window_added(id);
            return;
        }
        if changes
            & (TITLE_CHANGE
                | APP_ID_CHANGE
                | PID_CHANGE
                | STATE_CHANGE
                | SKIP_TASKBAR_CHANGE
                | ICON_CHANGE)
            == 0
        {
            return;
        }
        let Some(client) = self.task_windows.window(id) else {
            return;
        };
        let mut entry_changed = false;
        if changes & (APP_ID_CHANGE | PID_CHANGE) != 0 {
            let pid_changed = {
                let mut windows = self.windows.borrow_mut();
                let w = windows.get_mut(&id).unwrap();
                w.app_id = client.app_id.clone();
                w.claimed_by.clear();
                let changed = w.pid != client.pid;
                w.pid = client.pid;
                changed
            };
            if pid_changed {
                let command = (self.command_reader)(client.pid.max(0));
                if let Some(w) = self.windows.borrow_mut().get_mut(&id) {
                    w.program = command.program;
                    w.program_name = command.name;
                }
            }
            entry_changed = self.resolve(id);
        }
        let changed = {
            let mut windows = self.windows.borrow_mut();
            let Some(w) = windows.get_mut(&id) else {
                return;
            };
            let title_changed = w.title != client.title;
            w.title = client.title.clone();
            w.task_list = client.is_task_list_window();
            entry_changed || ((title_changed || changes & ICON_CHANGE != 0) && w.entry.is_none())
        };
        self.regroup(id, changed);
    }
    fn on_window_removed(&self, id: u64) {
        if !self.windows.borrow().contains_key(&id) {
            return;
        }
        self.leave(id);
        self.windows.borrow_mut().remove(&id);
        self.arrival.borrow_mut().retain(|v| *v != id);
    }
    fn on_applications_changed(&self) {
        if self.application_source.is_loading() {
            return;
        }
        self.registry_scanned.set(true);
        let arrival = self.arrival.borrow().clone();
        for id in arrival {
            if self.windows.borrow().contains_key(&id) {
                let changed = self.resolve(id);
                self.regroup(id, changed);
            }
        }
        self.update_ready();
    }
    fn resolve(&self, id: u64) -> bool {
        let (app, program, name) = {
            let windows = self.windows.borrow();
            let Some(w) = windows.get(&id) else {
                return false;
            };
            (w.app_id.clone(), w.program.clone(), w.program_name.clone())
        };
        let entry = if app.is_empty() && program.is_empty() {
            None
        } else {
            self.application_source
                .resolve_window(&app, &app, &program, &name)
        };
        let changed = {
            let mut windows = self.windows.borrow_mut();
            let Some(w) = windows.get_mut(&id) else {
                return false;
            };
            if let Some(e) = &entry {
                w.claimed_by = e.id.clone();
            }
            let same = match (&w.entry, &entry) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    Rc::ptr_eq(a, b)
                        || (a.id == b.id
                            && a.path == b.path
                            && a.name == b.name
                            && a.icon == b.icon)
                }
                _ => false,
            };
            w.entry = entry;
            !same
        };
        if changed {
            self.window_entry_changed.emit(id);
        }
        changed
    }
    fn regroup(&self, id: u64, changed: bool) {
        let (application, previous) = {
            let windows = self.windows.borrow();
            let Some(w) = windows.get(&id) else {
                return;
            };
            let app = if w.task_list && !w.app_id.is_empty() {
                if w.claimed_by.is_empty() {
                    w.app_id.clone()
                } else {
                    w.claimed_by.clone()
                }
            } else {
                String::new()
            };
            (app, w.application.clone())
        };
        if application == previous {
            if changed && !application.is_empty() && self.ready.get() {
                self.application_changed.emit(application);
            }
            return;
        }
        self.leave(id);
        if !application.is_empty() {
            self.join(id, application);
        }
    }
    fn join(&self, id: u64, application: String) {
        if let Some(w) = self.windows.borrow_mut().get_mut(&id) {
            w.application = application.clone();
        } else {
            return;
        }
        let new = {
            let mut groups = self.groups.borrow_mut();
            if let Some(windows) = groups.get_mut(&application) {
                windows.push(id);
                false
            } else {
                groups.insert(application.clone(), vec![id]);
                self.order.borrow_mut().push(application.clone());
                true
            }
        };
        if self.ready.get() {
            if new {
                self.application_added.emit(application);
            } else {
                self.application_changed.emit(application);
            }
        }
    }
    fn leave(&self, id: u64) {
        let application = {
            let mut windows = self.windows.borrow_mut();
            let Some(w) = windows.get_mut(&id) else {
                return;
            };
            std::mem::take(&mut w.application)
        };
        if application.is_empty() {
            return;
        }
        let removed = {
            let mut groups = self.groups.borrow_mut();
            let Some(windows) = groups.get_mut(&application) else {
                return;
            };
            windows.retain(|v| *v != id);
            if windows.is_empty() {
                groups.remove(&application);
                self.order.borrow_mut().retain(|v| *v != application);
                true
            } else {
                false
            }
        };
        if self.ready.get() {
            if removed {
                self.application_removed.emit(application);
            } else {
                self.application_changed.emit(application);
            }
        }
    }
    fn update_ready(&self) {
        if !self.ready.get() && self.registry_scanned.get() {
            self.ready.set(true);
            self.ready_changed.emit(());
        }
    }
}
