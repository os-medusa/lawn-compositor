// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source Dock aggregate. The bus can be supplied by the native host.
mod service;
use super::{
    dock_model::DockModel, dock_settings::DockSettings, minimized_windows::MinimizedWindows,
    trash_monitor::TrashMonitor,
};
use crate::shell::common::{
    app_launcher::ApplicationLauncher, file_thread::wait_for_file_thread, task_manager::TaskManager,
};
use lawn_toolkit::{
    base::{event_loop::EventLoop, geometry::Rect, signal::Signal},
    ui::theme::Theme,
};
use std::{cell::RefCell, io, path::PathBuf, rc::Rc};
pub const SERVICE_NAME: &str = "org.cutefish.Dock";
pub const SERVICE_PATH: &str = "/Dock";
pub const SERVICE_INTERFACE: &str = "org.cutefish.Dock";
pub struct Dock {
    ev: Rc<EventLoop>,
    service: RefCell<Option<service::Service>>,
    settings: Rc<DockSettings>,
    applications: Rc<DockModel>,
    minimized_windows: Rc<MinimizedWindows>,
    trash: Rc<TrashMonitor>,
    primary_geometry: RefCell<Option<Rc<dyn Fn() -> Rect>>>,
    pub primary_geometry_changed: Signal<()>,
}
impl Dock {
    pub fn new(
        ev: &Rc<EventLoop>,
        tasks: Rc<TaskManager>,
        launcher: Rc<ApplicationLauncher>,
        settings_path: PathBuf,
        theme: Theme,
        trash: Option<Rc<TrashMonitor>>,
    ) -> io::Result<Rc<Self>> {
        let settings = DockSettings::new(settings_path.clone())?;
        let applications = DockModel::new(ev, tasks.clone(), launcher, settings_path, theme);
        let minimized_windows = MinimizedWindows::new(
            ev,
            tasks.task_windows().clone(),
            applications.clone(),
            settings.clone(),
        );
        let trash = trash.unwrap_or_else(|| {
            TrashMonitor::new(ev, PathBuf::from("/proc/self/mountinfo"), PathBuf::new())
        });
        Ok(Rc::new(Self {
            ev: ev.clone(),
            service: Default::default(),
            settings,
            applications,
            minimized_windows,
            trash,
            primary_geometry: RefCell::default(),
            primary_geometry_changed: Signal::default(),
        }))
    }
    pub fn applications(&self) -> &Rc<DockModel> {
        &self.applications
    }
    pub fn settings(&self) -> &Rc<DockSettings> {
        &self.settings
    }
    pub fn minimized_windows(&self) -> &Rc<MinimizedWindows> {
        &self.minimized_windows
    }
    pub fn trash(&self) -> &Rc<TrashMonitor> {
        &self.trash
    }
    pub fn set_primary_geometry(&self, geometry: Option<Rc<dyn Fn() -> Rect>>) {
        self.primary_geometry.replace(geometry);
    }
    pub fn primary_geometry(&self) -> Rect {
        let f = self.primary_geometry.borrow().clone();
        f.map_or_else(Rect::default, |f| f())
    }
    pub fn notify_primary_geometry_changed(&self) {
        self.primary_geometry_changed.emit(());
    }
    /// Source constructor with no bus cannot register the service.
    pub fn register_service(&self) -> bool {
        self.service.borrow().is_some()
    }
    pub fn attach_runtime(&self, connection: &lawn_toolkit::base::dbus::Connection) -> bool {
        self.applications.launcher().attach(connection.clone());
        self.applications
            .running_applications()
            .attach(connection.clone())
    }
    pub fn register_service_on(&self, connection: &lawn_toolkit::base::dbus::Connection) -> bool {
        if self.register_service() {
            return true;
        }
        let Some(service) = service::Service::register(&self.ev, &self.settings, connection) else {
            return false;
        };
        self.service.replace(Some(service));
        self.attach_runtime(connection);
        true
    }
}
impl Drop for Dock {
    fn drop(&mut self) {
        self.service.take();
        wait_for_file_thread();
    }
}
