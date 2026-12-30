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
const SERVICE: &str = "ru.medusium.lawn.Touchpad1";
const PATH: &str = "/ru/medusium/lawn/Touchpad";
pub struct TouchpadSettings {
    settings: RefCell<Settings>,
    export: RefCell<Option<DBusExport<TouchpadWire, Self>>>,
    pub settings_changed: Signal<()>,
    available: Cell<bool>,
    pub available_changed: Signal<()>,
    enabled: Cell<bool>,
    pub enabled_changed: Signal<()>,
    disable_with_mouse: Cell<bool>,
    pub disable_with_mouse_changed: Signal<()>,
    disable_while_typing: Cell<bool>,
    pub disable_while_typing_changed: Signal<()>,
    tap_to_click: Cell<bool>,
    pub tap_to_click_changed: Signal<()>,
    tap_dragging: Cell<bool>,
    pub tap_dragging_changed: Signal<()>,
    natural_scroll: Cell<bool>,
    pub natural_scroll_changed: Signal<()>,
    pointer_acceleration: Cell<f64>,
    pub pointer_acceleration_changed: Signal<()>,
    scroll_speed: Cell<f64>,
    pub scroll_speed_changed: Signal<()>,
    secondary_click_configurable: Cell<bool>,
    pub secondary_click_configurable_changed: Signal<()>,
    two_finger_secondary_click: Cell<bool>,
    pub two_finger_secondary_click_changed: Signal<()>,
}
impl TouchpadSettings {
    pub const DEFAULT_SCROLL_SPEED: f64 = 0.5;
    pub const MINIMUM_SCROLL_SPEED: f64 = 0.1;
    pub const MAXIMUM_SCROLL_SPEED: f64 = 2.0;
    pub fn new(file: Option<PathBuf>) -> Rc<Self> {
        let settings =
            Settings::new(file.unwrap_or_else(|| lawn_input_preferences_file("Touchpad")));
        let available = false;
        let enabled = settings.bool_value("Touchpad/enabled", true);
        let disable_with_mouse = settings.bool_value("Touchpad/disableWithMouse", false);
        let disable_while_typing = settings.bool_value("Touchpad/disableWhileTyping", true);
        let tap_to_click = settings.bool_value("Touchpad/tapToClick", false);
        let tap_dragging = settings.bool_value("Touchpad/tapDragging", false);
        let natural_scroll = settings.bool_value("Touchpad/naturalScroll", true);
        let pointer_acceleration = {
            let value = settings.double_value("Touchpad/pointerAcceleration", 0.0);
            if value.is_finite() {
                value.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        };
        let scroll_speed = {
            let value = settings.double_value("Touchpad/scrollSpeed", 0.5);
            if value.is_finite() {
                value.clamp(0.1, 2.0)
            } else {
                0.5
            }
        };
        let secondary_click_configurable = false;
        let two_finger_secondary_click =
            settings.bool_value("Touchpad/twoFingerSecondaryClick", true);
        Rc::new(Self {
            settings: RefCell::new(settings),
            export: RefCell::default(),
            settings_changed: Signal::default(),
            available: available.into(),
            available_changed: Signal::default(),
            enabled: enabled.into(),
            enabled_changed: Signal::default(),
            disable_with_mouse: disable_with_mouse.into(),
            disable_with_mouse_changed: Signal::default(),
            disable_while_typing: disable_while_typing.into(),
            disable_while_typing_changed: Signal::default(),
            tap_to_click: tap_to_click.into(),
            tap_to_click_changed: Signal::default(),
            tap_dragging: tap_dragging.into(),
            tap_dragging_changed: Signal::default(),
            natural_scroll: natural_scroll.into(),
            natural_scroll_changed: Signal::default(),
            pointer_acceleration: pointer_acceleration.into(),
            pointer_acceleration_changed: Signal::default(),
            scroll_speed: scroll_speed.into(),
            scroll_speed_changed: Signal::default(),
            secondary_click_configurable: secondary_click_configurable.into(),
            secondary_click_configurable_changed: Signal::default(),
            two_finger_secondary_click: two_finger_secondary_click.into(),
            two_finger_secondary_click_changed: Signal::default(),
        })
    }
    pub fn register_service(self: &Rc<Self>, ev: &Rc<EventLoop>) -> bool {
        let Ok(connection) = Connection::session() else {
            warn("Cannot export touchpad settings: no session bus");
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
            "touchpad settings",
            |owner| TouchpadWire { owner },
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
        persist(&self.settings, "touchpad settings", update);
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
    pub fn enabled(&self) -> bool {
        self.enabled.get()
    }
    pub fn set_enabled(&self, value: bool) {
        if self.enabled.replace(value) == value {
            return;
        }
        self.save(|settings| settings.set_bool("Touchpad/enabled", value));
        self.notify(&self.enabled_changed, "enabledChanged");
    }
    pub fn disable_with_mouse(&self) -> bool {
        self.disable_with_mouse.get()
    }
    pub fn set_disable_with_mouse(&self, value: bool) {
        if self.disable_with_mouse.replace(value) == value {
            return;
        }
        self.save(|settings| settings.set_bool("Touchpad/disableWithMouse", value));
        self.notify(&self.disable_with_mouse_changed, "disableWithMouseChanged");
    }
    pub fn disable_while_typing(&self) -> bool {
        self.disable_while_typing.get()
    }
    pub fn set_disable_while_typing(&self, value: bool) {
        if self.disable_while_typing.replace(value) == value {
            return;
        }
        self.save(|settings| settings.set_bool("Touchpad/disableWhileTyping", value));
        self.notify(
            &self.disable_while_typing_changed,
            "disableWhileTypingChanged",
        );
    }
    pub fn tap_to_click(&self) -> bool {
        self.tap_to_click.get()
    }
    pub fn set_tap_to_click(&self, value: bool) {
        if self.tap_to_click.replace(value) == value {
            return;
        }
        self.save(|settings| settings.set_bool("Touchpad/tapToClick", value));
        self.notify(&self.tap_to_click_changed, "tapToClickChanged");
    }
    pub fn tap_dragging(&self) -> bool {
        self.tap_dragging.get()
    }
    pub fn set_tap_dragging(&self, value: bool) {
        if self.tap_dragging.replace(value) == value {
            return;
        }
        self.save(|settings| settings.set_bool("Touchpad/tapDragging", value));
        self.notify(&self.tap_dragging_changed, "tapDraggingChanged");
    }
    pub fn natural_scroll(&self) -> bool {
        self.natural_scroll.get()
    }
    pub fn set_natural_scroll(&self, value: bool) {
        if self.natural_scroll.replace(value) == value {
            return;
        }
        self.save(|settings| settings.set_bool("Touchpad/naturalScroll", value));
        self.notify(&self.natural_scroll_changed, "naturalScrollChanged");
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
        self.save(|settings| settings.set_double("Touchpad/pointerAcceleration", value));
        self.notify(
            &self.pointer_acceleration_changed,
            "pointerAccelerationChanged",
        );
    }
    pub fn scroll_speed(&self) -> f64 {
        self.scroll_speed.get()
    }
    pub fn set_scroll_speed(&self, value: f64) {
        if !value.is_finite() {
            return;
        }
        let value = value.clamp(0.1, 2.0);
        if self.scroll_speed.replace(value) == value {
            return;
        }
        self.save(|settings| settings.set_double("Touchpad/scrollSpeed", value));
        self.notify(&self.scroll_speed_changed, "scrollSpeedChanged");
    }
    pub fn secondary_click_configurable(&self) -> bool {
        self.secondary_click_configurable.get()
    }
    pub fn set_secondary_click_configurable(&self, value: bool) {
        if self.secondary_click_configurable.replace(value) == value {
            return;
        }
        self.notify(
            &self.secondary_click_configurable_changed,
            "secondaryClickConfigurableChanged",
        );
    }
    pub fn two_finger_secondary_click(&self) -> bool {
        self.two_finger_secondary_click.get()
    }
    pub fn set_two_finger_secondary_click(&self, value: bool) {
        if self.two_finger_secondary_click.replace(value) == value {
            return;
        }
        self.save(|settings| settings.set_bool("Touchpad/twoFingerSecondaryClick", value));
        self.notify(
            &self.two_finger_secondary_click_changed,
            "twoFingerSecondaryClickChanged",
        );
    }
}
struct TouchpadWire {
    owner: LocalProxy<TouchpadSettings>,
}
#[zbus::interface(name = "ru.medusium.lawn.Touchpad1")]
impl TouchpadWire {
    #[zbus(property(emits_changed_signal = "false"), name = "available")]
    async fn available(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, |state| state.available()).await
    }
    #[zbus(signal, name = "availableChanged")]
    async fn available_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"), name = "enabled")]
    async fn enabled(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, |state| state.enabled()).await
    }
    #[zbus(name = "setEnabled")]
    async fn set_enabled(&self, enabled: bool) -> zbus::fdo::Result<()> {
        local(&self.owner, move |state| state.set_enabled(enabled)).await
    }
    #[zbus(signal, name = "enabledChanged")]
    async fn enabled_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"), name = "disableWithMouse")]
    async fn disable_with_mouse(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, |state| state.disable_with_mouse()).await
    }
    #[zbus(name = "setDisableWithMouse")]
    async fn set_disable_with_mouse(&self, enabled: bool) -> zbus::fdo::Result<()> {
        local(&self.owner, move |state| {
            state.set_disable_with_mouse(enabled)
        })
        .await
    }
    #[zbus(signal, name = "disableWithMouseChanged")]
    async fn disable_with_mouse_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"), name = "disableWhileTyping")]
    async fn disable_while_typing(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, |state| state.disable_while_typing()).await
    }
    #[zbus(name = "setDisableWhileTyping")]
    async fn set_disable_while_typing(&self, enabled: bool) -> zbus::fdo::Result<()> {
        local(&self.owner, move |state| {
            state.set_disable_while_typing(enabled)
        })
        .await
    }
    #[zbus(signal, name = "disableWhileTypingChanged")]
    async fn disable_while_typing_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"), name = "tapToClick")]
    async fn tap_to_click(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, |state| state.tap_to_click()).await
    }
    #[zbus(name = "setTapToClick")]
    async fn set_tap_to_click(&self, enabled: bool) -> zbus::fdo::Result<()> {
        local(&self.owner, move |state| state.set_tap_to_click(enabled)).await
    }
    #[zbus(signal, name = "tapToClickChanged")]
    async fn tap_to_click_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"), name = "tapDragging")]
    async fn tap_dragging(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, |state| state.tap_dragging()).await
    }
    #[zbus(name = "setTapDragging")]
    async fn set_tap_dragging(&self, enabled: bool) -> zbus::fdo::Result<()> {
        local(&self.owner, move |state| state.set_tap_dragging(enabled)).await
    }
    #[zbus(signal, name = "tapDraggingChanged")]
    async fn tap_dragging_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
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
    #[zbus(property(emits_changed_signal = "false"), name = "scrollSpeed")]
    async fn scroll_speed(&self) -> zbus::fdo::Result<f64> {
        local(&self.owner, |state| state.scroll_speed()).await
    }
    #[zbus(name = "setScrollSpeed")]
    async fn set_scroll_speed(&self, value: f64) -> zbus::fdo::Result<()> {
        local(&self.owner, move |state| state.set_scroll_speed(value)).await
    }
    #[zbus(signal, name = "scrollSpeedChanged")]
    async fn scroll_speed_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(
        property(emits_changed_signal = "false"),
        name = "secondaryClickConfigurable"
    )]
    async fn secondary_click_configurable(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, |state| state.secondary_click_configurable()).await
    }
    #[zbus(signal, name = "secondaryClickConfigurableChanged")]
    async fn secondary_click_configurable_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(
        property(emits_changed_signal = "false"),
        name = "twoFingerSecondaryClick"
    )]
    async fn two_finger_secondary_click(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, |state| state.two_finger_secondary_click()).await
    }
    #[zbus(name = "setTwoFingerSecondaryClick")]
    async fn set_two_finger_secondary_click(&self, enabled: bool) -> zbus::fdo::Result<()> {
        local(&self.owner, move |state| {
            state.set_two_finger_secondary_click(enabled)
        })
        .await
    }
    #[zbus(signal, name = "twoFingerSecondaryClickChanged")]
    async fn two_finger_secondary_click_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(signal, name = "settingsChanged")]
    async fn settings_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}
