// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use super::dbus_export::{DBusExport, local, persist, warn};
use crate::{core::preferences::lawn_input_preferences_file, ipc::local_dispatch::LocalProxy};
use lawn_toolkit::base::{
    dbus::Connection, event_loop::EventLoop, settings::Settings, signal::Signal,
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};
use zbus::object_server::SignalEmitter;
const SERVICE: &str = "ru.medusium.lawn.Mouse1";
const PATH: &str = "/ru/medusium/lawn/Mouse";
pub struct MouseSettings {
    settings: RefCell<Settings>,
    export: RefCell<Option<DBusExport<MouseWire, Self>>>,
    pub settings_changed: Signal<()>,
    available: Cell<bool>,
    pub available_changed: Signal<()>,
    left_handed: Cell<bool>,
    pub left_handed_changed: Signal<()>,
    natural_scroll: Cell<bool>,
    pub natural_scroll_changed: Signal<()>,
    acceleration: Cell<bool>,
    pub acceleration_changed: Signal<()>,
    pointer_acceleration: Cell<f64>,
    pub pointer_acceleration_changed: Signal<()>,
}
impl MouseSettings {
    pub fn new(file: Option<PathBuf>) -> Rc<Self> {
        let settings = Settings::new(file.unwrap_or_else(|| lawn_input_preferences_file("Mouse")));
        let available = false;
        let left_handed = settings.bool_value("Mouse/leftHanded", false);
        let natural_scroll = settings.bool_value("Mouse/naturalScroll", true);
        let acceleration = settings.bool_value("Mouse/acceleration", true);
        let pointer_acceleration = {
            let value = settings.double_value("Mouse/pointerAcceleration", 0.0);
            if value.is_finite() {
                value.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        };
        Rc::new(Self {
            settings: RefCell::new(settings),
            export: RefCell::default(),
            settings_changed: Signal::default(),
            available: available.into(),
            available_changed: Signal::default(),
            left_handed: left_handed.into(),
            left_handed_changed: Signal::default(),
            natural_scroll: natural_scroll.into(),
            natural_scroll_changed: Signal::default(),
            acceleration: acceleration.into(),
            acceleration_changed: Signal::default(),
            pointer_acceleration: pointer_acceleration.into(),
            pointer_acceleration_changed: Signal::default(),
        })
    }
    pub fn register_service(self: &Rc<Self>, ev: &Rc<EventLoop>) -> bool {
        let Ok(connection) = Connection::session() else {
            warn("Cannot export mouse settings: no session bus");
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
            "mouse settings",
            |owner| MouseWire { owner },
        ) else {
            return false;
        };
        self.export.replace(Some(export));
        true
    }
    fn notify(&self, signal: &Signal<()>, member: &str) {
        signal.emit(());
        if let Some(export) = self.export.borrow().as_ref() {
            export.emit_signal(member);
        }
    }
    fn save(&self, update: impl FnOnce(&mut Settings)) {
        persist(&self.settings, "mouse settings", update);
        self.notify(&self.settings_changed, "settingsChanged");
    }
    pub fn available(&self) -> bool {
        self.available.get()
    }
    pub fn set_available(&self, value: bool) {
        if self.available.replace(value) == value {
            return;
        }
        self.notify(&self.available_changed, "availableChanged");
    }
    pub fn left_handed(&self) -> bool {
        self.left_handed.get()
    }
    pub fn set_left_handed(&self, value: bool) {
        if self.left_handed.replace(value) == value {
            return;
        }
        self.save(|settings| settings.set_bool("Mouse/leftHanded", value));
        self.notify(&self.left_handed_changed, "leftHandedChanged");
    }
    pub fn natural_scroll(&self) -> bool {
        self.natural_scroll.get()
    }
    pub fn set_natural_scroll(&self, value: bool) {
        if self.natural_scroll.replace(value) == value {
            return;
        }
        self.save(|settings| settings.set_bool("Mouse/naturalScroll", value));
        self.notify(&self.natural_scroll_changed, "naturalScrollChanged");
    }
    pub fn acceleration(&self) -> bool {
        self.acceleration.get()
    }
    pub fn set_acceleration(&self, value: bool) {
        if self.acceleration.replace(value) == value {
            return;
        }
        self.save(|settings| settings.set_bool("Mouse/acceleration", value));
        self.notify(&self.acceleration_changed, "accelerationChanged");
    }
    pub fn pointer_acceleration(&self) -> f64 {
        self.pointer_acceleration.get()
    }
    pub fn set_pointer_acceleration(&self, value: f64) {
        if !value.is_finite() {
            return;
        }
        let value = value.clamp(-1.0, 1.0);
        if self.pointer_acceleration.replace(value) == value {
            return;
        }
        self.save(|settings| settings.set_double("Mouse/pointerAcceleration", value));
        self.notify(
            &self.pointer_acceleration_changed,
            "pointerAccelerationChanged",
        );
    }
}
struct MouseWire {
    owner: LocalProxy<MouseSettings>,
}
#[zbus::interface(name = "ru.medusium.lawn.Mouse1")]
impl MouseWire {
    #[zbus(property(emits_changed_signal = "false"), name = "available")]
    async fn available(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, |state| state.available()).await
    }
    #[zbus(signal, name = "availableChanged")]
    async fn available_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"), name = "leftHanded")]
    async fn left_handed(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, |state| state.left_handed()).await
    }
    #[zbus(name = "setLeftHanded")]
    async fn set_left_handed(&self, enabled: bool) -> zbus::fdo::Result<()> {
        local(&self.owner, move |state| state.set_left_handed(enabled)).await
    }
    #[zbus(signal, name = "leftHandedChanged")]
    async fn left_handed_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"), name = "naturalScroll")]
    async fn natural_scroll(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, |state| state.natural_scroll()).await
    }
    #[zbus(name = "setNaturalScroll")]
    async fn set_natural_scroll(&self, enabled: bool) -> zbus::fdo::Result<()> {
        local(&self.owner, move |state| state.set_natural_scroll(enabled)).await
    }
    #[zbus(signal, name = "naturalScrollChanged")]
    async fn natural_scroll_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"), name = "acceleration")]
    async fn acceleration(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, |state| state.acceleration()).await
    }
    #[zbus(name = "setAcceleration")]
    async fn set_acceleration(&self, enabled: bool) -> zbus::fdo::Result<()> {
        local(&self.owner, move |state| state.set_acceleration(enabled)).await
    }
    #[zbus(signal, name = "accelerationChanged")]
    async fn acceleration_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"), name = "pointerAcceleration")]
    async fn pointer_acceleration(&self) -> zbus::fdo::Result<f64> {
        local(&self.owner, |state| state.pointer_acceleration()).await
    }
    #[zbus(name = "setPointerAcceleration")]
    async fn set_pointer_acceleration(&self, value: f64) -> zbus::fdo::Result<()> {
        local(&self.owner, move |state| {
            state.set_pointer_acceleration(value)
        })
        .await
    }
    #[zbus(signal, name = "pointerAccelerationChanged")]
    async fn pointer_acceleration_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal, name = "settingsChanged")]
    async fn settings_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}
