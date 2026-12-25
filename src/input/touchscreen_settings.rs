// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use super::dbus_export::{DBusExport, local, persist, warn};
use crate::{core::preferences::preferences_file, ipc::local_dispatch::LocalProxy};
use lawn_toolkit::base::{
    dbus::Connection, event_loop::EventLoop, settings::Settings, signal::Signal,
};
use std::{cell::RefCell, path::PathBuf, rc::Rc};
use zbus::object_server::SignalEmitter;
const SERVICE: &str = "org.cutefish.Touchscreen1";
const PATH: &str = "/org/cutefish/Touchscreen1";
const KEY: &str = "Touchscreen/disabledDevices";
pub struct TouchscreenSettings {
    settings: RefCell<Settings>,
    export: RefCell<Option<DBusExport<Wire, Self>>>,
    devices: RefCell<Vec<String>>,
    disabled_devices: RefCell<Vec<String>>,
    pub devices_changed: Signal<()>,
    pub disabled_devices_changed: Signal<()>,
    pub settings_changed: Signal<()>,
}
impl TouchscreenSettings {
    pub fn new(file: Option<PathBuf>) -> Rc<Self> {
        let settings = Settings::new(file.unwrap_or_else(|| preferences_file("compositor")));
        let mut disabled = Vec::new();
        for name in settings.string_list_value(KEY, &[]) {
            if !name.is_empty() && !disabled.contains(&name) {
                disabled.push(name);
            }
        }
        Rc::new(Self {
            settings: RefCell::new(settings),
            export: RefCell::default(),
            devices: RefCell::default(),
            disabled_devices: RefCell::new(disabled),
            devices_changed: Signal::default(),
            disabled_devices_changed: Signal::default(),
            settings_changed: Signal::default(),
        })
    }
    pub fn register_service(self: &Rc<Self>, ev: &Rc<EventLoop>) -> bool {
        let Ok(connection) = Connection::session() else {
            warn("Cannot export touchscreen settings: no session bus");
            return false;
        };
        self.register_with_bus(ev, connection)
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
            "touchscreen settings",
            |owner| Wire { owner },
        ) else {
            return false;
        };
        self.export.replace(Some(export));
        true
    }
    pub fn devices(&self) -> Vec<String> {
        self.devices.borrow().clone()
    }
    pub fn disabled_devices(&self) -> Vec<String> {
        self.disabled_devices.borrow().clone()
    }
    pub fn device_enabled(&self, name: &str) -> bool {
        !self.disabled_devices.borrow().iter().any(|s| s == name)
    }
    fn notify(&self, signal: &Signal<()>, member: &str) {
        signal.emit(());
        if let Some(export) = self.export.borrow().as_ref() {
            export.emit_signal(member);
        }
    }
    pub fn set_devices(&self, devices: Vec<String>) {
        if *self.devices.borrow() == devices {
            return;
        }
        self.devices.replace(devices);
        self.notify(&self.devices_changed, "devicesChanged");
    }
    pub fn set_device_enabled(&self, name: &str, enabled: bool) {
        if name.is_empty() || self.device_enabled(name) == enabled {
            return;
        }
        let disabled = {
            let mut list = self.disabled_devices.borrow_mut();
            if enabled {
                list.retain(|s| s != name);
            } else {
                list.push(name.into());
            }
            list.clone()
        };
        persist(&self.settings, "touchscreen settings", |settings| {
            settings.set_string_list(KEY, &disabled)
        });
        self.notify(&self.disabled_devices_changed, "disabledDevicesChanged");
        self.notify(&self.settings_changed, "settingsChanged");
    }
}
struct Wire {
    owner: LocalProxy<TouchscreenSettings>,
}
#[zbus::interface(name = "org.cutefish.Touchscreen1")]
impl Wire {
    #[zbus(property(emits_changed_signal = "false"), name = "devices")]
    async fn devices(&self) -> zbus::fdo::Result<Vec<String>> {
        local(&self.owner, |s| s.devices()).await
    }
    #[zbus(property(emits_changed_signal = "false"), name = "disabledDevices")]
    async fn disabled_devices(&self) -> zbus::fdo::Result<Vec<String>> {
        local(&self.owner, |s| s.disabled_devices()).await
    }
    #[zbus(name = "setDeviceEnabled")]
    async fn set_device_enabled(&self, name: String, enabled: bool) -> zbus::fdo::Result<()> {
        local(&self.owner, move |s| s.set_device_enabled(&name, enabled)).await
    }
    #[zbus(signal, name = "devicesChanged")]
    async fn devices_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal, name = "disabledDevicesChanged")]
    async fn disabled_devices_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal, name = "settingsChanged")]
    async fn settings_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}
