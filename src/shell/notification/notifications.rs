// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
#![allow(non_snake_case)]
use super::{
    notification_images,
    notification_models::{NotificationBanners, NotificationHistory},
    notification_server::NotificationServer,
    notification_settings::NotificationSettings,
};
use crate::{
    core::preferences::preferences_file,
    ipc::local_dispatch::{LocalEndpoint, LocalProxy},
    shell::common::{
        app_launcher::ApplicationLauncher, applications::Applications,
        file_thread::wait_for_file_thread, task_manager::TaskManager,
    },
};
use lawn_toolkit::base::{
    dbus::{Connection, Object},
    event_loop::EventLoop,
    signal::Subscription,
};
use std::{cell::RefCell, collections::HashMap, path::PathBuf, rc::Rc};
use zbus::zvariant::{OwnedValue, Str};
pub const SERVICE: &str = "org.cutefish.Notification";
pub const PATH: &str = "/Notification";
pub struct Files {
    pub settings: PathBuf,
    pub history: PathBuf,
    pub images: PathBuf,
}
impl Default for Files {
    fn default() -> Self {
        Self {
            settings: preferences_file("shell"),
            history: NotificationHistory::default_path(),
            images: notification_images::default_directory(),
        }
    }
}
pub struct Notifications {
    bus: Option<Connection>,
    settings: Rc<NotificationSettings>,
    server: Rc<NotificationServer>,
    history: Rc<NotificationHistory>,
    banners: Rc<NotificationBanners>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    object: RefCell<Option<Object<WireSettings>>>,
    subscriptions: RefCell<Vec<Subscription>>,
}
type VariantMap = HashMap<String, OwnedValue>;
fn missing() -> zbus::fdo::Error {
    zbus::fdo::Error::Failed("Notifications service unavailable".into())
}
struct WireSettings {
    local: LocalProxy<Notifications>,
}
#[zbus::interface(name = "org.cutefish.Notification")]
impl WireSettings {
    #[zbus(name = "setDoNotDisturb")]
    async fn set_do_not_disturb(&self, enabled: bool) -> zbus::fdo::Result<()> {
        self.local
            .call(move |s| s.settings.set_do_not_disturb(enabled))
            .await
            .ok_or_else(missing)
    }
    #[zbus(name = "applications")]
    async fn applications(&self) -> zbus::fdo::Result<Vec<VariantMap>> {
        self.local
            .call(|s| {
                s.settings
                    .applications()
                    .into_iter()
                    .map(|a| {
                        HashMap::from([
                            ("key".into(), OwnedValue::from(Str::from(a.key))),
                            ("name".into(), OwnedValue::from(Str::from(a.name))),
                            ("icon".into(), OwnedValue::from(Str::from(a.icon))),
                            ("mode".into(), OwnedValue::from(a.mode as i32)),
                        ])
                    })
                    .collect()
            })
            .await
            .ok_or_else(missing)
    }
    #[zbus(name = "setApplicationMode")]
    async fn set_application_mode(&self, key: String, mode: i32) -> zbus::fdo::Result<()> {
        self.local
            .call(move |s| s.settings.set_application_mode(&key, mode))
            .await
            .ok_or_else(missing)
    }
    #[zbus(property, name = "doNotDisturb")]
    async fn do_not_disturb(&self) -> zbus::fdo::Result<bool> {
        self.local
            .call(|s| s.settings.do_not_disturb())
            .await
            .ok_or_else(missing)
    }
    #[zbus(signal, name = "doNotDisturbChanged")]
    async fn disturb_changed_signal(
        emitter: &zbus::object_server::SignalEmitter<'_>,
    ) -> zbus::Result<()>;
    #[zbus(signal, name = "applicationsChanged")]
    async fn applications_changed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
    ) -> zbus::Result<()>;
}
impl Notifications {
    pub fn new(
        ev: &Rc<EventLoop>,
        bus: Option<Connection>,
        applications: Rc<dyn Applications>,
        tasks: Option<Rc<TaskManager>>,
        files: Files,
        launcher: Option<Rc<ApplicationLauncher>>,
    ) -> Rc<Self> {
        Self::with_authority(
            ev,
            bus,
            "org.freedesktop.DBus".into(),
            applications,
            tasks,
            files,
            launcher,
        )
    }
    pub(super) fn with_authority(
        ev: &Rc<EventLoop>,
        bus: Option<Connection>,
        authority: String,
        applications: Rc<dyn Applications>,
        tasks: Option<Rc<TaskManager>>,
        files: Files,
        launcher: Option<Rc<ApplicationLauncher>>,
    ) -> Rc<Self> {
        let settings = NotificationSettings::new(ev, applications.clone(), files.settings);
        let server = NotificationServer::with_authority(
            ev,
            bus.clone(),
            authority,
            settings.clone(),
            applications,
            tasks,
            files.images.clone(),
            launcher,
        );
        let history = NotificationHistory::new(ev, files.history, files.images);
        let banners =
            NotificationBanners::new(ev, server.clone(), settings.clone(), history.clone());
        let s = Rc::new(Self {
            bus,
            settings: settings.clone(),
            server,
            history,
            banners,
            endpoint: Default::default(),
            object: Default::default(),
            subscriptions: Default::default(),
        });
        *s.endpoint.borrow_mut() = Some(LocalEndpoint::register(&s, ev));
        let weak = Rc::downgrade(&s);
        s.subscriptions
            .borrow_mut()
            .push(settings.do_not_disturb_changed.connect(move |()| {
                if let Some(s) = weak.upgrade() {
                    s.emit("doNotDisturbChanged");
                }
            }));
        let weak = Rc::downgrade(&s);
        s.subscriptions
            .borrow_mut()
            .push(settings.applications_changed.connect(move |()| {
                if let Some(s) = weak.upgrade() {
                    s.emit("applicationsChanged");
                }
            }));
        s
    }
    pub fn settings(&self) -> &Rc<NotificationSettings> {
        &self.settings
    }
    pub fn history(&self) -> &Rc<NotificationHistory> {
        &self.history
    }
    pub fn banners(&self) -> &Rc<NotificationBanners> {
        &self.banners
    }
    pub fn server(&self) -> &Rc<NotificationServer> {
        &self.server
    }
    fn emit(&self, member: &str) {
        if self.object.borrow().is_some()
            && let Some(bus) = &self.bus
        {
            let _ = async_io::block_on(bus.emit_signal(PATH, SERVICE, member, &()));
        }
    }
    pub fn register_services(&self) -> bool {
        if !self.server.register_service() {
            return false;
        }
        if self.object.borrow().is_some() {
            return true;
        }
        let Some(bus) = &self.bus else {
            return false;
        };
        let wire = WireSettings {
            local: self.endpoint.borrow().as_ref().unwrap().proxy(),
        };
        let Ok(object) = async_io::block_on(Object::publish(bus, PATH, wire)) else {
            return false;
        };
        if !async_io::block_on(bus.request_name(SERVICE)).unwrap_or(false) {
            let _ = async_io::block_on(object.unpublish());
            return false;
        }
        self.object.replace(Some(object));
        true
    }
}
impl Drop for Notifications {
    fn drop(&mut self) {
        if let Some(object) = self.object.get_mut().take() {
            if let Some(bus) = &self.bus {
                let _ = async_io::block_on(bus.release_name(SERVICE));
            }
            let _ = async_io::block_on(object.unpublish());
        }
        wait_for_file_thread();
    }
}
