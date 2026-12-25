// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source: hot_corner_settings.{h,cpp}.
use super::{
    accelerator::{ALT, CONTROL, META, SHIFT},
    actions::Action,
    hot_corner::{HotCorner, HotCornerBinding},
};
use crate::{
    core::preferences::preferences_file,
    input::dbus_export::{DBusExport, local, persist, warn},
    ipc::local_dispatch::LocalProxy,
};
use lawn_toolkit::base::{
    dbus::Connection, event_loop::EventLoop, settings::Settings, signal::Signal,
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};
use zbus::object_server::SignalEmitter;
const MASK: u32 = SHIFT | CONTROL | ALT | META;
const SERVICE: &str = "org.cutefish.HotCorners1";
const PATH: &str = "/org/cutefish/HotCorners1";
const KEYS: [&str; 4] = ["TopLeft", "TopRight", "BottomLeft", "BottomRight"];
pub struct HotCornerSettings {
    settings: RefCell<Settings>,
    bindings: Cell<[HotCornerBinding; 4]>,
    source: RefCell<Option<Box<dyn Fn() -> u32>>>,
    export: RefCell<Option<DBusExport<Wire, Self>>>,
    pub changed: Signal<()>,
}
impl HotCornerSettings {
    pub fn new(file: Option<PathBuf>) -> Rc<Self> {
        let settings = Settings::new(file.unwrap_or_else(|| preferences_file("compositor")));
        let bindings = std::array::from_fn(|i| {
            let k = format!("HotCorners/{}", KEYS[i]);
            let action = Action::from_name(&settings.string_value(&k, ""));
            let modifiers = if action.is_some() {
                u32::try_from(settings.int_value(&format!("{k}Modifiers"), 0)).unwrap_or(0) & MASK
            } else {
                0
            };
            HotCornerBinding { action, modifiers }
        });
        Rc::new(Self {
            settings: RefCell::new(settings),
            bindings: Cell::new(bindings),
            source: Default::default(),
            export: Default::default(),
            changed: Default::default(),
        })
    }
    pub fn binding(&self, c: HotCorner) -> HotCornerBinding {
        self.bindings.get()[c as usize]
    }
    pub fn set_modifier_source(&self, s: impl Fn() -> u32 + 'static) {
        self.source.replace(Some(Box::new(s)));
    }
    pub fn held_modifiers(&self) -> i32 {
        self.source
            .borrow()
            .as_ref()
            .map_or(0, |f| (f() & MASK) as i32)
    }
    pub fn set_corner(&self, corner: &str, name: &str, mods: i32) {
        let Some(i) = ["top-left", "top-right", "bottom-left", "bottom-right"]
            .iter()
            .position(|c| *c == corner)
        else {
            return;
        };
        let action = Action::from_name(name);
        let b = HotCornerBinding {
            action,
            modifiers: if action.is_some() {
                mods as u32 & MASK
            } else {
                0
            },
        };
        let mut all = self.bindings.get();
        if all[i] == b {
            return;
        }
        all[i] = b;
        self.bindings.set(all);
        let k = format!("HotCorners/{}", KEYS[i]);
        let m = format!("{k}Modifiers");
        persist(&self.settings, "hot corner settings", |s| {
            if let Some(a) = action {
                s.set_value(&k, &a.name());
                s.set_int(&m, b.modifiers);
            } else {
                s.remove(&k);
                s.remove(&m);
            }
        });
        self.changed.emit(());
        if let Some(e) = &*self.export.borrow() {
            e.emit_signal("changed")
        }
    }
    pub fn register_service(self: &Rc<Self>, ev: &Rc<EventLoop>) -> bool {
        if self.export.borrow().is_some() {
            return true;
        }
        let Ok(connection) = Connection::session() else {
            warn("Cannot export hot corner settings: no session bus");
            return false;
        };
        self.register_with_bus(ev, connection)
    }
    pub fn register_with_bus(self: &Rc<Self>, ev: &Rc<EventLoop>, connection: Connection) -> bool {
        if self.export.borrow().is_some() {
            return true;
        }
        let Some(e) = DBusExport::publish(
            self,
            ev,
            connection,
            SERVICE,
            PATH,
            "hot corner settings",
            |owner| Wire { owner },
        ) else {
            return false;
        };
        self.export.replace(Some(e));
        true
    }
}
struct Wire {
    owner: LocalProxy<HotCornerSettings>,
}
#[zbus::interface(name = "org.cutefish.HotCorners1")]
impl Wire {
    #[zbus(property(emits_changed_signal = "false"), name = "topLeft")]
    async fn top_left(&self) -> zbus::fdo::Result<String> {
        local(&self.owner, |s| {
            s.binding(HotCorner::TopLeft)
                .action
                .map_or_else(String::new, |a| a.name())
        })
        .await
    }
    #[zbus(property(emits_changed_signal = "false"), name = "topLeftModifiers")]
    async fn top_left_modifiers(&self) -> zbus::fdo::Result<i32> {
        local(&self.owner, |s| {
            s.binding(HotCorner::TopLeft).modifiers as i32
        })
        .await
    }
    #[zbus(property(emits_changed_signal = "false"), name = "topRight")]
    async fn top_right(&self) -> zbus::fdo::Result<String> {
        local(&self.owner, |s| {
            s.binding(HotCorner::TopRight)
                .action
                .map_or_else(String::new, |a| a.name())
        })
        .await
    }
    #[zbus(property(emits_changed_signal = "false"), name = "topRightModifiers")]
    async fn top_right_modifiers(&self) -> zbus::fdo::Result<i32> {
        local(&self.owner, |s| {
            s.binding(HotCorner::TopRight).modifiers as i32
        })
        .await
    }
    #[zbus(property(emits_changed_signal = "false"), name = "bottomLeft")]
    async fn bottom_left(&self) -> zbus::fdo::Result<String> {
        local(&self.owner, |s| {
            s.binding(HotCorner::BottomLeft)
                .action
                .map_or_else(String::new, |a| a.name())
        })
        .await
    }
    #[zbus(property(emits_changed_signal = "false"), name = "bottomLeftModifiers")]
    async fn bottom_left_modifiers(&self) -> zbus::fdo::Result<i32> {
        local(&self.owner, |s| {
            s.binding(HotCorner::BottomLeft).modifiers as i32
        })
        .await
    }
    #[zbus(property(emits_changed_signal = "false"), name = "bottomRight")]
    async fn bottom_right(&self) -> zbus::fdo::Result<String> {
        local(&self.owner, |s| {
            s.binding(HotCorner::BottomRight)
                .action
                .map_or_else(String::new, |a| a.name())
        })
        .await
    }
    #[zbus(
        property(emits_changed_signal = "false"),
        name = "bottomRightModifiers"
    )]
    async fn bottom_right_modifiers(&self) -> zbus::fdo::Result<i32> {
        local(&self.owner, |s| {
            s.binding(HotCorner::BottomRight).modifiers as i32
        })
        .await
    }
    #[zbus(name = "setCorner")]
    async fn set_corner(
        &self,
        corner: String,
        action: String,
        modifiers: i32,
    ) -> zbus::fdo::Result<()> {
        local(&self.owner, move |s| {
            s.set_corner(&corner, &action, modifiers)
        })
        .await
    }
    #[zbus(name = "heldModifiers")]
    async fn held_modifiers(&self) -> zbus::fdo::Result<i32> {
        local(&self.owner, |s| s.held_modifiers()).await
    }
    #[zbus(signal, name = "changed")]
    async fn changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}
