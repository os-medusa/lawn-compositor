// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Keyboard layout list and shortcut persistence adapted from dmitry (niotsai, #114)
// and Wodsfort (#148). Use of this source code is governed by a BSD-style license in LICENSE.
// Cutefish input/keyboard_settings.{h,cpp}.
use super::{
    dbus_export::{DBusExport, local, persist, warn},
    seat::Seat,
    types::{DEFAULT_KEY_REPEAT_DELAY_MS, DEFAULT_KEY_REPEAT_INTERVAL_MS, ShortcutConvention},
};
use crate::{core::preferences::preferences_file, ipc::local_dispatch::LocalProxy};
use lawn_toolkit::base::{
    dbus::Connection, event_loop::EventLoop, settings::Settings, signal::Signal,
};
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
};
use zbus::object_server::SignalEmitter;
const SERVICE: &str = "org.cutefish.Keyboard1";
const PATH: &str = "/org/cutefish/Keyboard1";
const SWITCH: &str = "Super+Space";
fn valid_switch(s: &str) -> bool {
    matches!(s, SWITCH | "Alt+Shift" | "Ctrl+Shift")
}
fn token(t: &str) -> bool {
    t.len() <= 64
        && t.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && t.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
fn valid(v: &[String]) -> bool {
    (1..=4).contains(&v.len())
        && v.iter()
            .enumerate()
            .all(|(i, s)| token(s) && !s.ends_with('-') && !v[..i].contains(s))
}
fn unquote(s: &[u8]) -> &[u8] {
    let s = s.trim_ascii();
    if s.len() >= 2 && matches!(s[0], b'\'' | b'"') && s[0] == s[s.len() - 1] {
        &s[1..s.len() - 1]
    } else {
        s.split(|b| *b == b'#')
            .next()
            .unwrap_or_default()
            .trim_ascii()
    }
}
fn first(s: &[u8]) -> &str {
    std::str::from_utf8(
        s.split(|b| *b == b',')
            .next()
            .unwrap_or_default()
            .trim_ascii(),
    )
    .unwrap_or("")
}
pub fn read_system_keyboard_layout(files: &[impl AsRef<Path>]) -> String {
    for path in files {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        let (mut l, mut v): (&[u8], &[u8]) = (b"", b"");
        for line in bytes.split(|b| *b == b'\n') {
            let line = line.trim_ascii();
            if line.first() == Some(&b'#') {
                continue;
            }
            let Some(eq) = line.iter().position(|b| *b == b'=') else {
                continue;
            };
            match line[..eq].trim_ascii() {
                b"XKBLAYOUT" => l = unquote(&line[eq + 1..]),
                b"XKBVARIANT" => v = unquote(&line[eq + 1..]),
                _ => (),
            }
        }
        let l = first(l);
        let v = first(v);
        if !token(l) {
            continue;
        }
        let combined = if token(v) {
            format!("{l}-{v}")
        } else {
            l.to_string()
        };
        return if combined == "us" {
            String::new()
        } else {
            combined
        };
    }
    String::new()
}
type Applier = Rc<dyn Fn(&[String], &str) -> bool>;
pub struct KeyboardSettings {
    settings: RefCell<Settings>,
    export: RefCell<Option<DBusExport<Wire, Self>>>,
    applier: RefCell<Option<Applier>>,
    enabled: Cell<bool>,
    delay: Cell<i32>,
    interval: Cell<i32>,
    active: RefCell<String>,
    system: RefCell<String>,
    layouts: RefCell<Vec<String>>,
    shortcut: RefCell<String>,
    convention: Cell<ShortcutConvention>,
    num_lock: Cell<bool>,
    pub repeat_enabled_changed: Signal<()>,
    pub repeat_delay_changed: Signal<()>,
    pub repeat_interval_changed: Signal<()>,
    pub layout_changed: Signal<()>,
    pub layouts_changed: Signal<()>,
    pub layout_switch_shortcut_changed: Signal<()>,
    pub shortcut_convention_changed: Signal<()>,
}
impl KeyboardSettings {
    pub fn new(file: Option<PathBuf>) -> Rc<Self> {
        Self::with_system_files(file, &["/etc/default/keyboard", "/etc/vconsole.conf"])
    }
    pub fn with_system_files(file: Option<PathBuf>, files: &[impl AsRef<Path>]) -> Rc<Self> {
        let s = Settings::new(file.unwrap_or_else(|| preferences_file("compositor")));
        let get = |n: &str| s.string_value(&format!("Keyboard/{n}"), "");
        let stored = |n: &str, default: i32, min, max| {
            i32::try_from(s.int_value(&format!("Keyboard/{n}"), i64::from(default)))
                .unwrap_or(default)
                .clamp(min, max)
        };
        let mut active = get("layout");
        let system = read_system_keyboard_layout(files);
        let mut layouts = s.string_list_value("Keyboard/layouts", &[]);
        if !valid(&layouts) {
            layouts = vec![effective(&active, &system)]
        } else if active.is_empty() || !layouts.contains(&active) {
            active = layouts[0].clone()
        }
        let shortcut = get("layoutSwitchShortcut");
        let convention = if get("shortcutConvention") == "pc" {
            ShortcutConvention::Pc
        } else {
            ShortcutConvention::Command
        };
        Rc::new(Self {
            enabled: Cell::new(s.bool_value("Keyboard/repeatEnabled", true)),
            delay: Cell::new(stored(
                "repeatDelay",
                DEFAULT_KEY_REPEAT_DELAY_MS as i32,
                150,
                2000,
            )),
            interval: Cell::new(stored(
                "repeatInterval",
                DEFAULT_KEY_REPEAT_INTERVAL_MS as i32,
                20,
                2000,
            )),
            num_lock: Cell::new(s.bool_value("Keyboard/numLock", false)),
            active: RefCell::new(active),
            system: RefCell::new(system),
            layouts: RefCell::new(layouts),
            shortcut: RefCell::new(if valid_switch(&shortcut) {
                shortcut
            } else {
                SWITCH.into()
            }),
            convention: Cell::new(convention),
            settings: RefCell::new(s),
            export: Default::default(),
            applier: Default::default(),
            repeat_enabled_changed: Default::default(),
            repeat_delay_changed: Default::default(),
            repeat_interval_changed: Default::default(),
            layout_changed: Default::default(),
            layouts_changed: Default::default(),
            layout_switch_shortcut_changed: Default::default(),
            shortcut_convention_changed: Default::default(),
        })
    }
    pub fn repeat_enabled(&self) -> bool {
        self.enabled.get()
    }
    pub fn repeat_delay(&self) -> i32 {
        self.delay.get()
    }
    pub fn repeat_interval(&self) -> i32 {
        self.interval.get()
    }
    pub fn layout(&self) -> String {
        effective(&self.active.borrow(), &self.system.borrow())
    }
    pub fn saved_layout(&self) -> String {
        self.active.borrow().clone()
    }
    pub fn layouts(&self) -> Vec<String> {
        self.layouts.borrow().clone()
    }
    pub fn layout_switch_shortcut(&self) -> String {
        self.shortcut.borrow().clone()
    }
    pub fn shortcut_convention(&self) -> ShortcutConvention {
        self.convention.get()
    }
    pub fn shortcut_convention_name(&self) -> String {
        if self.shortcut_convention() == ShortcutConvention::Command {
            "command"
        } else {
            "pc"
        }
        .into()
    }
    pub fn num_lock(&self) -> bool {
        self.num_lock.get()
    }
    pub fn set_repeat_enabled(&self, b: bool) {
        if self.enabled.replace(b) != b {
            self.save(|s| s.set_bool("Keyboard/repeatEnabled", b));
            self.notify(&self.repeat_enabled_changed, "repeatEnabledChanged");
        }
    }
    pub fn set_repeat_delay(&self, v: i32) {
        let v = v.clamp(150, 2000);
        if self.delay.replace(v) != v {
            self.save(|s| s.set_int("Keyboard/repeatDelay", v));
            self.notify(&self.repeat_delay_changed, "repeatDelayChanged")
        }
    }
    pub fn set_repeat_interval(&self, v: i32) {
        let v = v.clamp(20, 2000);
        if self.interval.replace(v) != v {
            self.save(|s| s.set_int("Keyboard/repeatInterval", v));
            self.notify(&self.repeat_interval_changed, "repeatIntervalChanged")
        }
    }
    pub fn set_layout_applier(&self, f: Option<Rc<dyn Fn(&str) -> bool>>) {
        self.set_layouts_applier(f.map(|f| Rc::new(move |_: &[String], s: &str| f(s)) as Applier))
    }
    pub fn set_layouts_applier(&self, f: Option<Applier>) {
        self.applier.replace(f.clone());
        let Some(f) = f else { return };
        if self.active.borrow().is_empty() && self.system.borrow().is_empty() {
            return;
        }
        let old = self.layout();
        let current = self.layouts();
        if f(&current, &old) {
            return;
        }
        let saved = self.saved_layout();
        if current.len() > 1 && f(std::slice::from_ref(&saved), &saved) {
            self.layouts.replace(vec![saved]);
        } else {
            let inherited = saved.is_empty();
            self.active.borrow_mut().clear();
            let sys = self.system.borrow().clone();
            if inherited || (!sys.is_empty() && !f(std::slice::from_ref(&sys), &sys)) {
                self.system.borrow_mut().clear()
            }
            self.layouts.replace(vec![self.layout()]);
        }
        self.save_layouts();
        if self.layout() != old {
            self.notify(&self.layout_changed, "layoutChanged")
        }
        self.notify(&self.layouts_changed, "layoutsChanged");
    }
    pub fn attach_seat_layouts(&self, seat: &Rc<Seat>) {
        let weak = Rc::downgrade(seat);
        self.set_layouts_applier(Some(Rc::new(move |list, active| {
            weak.upgrade()
                .is_some_and(|s| s.set_keyboard_layouts(list, active))
        })))
    }
    pub fn set_layout(&self, n: &str) -> bool {
        if n.is_empty() {
            let system = effective("", &self.system.borrow());
            return self.apply(vec![system], String::new());
        }
        let list = self.layouts();
        if list.iter().any(|s| s == n) {
            self.apply(list, n.into())
        } else {
            self.apply(vec![n.into()], n.into())
        }
    }
    pub fn set_layouts(&self, v: &[String]) -> bool {
        let Some(first) = v.first() else { return false };
        let old = self.layout();
        let active = if v.contains(&old) { old } else { first.clone() };
        self.apply(v.into(), active)
    }
    fn apply(&self, mut v: Vec<String>, active: String) -> bool {
        let list_changed = v != *self.layouts.borrow();
        let active_changed = active != *self.active.borrow();
        if !list_changed && !active_changed {
            return true;
        }
        let Some(f) = self.applier.borrow().clone() else {
            return false;
        };
        if !valid(&v) {
            return false;
        }
        if !f(&v, if active.is_empty() { &v[0] } else { &active }) {
            if !active.is_empty() || self.system.borrow().is_empty() || !f(&["us".into()], "us") {
                return false;
            }
            self.system.borrow_mut().clear();
            v = vec!["us".into()]
        }
        self.layouts.replace(v);
        self.active.replace(active);
        self.save_layouts();
        if list_changed {
            self.notify(&self.layouts_changed, "layoutsChanged")
        }
        if active_changed {
            self.notify(&self.layout_changed, "layoutChanged")
        }
        true
    }
    fn save_layouts(&self) {
        let v = self.layouts();
        let active = self.saved_layout();
        self.save(|s| {
            if v.len() > 1 {
                s.set_string_list("Keyboard/layouts", &v)
            } else {
                s.remove("Keyboard/layouts")
            }
            if active.is_empty() {
                s.remove("Keyboard/layout")
            } else {
                s.set_value("Keyboard/layout", &active)
            }
        })
    }
    pub fn cycle_layout(&self) -> bool {
        let v = self.layouts();
        if v.len() < 2 {
            return false;
        }
        let active = self.saved_layout();
        let i = v
            .iter()
            .position(|s| s == &active)
            .map_or(0, |i| (i + 1) % v.len());
        self.set_layout(&v[i])
    }
    pub fn set_layout_switch_shortcut(&self, n: &str) -> bool {
        if !valid_switch(n) {
            return false;
        }
        if *self.shortcut.borrow() != n {
            self.shortcut.replace(n.into());
            self.save(|s| {
                if n == SWITCH {
                    s.remove("Keyboard/layoutSwitchShortcut")
                } else {
                    s.set_value("Keyboard/layoutSwitchShortcut", n)
                }
            });
            self.notify(
                &self.layout_switch_shortcut_changed,
                "layoutSwitchShortcutChanged",
            )
        }
        true
    }
    pub fn set_shortcut_convention(&self, n: &str) -> bool {
        let c = match n {
            "pc" => ShortcutConvention::Pc,
            "command" => ShortcutConvention::Command,
            _ => return false,
        };
        if self.convention.replace(c) != c {
            self.save(|s| {
                if c == ShortcutConvention::Command {
                    s.remove("Keyboard/shortcutConvention")
                } else {
                    s.set_value("Keyboard/shortcutConvention", n)
                }
            });
            self.notify(
                &self.shortcut_convention_changed,
                "shortcutConventionChanged",
            )
        }
        true
    }
    pub fn set_num_lock(&self, b: bool) {
        if self.num_lock.replace(b) != b {
            self.save(|s| {
                if b {
                    s.set_bool("Keyboard/numLock", true)
                } else {
                    s.remove("Keyboard/numLock")
                }
            });
        }
    }
    fn save(&self, f: impl FnOnce(&mut Settings)) {
        persist(&self.settings, "keyboard settings", f)
    }
    fn notify(&self, s: &Signal<()>, member: &str) {
        s.emit(());
        if let Some(e) = &*self.export.borrow() {
            e.emit_signal(member)
        }
    }
    pub fn register_service(self: &Rc<Self>, ev: &Rc<EventLoop>) -> bool {
        if self.export.borrow().is_some() {
            return true;
        }
        let Ok(c) = Connection::session() else {
            warn("Cannot export keyboard settings: no session bus");
            return false;
        };
        self.register_with_bus(ev, c)
    }
    pub fn register_with_bus(self: &Rc<Self>, ev: &Rc<EventLoop>, c: Connection) -> bool {
        if self.export.borrow().is_some() {
            return true;
        }
        let Some(e) =
            DBusExport::publish(self, ev, c, SERVICE, PATH, "keyboard settings", |owner| {
                Wire { owner }
            })
        else {
            return false;
        };
        self.export.replace(Some(e));
        true
    }
}
fn effective(active: &str, sys: &str) -> String {
    if !active.is_empty() {
        active
    } else if !sys.is_empty() {
        sys
    } else {
        "us"
    }
    .to_string()
}
struct Wire {
    owner: LocalProxy<KeyboardSettings>,
}
#[zbus::interface(name = "org.cutefish.Keyboard1")]
impl Wire {
    #[zbus(property(emits_changed_signal = "false"), name = "repeatEnabled")]
    async fn repeat_enabled(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, |s| s.repeat_enabled()).await
    }
    #[zbus(name = "setRepeatEnabled")]
    async fn set_repeat_enabled(&self, enabled: bool) -> zbus::fdo::Result<()> {
        local(&self.owner, move |s| s.set_repeat_enabled(enabled)).await
    }
    #[zbus(signal, name = "repeatEnabledChanged")]
    async fn repeat_enabled_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"), name = "repeatDelay")]
    async fn repeat_delay(&self) -> zbus::fdo::Result<i32> {
        local(&self.owner, |s| s.repeat_delay()).await
    }
    #[zbus(name = "setRepeatDelay")]
    async fn set_repeat_delay(&self, milliseconds: i32) -> zbus::fdo::Result<()> {
        local(&self.owner, move |s| s.set_repeat_delay(milliseconds)).await
    }
    #[zbus(signal, name = "repeatDelayChanged")]
    async fn repeat_delay_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"), name = "repeatInterval")]
    async fn repeat_interval(&self) -> zbus::fdo::Result<i32> {
        local(&self.owner, |s| s.repeat_interval()).await
    }
    #[zbus(name = "setRepeatInterval")]
    async fn set_repeat_interval(&self, milliseconds: i32) -> zbus::fdo::Result<()> {
        local(&self.owner, move |s| s.set_repeat_interval(milliseconds)).await
    }
    #[zbus(signal, name = "repeatIntervalChanged")]
    async fn repeat_interval_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"), name = "layout")]
    async fn layout(&self) -> zbus::fdo::Result<String> {
        local(&self.owner, |s| s.layout()).await
    }
    #[zbus(name = "setLayout", out_args("result"))]
    async fn set_layout(&self, name: String) -> zbus::fdo::Result<bool> {
        local(&self.owner, move |s| s.set_layout(&name)).await
    }
    #[zbus(signal, name = "layoutChanged")]
    async fn layout_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"), name = "layouts")]
    async fn layouts(&self) -> zbus::fdo::Result<Vec<String>> {
        local(&self.owner, |s| s.layouts()).await
    }
    #[zbus(name = "setLayouts", out_args("result"))]
    async fn set_layouts(&self, layouts: Vec<String>) -> zbus::fdo::Result<bool> {
        local(&self.owner, move |s| s.set_layouts(&layouts)).await
    }
    #[zbus(signal, name = "layoutsChanged")]
    async fn layouts_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(
        property(emits_changed_signal = "false"),
        name = "layoutSwitchShortcut"
    )]
    async fn layout_switch_shortcut(&self) -> zbus::fdo::Result<String> {
        local(&self.owner, |s| s.layout_switch_shortcut()).await
    }
    #[zbus(name = "setLayoutSwitchShortcut", out_args("result"))]
    async fn set_layout_switch_shortcut(&self, shortcut: String) -> zbus::fdo::Result<bool> {
        local(&self.owner, move |s| {
            s.set_layout_switch_shortcut(&shortcut)
        })
        .await
    }
    #[zbus(signal, name = "layoutSwitchShortcutChanged")]
    async fn layout_switch_shortcut_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[zbus(property(emits_changed_signal = "false"), name = "shortcutConvention")]
    async fn shortcut_convention(&self) -> zbus::fdo::Result<String> {
        local(&self.owner, |s| s.shortcut_convention_name()).await
    }
    #[zbus(name = "setShortcutConvention", out_args("result"))]
    async fn set_shortcut_convention(&self, name: String) -> zbus::fdo::Result<bool> {
        local(&self.owner, move |s| s.set_shortcut_convention(&name)).await
    }
    #[zbus(signal, name = "shortcutConventionChanged")]
    async fn shortcut_convention_changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}
