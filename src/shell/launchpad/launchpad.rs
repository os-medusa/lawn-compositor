// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
mod service;
use super::launchpad_model::{LaunchActions, LaunchpadModel};
use crate::shell::{common::task_manager::TaskManager, dock::dock_model::DockModel};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    signal::{Signal, Subscription},
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};
pub struct Launchpad {
    ev: Rc<EventLoop>,
    service: RefCell<Option<service::Service>>,
    tasks: Rc<TaskManager>,
    dock: Option<Rc<DockModel>>,
    model: Rc<LaunchpadModel>,
    shown: Cell<bool>,
    dragging: Cell<bool>,
    opened_taken: Cell<bool>,
    opened: RefCell<Vec<String>>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub show_window: Signal<()>,
    pub hide_window: Signal<()>,
    pub application_opened: Signal<String>,
}
impl Launchpad {
    pub const SERVICE: &'static str = "org.cutefish.Launchpad";
    pub const OBJECT: &'static str = "/Launchpad";
    pub const INTERFACE: &'static str = "org.cutefish.Launchpad";
    pub fn new(
        ev: &Rc<EventLoop>,
        tasks: Rc<TaskManager>,
        launcher: Rc<dyn LaunchActions>,
        dock: Option<Rc<DockModel>>,
        path: PathBuf,
    ) -> Rc<Self> {
        let model = LaunchpadModel::new(ev, tasks.application_source().clone(), launcher, path);
        let a = Rc::new(Self {
            ev: ev.clone(),
            service: Default::default(),
            tasks,
            dock,
            model,
            shown: Default::default(),
            dragging: Default::default(),
            opened_taken: Default::default(),
            opened: Default::default(),
            subscriptions: Default::default(),
            show_window: Default::default(),
            hide_window: Default::default(),
            application_opened: Default::default(),
        });
        let mut s = a.subscriptions.borrow_mut();
        for signal in [&a.tasks.application_added, &a.tasks.application_changed] {
            let w = Rc::downgrade(&a);
            s.push(signal.connect(move |app| {
                if let Some(a) = w.upgrade() {
                    a.note(&app);
                }
            }));
        }
        let w = Rc::downgrade(&a);
        s.push(a.tasks.ready_changed.connect(move |_| {
            if let Some(a) = w.upgrade() {
                a.note_running();
            }
        }));
        let w = Rc::downgrade(&a);
        s.push(a.application_opened.connect(move |id| {
            if let Some(a) = w.upgrade() {
                a.model.clear_new_installed(&[id]);
            }
        }));
        drop(s);
        if a.tasks.is_ready() {
            a.note_running();
        }
        a
    }
    pub fn register_service(
        self: &Rc<Self>,
        connection: Option<&lawn_toolkit::base::dbus::Connection>,
    ) -> bool {
        if self.service.borrow().is_some() {
            return true;
        }
        let Some(connection) = connection else {
            return false;
        };
        let Some(service) = service::Service::register(self, &self.ev, connection) else {
            return false;
        };
        self.service.replace(Some(service));
        true
    }
    pub fn applications(&self) -> &Rc<LaunchpadModel> {
        &self.model
    }
    pub fn is_shown(&self) -> bool {
        self.shown.get()
    }
    pub fn show(&self) {
        self.shown.set(true);
        self.show_window.emit(());
    }
    pub fn hide(&self) {
        self.shown.set(false);
        self.set_dragging(false);
        self.hide_window.emit(());
    }
    pub fn toggle(&self) {
        if self.is_shown() {
            self.hide();
        } else {
            self.show();
        }
    }
    pub fn set_dragging(&self, value: bool) {
        self.dragging.set(value);
    }
    pub fn is_dragging(&self) -> bool {
        self.dragging.get()
    }
    pub fn deactivated(&self) {
        if self.is_shown() && !self.is_dragging() {
            self.hide();
        }
    }
    pub fn is_pinned_in_dock(&self, desktop: &str) -> bool {
        self.dock
            .as_ref()
            .is_some_and(|d| d.is_desktop_pinned(desktop))
    }
    pub fn send_to_dock(&self, desktop: &str) {
        if let Some(d) = &self.dock {
            d.add_item(desktop);
        }
    }
    pub fn remove_from_dock(&self, desktop: &str) {
        if let Some(d) = &self.dock {
            d.remove_item(desktop);
        }
    }
    fn note_running(&self) {
        for app in self.tasks.applications() {
            self.note(&app);
        }
    }
    fn note(&self, application: &str) {
        let Some(e) = self.tasks.entry(application) else {
            return;
        };
        let id = e.id.clone();
        if !self.opened_taken.get() && !self.opened.borrow().contains(&id) {
            self.opened.borrow_mut().push(id.clone());
        }
        self.application_opened.emit(id);
    }
    pub fn take_opened_applications(&self) -> Vec<String> {
        self.opened_taken.set(true);
        self.opened.take()
    }
}

impl Drop for Launchpad {
    fn drop(&mut self) {
        self.service.take();
    }
}
