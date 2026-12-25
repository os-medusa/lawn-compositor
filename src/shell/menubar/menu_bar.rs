// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
#![allow(non_snake_case)] // D-Bus source argument casing
use super::{
    app_menu_registrar::AppMenuRegistrar,
    battery::{Battery, StatusFactory},
    brightness::Brightness,
    clock_format,
    gtk_settings::GtkSettings,
    mpris::{MprisManager, MprisPlayer},
    power_actions::{Action, PowerActions},
    status_notifier_watcher::StatusNotifierWatcher,
    system_tray_model::SystemTrayModel,
};
use crate::{
    ipc::local_dispatch::{LocalEndpoint, LocalProxy},
    shell::common::file_thread::{run_on_file_thread, write_settings},
};
use futures_lite::StreamExt;
use lawn_toolkit::base::{
    dbus::{Connection, Object, Slot},
    event_loop::EventLoop,
    locale::{Locale, RegionalPreferences},
    settings::Settings,
    signal::Signal,
    thread_pool::Job,
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::{Rc, Weak},
};
const SERVICE: &str = "org.cutefish.MenuBar";
const PATH: &str = "/MenuBar";
const KEYS: [&str; 4] = [
    "MenuBar/ShowWiFi",
    "MenuBar/ShowBattery",
    "MenuBar/ShowSound",
    "MenuBar/ShowBluetooth",
];
const DEFAULT: [bool; 4] = [true, true, true, false];
const BACKGROUND: &str = "MenuBar/ShowBackground";
const GRADIENT: &str = "MenuBar/BackgroundGradient";
const TONE: &str = "MenuBar/BackgroundTone";
const OPACITY: &str = "MenuBar/BackgroundOpacity";
const DATE: &str = "MenuBar/ShowClockDate";
const SECONDS: &str = "MenuBar/ShowClockSeconds";
pub const MIN_BACKGROUND_OPACITY: i32 = 20;
pub const MAX_BACKGROUND_OPACITY: i32 = 100;
pub const DEFAULT_BACKGROUND_OPACITY: i32 = 60;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Control {
    WiFi,
    Battery,
    Sound,
    Bluetooth,
}
impl Control {
    pub fn from_name(v: &str) -> Option<Self> {
        match v {
            "wifi" => Some(Self::WiFi),
            "battery" => Some(Self::Battery),
            "sound" => Some(Self::Sound),
            "bluetooth" => Some(Self::Bluetooth),
            _ => None,
        }
    }
}
fn canonical_tone(v: &str) -> Option<&str> {
    match v {
        "wallpaper" | "auto" => Some("system"),
        "system" | "light" | "dark" => Some(v),
        _ => None,
    }
}
/// The source's shared MenuBar backdrop settings, independent of tray,
/// battery, app-menu registration or any particular presentation host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackgroundPreferences {
    pub shown: bool,
    pub gradient: bool,
    pub tone: BackgroundTone,
    pub opacity: i32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundTone {
    System,
    Dark,
    Light,
}
impl BackgroundTone {
    fn from_setting(v: &str) -> Self {
        match canonical_tone(v) {
            Some("dark") => Self::Dark,
            Some("light") => Self::Light,
            _ => Self::System,
        }
    }
}
impl Default for BackgroundPreferences {
    fn default() -> Self {
        Self {
            shown: false,
            gradient: false,
            tone: BackgroundTone::System,
            opacity: DEFAULT_BACKGROUND_OPACITY,
        }
    }
}
impl BackgroundPreferences {
    pub fn read(settings: &mut Settings) -> Self {
        Self {
            shown: settings.bool_value(BACKGROUND, false),
            gradient: settings.bool_value(GRADIENT, false),
            tone: BackgroundTone::from_setting(&settings.string_value(TONE, "system")),
            opacity: settings
                .int_value(OPACITY, i64::from(DEFAULT_BACKGROUND_OPACITY))
                .clamp(
                    i64::from(MIN_BACKGROUND_OPACITY),
                    i64::from(MAX_BACKGROUND_OPACITY),
                ) as i32,
        }
    }
}
struct Loaded {
    shown: [bool; 4],
    background: bool,
    gradient: bool,
    tone: String,
    opacity: i32,
    date: bool,
    seconds: bool,
}
impl Loaded {
    fn read(path: PathBuf) -> Self {
        let mut s = Settings::new(path);
        let stored = s.string_value(TONE, "system");
        let tone = canonical_tone(&stored).unwrap_or("system").to_owned();
        if canonical_tone(&stored).is_some() && tone != stored {
            s.set_value(TONE, &tone);
            let _ = s.sync();
        }
        let background = BackgroundPreferences::read(&mut s);
        Self {
            shown: std::array::from_fn(|i| s.bool_value(KEYS[i], DEFAULT[i])),
            background: background.shown,
            gradient: background.gradient,
            tone,
            opacity: background.opacity,
            date: s.bool_value(DATE, true),
            seconds: s.bool_value(SECONDS, false),
        }
    }
}
#[derive(Default)]
struct Known {
    gradient: bool,
    tone: bool,
    opacity: bool,
    date: bool,
    seconds: bool,
}
pub struct MenuBar {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    bus: Option<Connection>,
    path: PathBuf,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    object: RefCell<Option<Object<Wire>>>,
    language_watch: RefCell<Slot>,
    language: RefCell<Option<Job>>,
    load: RefCell<Option<Job>>,
    watcher: Rc<StatusNotifierWatcher>,
    tray: Rc<SystemTrayModel>,
    registrar: Option<Rc<AppMenuRegistrar>>,
    gtk: GtkSettings,
    mpris: Rc<MprisManager>,
    battery: Rc<Battery>,
    brightness: Rc<Brightness>,
    power: Rc<PowerActions>,
    controls: Cell<[bool; 4]>,
    control_set: Cell<[bool; 4]>,
    background: Cell<bool>,
    background_set: Cell<bool>,
    tone: RefCell<String>,
    gradient: Cell<bool>,
    opacity: Cell<i32>,
    date: Cell<bool>,
    seconds: Cell<bool>,
    known: RefCell<Known>,
    locale: RefCell<String>,
    format: RefCell<String>,
    twenty_four: Cell<bool>,
    pub time_format_changed: Signal<()>,
    pub controls_changed: Signal<()>,
    pub background_changed: Signal<()>,
}
impl MenuBar {
    /// Session service owner supplies a lawn-framework BatteryStatus factory
    /// instead of cloning UPower and the system service in the compositor.
    pub fn new(
        ev: &Rc<EventLoop>,
        bus: Option<Connection>,
        path: PathBuf,
        battery_status: Option<StatusFactory>,
    ) -> Rc<Self> {
        Self::new_with_tasks(ev, bus, path, battery_status, None)
    }
    pub fn new_with_tasks(
        ev: &Rc<EventLoop>,
        bus: Option<Connection>,
        path: PathBuf,
        battery_status: Option<StatusFactory>,
        tasks: Option<Rc<crate::shell::common::task_manager::TaskManager>>,
    ) -> Rc<Self> {
        let battery = Battery::new(ev, path.clone(), battery_status.as_ref().map(|f| f()));
        if let Some(f) = battery_status {
            battery.follow_service(bus.clone(), f);
        }
        let watcher = StatusNotifierWatcher::new(ev, bus.clone());
        let tray = SystemTrayModel::new(ev, &watcher, bus.clone(), tasks, None);
        let c = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ev: ev.clone(),
            bus: bus.clone(),
            path: path.clone(),
            endpoint: Default::default(),
            object: Default::default(),
            language_watch: Default::default(),
            language: Default::default(),
            load: Default::default(),
            watcher,
            tray,
            registrar: bus.as_ref().map(|b| AppMenuRegistrar::new(ev, b)),
            gtk: GtkSettings::new(bus.clone()),
            mpris: MprisManager::new(ev, bus.clone()),
            battery,
            brightness: Brightness::new(ev, bus.clone()),
            power: PowerActions::new(ev, bus.clone()),
            controls: Cell::new(DEFAULT),
            control_set: Cell::new([false; 4]),
            background: Cell::new(false),
            background_set: Cell::new(false),
            tone: RefCell::new("system".into()),
            gradient: Cell::new(false),
            opacity: Cell::new(DEFAULT_BACKGROUND_OPACITY),
            date: Cell::new(true),
            seconds: Cell::new(false),
            known: Default::default(),
            locale: Default::default(),
            format: RefCell::new(clock_format::pattern_with_options("", false, true, false)),
            twenty_four: Cell::new(false),
            time_format_changed: Default::default(),
            controls_changed: Default::default(),
            background_changed: Default::default(),
        });
        c.endpoint.replace(Some(LocalEndpoint::register(&c, ev)));
        if let Some(bus) = &c.bus {
            let p = bus.proxy(
                "org.cutefish.Services",
                "/org/cutefish/Services/Language",
                "org.cutefish.Services.Language",
            );
            let l = c.local();
            let _old = c.language_watch.replace(bus.spawn(async move {
                if let Ok(mut ss) = p.signals(Some("languageChanged")).await {
                    while ss.next().await.is_some() {
                        l.post(|c| c.reload_language());
                    }
                }
            }));
        }
        c.reload_language();
        let w = c.this.clone();
        c.load.replace(Some(run_on_file_thread(
            ev,
            move || Loaded::read(path),
            move |r| {
                if let Some(c) = w.upgrade() {
                    c.apply_loaded(r);
                }
            },
        )));
        c
    }
    fn local(&self) -> LocalProxy<Self> {
        self.endpoint.borrow().as_ref().unwrap().proxy()
    }
    pub fn register_services(&self) -> bool {
        if self.object.borrow().is_none() {
            let Some(bus) = &self.bus else { return false };
            let Ok(o) = async_io::block_on(Object::publish(bus, PATH, Wire(self.local()))) else {
                return false;
            };
            if !async_io::block_on(bus.request_name(SERVICE)).unwrap_or(false) {
                let _ = async_io::block_on(o.unpublish());
                return false;
            }
            self.object.replace(Some(o));
        }
        let watcher = self.watcher.register_service();
        let registrar = self
            .registrar
            .as_ref()
            .is_some_and(|r| r.register_service());
        let gtk = self.gtk.register_service();
        watcher && registrar && gtk
    }
    pub fn brightness(&self) -> &Rc<Brightness> {
        &self.brightness
    }
    pub fn battery(&self) -> &Rc<Battery> {
        &self.battery
    }
    pub fn system_tray(&self) -> &Rc<SystemTrayModel> {
        &self.tray
    }
    pub fn watcher(&self) -> &Rc<StatusNotifierWatcher> {
        &self.watcher
    }
    pub fn app_menu_registrar(&self) -> Option<Rc<AppMenuRegistrar>> {
        self.registrar.clone()
    }
    pub fn mpris(&self) -> &Rc<MprisManager> {
        &self.mpris
    }
    pub fn power_actions(&self) -> &Rc<PowerActions> {
        &self.power
    }
    fn apply_loaded(&self, l: Loaded) {
        let mut shown = self.controls.get();
        let mut changed = false;
        for i in 0..4 {
            if !self.control_set.get()[i] && l.shown[i] != shown[i] {
                shown[i] = l.shown[i];
                changed = true;
            }
        }
        self.controls.set(shown);
        if changed {
            self.controls_changed.emit(());
        }
        let mut k = self.known.borrow_mut();
        let mut bg = false;
        let mut clock = false;
        if !k.gradient {
            bg |= self.gradient.replace(l.gradient) != l.gradient;
        }
        k.gradient = true;
        if !k.tone {
            bg |= *self.tone.borrow() != l.tone;
            self.tone.replace(l.tone);
        }
        k.tone = true;
        if !k.opacity {
            bg |= self.opacity.replace(l.opacity) != l.opacity;
        }
        k.opacity = true;
        if !k.date {
            clock |= self.date.replace(l.date) != l.date;
        }
        k.date = true;
        if !k.seconds {
            clock |= self.seconds.replace(l.seconds) != l.seconds;
        }
        k.seconds = true;
        drop(k);
        if clock {
            self.update_time_format();
        }
        if !self.background_set.get() && self.background.replace(l.background) != l.background {
            bg = true;
        }
        if bg {
            self.background_changed.emit(());
        }
    }
    fn update_time_format(&self) {
        self.format.replace(clock_format::pattern_with_options(
            &self.locale.borrow(),
            self.twenty_four.get(),
            self.date.get(),
            self.seconds.get(),
        ));
        self.time_format_changed.emit(());
    }
    pub fn reload_language(&self) {
        let services = self
            .path
            .parent()
            .unwrap_or(std::path::Path::new(""))
            .join("services.conf");
        let w = self.this.clone();
        self.language.replace(Some(run_on_file_thread(
            &self.ev,
            move || {
                let mut language =
                    Settings::new(services.clone()).string_value("Language/language", "");
                if language.is_empty() {
                    language = Locale::system_language();
                }
                let mut p = RegionalPreferences::read(&services);
                if p.region.is_empty() {
                    p.region = Locale::system_region();
                }
                let loc = Locale::regional(&language, &p);
                let name = loc.formats_id();
                let hours = p
                    .twenty_four_hour
                    .unwrap_or_else(|| clock_format::uses_twenty_four_hour_time(&name));
                (name, hours)
            },
            move |(name, hours)| {
                if let Some(c) = w.upgrade() {
                    if *c.locale.borrow() != name || c.twenty_four.get() != hours {
                        c.locale.replace(name);
                        c.twenty_four.set(hours);
                        c.update_time_format();
                    }
                }
            },
        )));
    }
    pub fn time_locale(&self) -> String {
        self.locale.borrow().clone()
    }
    pub fn time_format(&self) -> String {
        self.format.borrow().clone()
    }
    pub fn twenty_four_time(&self) -> bool {
        self.twenty_four.get()
    }
    pub fn is_control_shown(&self, c: Control) -> bool {
        self.controls.get()[c as usize]
    }
    pub fn set_control_shown(&self, c: Control, v: bool) {
        let i = c as usize;
        let mut s = self.control_set.get();
        s[i] = true;
        self.control_set.set(s);
        let mut shown = self.controls.get();
        if shown[i] == v {
            return;
        }
        shown[i] = v;
        self.controls.set(shown);
        write_settings(self.path.clone(), move |s| s.set_bool(KEYS[i], v));
        self.controls_changed.emit(());
    }
    pub fn background_preferences(&self) -> BackgroundPreferences {
        BackgroundPreferences {
            shown: self.is_background_shown(),
            gradient: self.background_gradient(),
            tone: BackgroundTone::from_setting(&self.background_tone()),
            opacity: self.background_opacity(),
        }
    }
    pub fn is_background_shown(&self) -> bool {
        self.background.get()
    }
    pub fn set_background_shown(&self, v: bool) {
        self.background_set.set(true);
        if self.background.replace(v) == v {
            return;
        }
        write_settings(self.path.clone(), move |s| s.set_bool(BACKGROUND, v));
        self.background_changed.emit(());
    }
    pub fn background_gradient(&self) -> bool {
        self.gradient.get()
    }
    pub fn set_background_gradient(&self, v: bool) {
        let mut k = self.known.borrow_mut();
        if k.gradient && self.gradient.get() == v {
            return;
        }
        k.gradient = true;
        drop(k);
        self.gradient.set(v);
        write_settings(self.path.clone(), move |s| s.set_bool(GRADIENT, v));
        self.background_changed.emit(());
    }
    pub fn background_tone(&self) -> String {
        self.tone.borrow().clone()
    }
    pub fn set_background_tone(&self, v: &str) {
        let Some(v) = canonical_tone(v) else { return };
        let mut k = self.known.borrow_mut();
        if k.tone && *self.tone.borrow() == v {
            return;
        }
        k.tone = true;
        drop(k);
        self.tone.replace(v.into());
        let v = v.to_owned();
        write_settings(self.path.clone(), move |s| s.set_value(TONE, &v));
        self.background_changed.emit(());
    }
    pub fn background_opacity(&self) -> i32 {
        self.opacity.get()
    }
    pub fn set_background_opacity(&self, v: i32) {
        let v = v.clamp(MIN_BACKGROUND_OPACITY, MAX_BACKGROUND_OPACITY);
        let mut k = self.known.borrow_mut();
        if k.opacity && self.opacity.get() == v {
            return;
        }
        k.opacity = true;
        drop(k);
        self.opacity.set(v);
        write_settings(self.path.clone(), move |s| s.set_int(OPACITY, v));
        self.background_changed.emit(());
    }
    pub fn clock_date_shown(&self) -> bool {
        self.date.get()
    }
    pub fn set_clock_date_shown(&self, v: bool) {
        let mut k = self.known.borrow_mut();
        if k.date && self.date.get() == v {
            return;
        }
        k.date = true;
        drop(k);
        self.date.set(v);
        write_settings(self.path.clone(), move |s| s.set_bool(DATE, v));
        self.update_time_format();
    }
    pub fn clock_seconds_shown(&self) -> bool {
        self.seconds.get()
    }
    pub fn set_clock_seconds_shown(&self, v: bool) {
        let mut k = self.known.borrow_mut();
        if k.seconds && self.seconds.get() == v {
            return;
        }
        k.seconds = true;
        drop(k);
        self.seconds.set(v);
        write_settings(self.path.clone(), move |s| s.set_bool(SECONDS, v));
        self.update_time_format();
    }
}
impl Drop for MenuBar {
    fn drop(&mut self) {
        if self.object.get_mut().is_some() {
            if let Some(bus) = &self.bus {
                let _ = async_io::block_on(bus.release_name(SERVICE));
            }
        }
    }
}
struct Wire(LocalProxy<MenuBar>);
impl Wire {
    async fn invoke(&self, f: impl FnOnce(Rc<MenuBar>) + Send + 'static) {
        self.0.call(f).await;
    }
    async fn media(&self, f: fn(&MprisPlayer)) {
        self.invoke(move |c| {
            if let Some(p) = c.mpris.current() {
                f(&p);
            }
        })
        .await;
    }
}
#[zbus::interface(name = "org.cutefish.MenuBar")]
impl Wire {
    #[zbus(name = "setBatteryPercentage")]
    async fn set_battery_percentage(&self, batteryPercentage: bool) {
        self.invoke(move |c| c.battery.set_show_percentage(batteryPercentage))
            .await;
    }
    #[zbus(name = "setControlShown")]
    async fn set_control_shown(&self, control: String, shown: bool) {
        self.invoke(move |c| {
            if let Some(x) = Control::from_name(&control) {
                c.set_control_shown(x, shown);
            }
        })
        .await;
    }
    #[zbus(name = "setBackgroundShown")]
    async fn set_background_shown(&self, shown: bool) {
        self.invoke(move |c| c.set_background_shown(shown)).await;
    }
    #[zbus(name = "setBackgroundGradient")]
    async fn set_background_gradient(&self, enabled: bool) {
        self.invoke(move |c| c.set_background_gradient(enabled))
            .await;
    }
    #[zbus(name = "setBackgroundTone")]
    async fn set_background_tone(&self, tone: String) {
        self.invoke(move |c| c.set_background_tone(&tone)).await;
    }
    #[zbus(name = "setBackgroundOpacity")]
    async fn set_background_opacity(&self, percent: i32) {
        self.invoke(move |c| c.set_background_opacity(percent))
            .await;
    }
    #[zbus(name = "setClockDateShown")]
    async fn set_clock_date_shown(&self, shown: bool) {
        self.invoke(move |c| c.set_clock_date_shown(shown)).await;
    }
    #[zbus(name = "setClockSecondsShown")]
    async fn set_clock_seconds_shown(&self, shown: bool) {
        self.invoke(move |c| c.set_clock_seconds_shown(shown)).await;
    }
    #[zbus(name = "mediaPlayPause")]
    async fn media_play_pause(&self) {
        self.media(MprisPlayer::play_pause).await;
    }
    #[zbus(name = "mediaPause")]
    async fn media_pause(&self) {
        self.media(MprisPlayer::pause).await;
    }
    #[zbus(name = "mediaPrevious")]
    async fn media_previous(&self) {
        self.media(MprisPlayer::previous).await;
    }
    #[zbus(name = "mediaNext")]
    async fn media_next(&self) {
        self.media(MprisPlayer::next).await;
    }
    #[zbus(name = "mediaStop")]
    async fn media_stop(&self) {
        self.media(MprisPlayer::stop).await;
    }
    #[zbus(name = "requestLogout")]
    async fn request_logout(&self) {
        self.invoke(|c| c.power.request(Action::Logout)).await;
    }
    #[zbus(name = "requestReboot")]
    async fn request_reboot(&self) {
        self.invoke(|c| c.power.request(Action::Reboot)).await;
    }
    #[zbus(name = "requestShutdown")]
    async fn request_shutdown(&self) {
        self.invoke(|c| c.power.request(Action::Shutdown)).await;
    }
}
