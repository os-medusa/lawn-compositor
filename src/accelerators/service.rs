// Copyright 2022 The Chromium Authors
// Use of this source code is governed by a BSD-style license in LICENSE.chromium.
// Cutefish accelerator_service.{h,cpp}, Chromium revision 8abbac30b9cf2fe976422c58c000c94685648b65.
#![allow(
    non_snake_case,
    reason = "zbus uses original argument identifiers in Shortcuts1 introspection"
)]
use super::{
    accelerator::*,
    actions::Action,
    configuration::{ConfigResult, ConfigResult::*},
    controller::AcceleratorController,
};
use crate::{
    compositor::fence_watch::SurfaceDispatcher,
    input::{
        dbus_export::{DBusExport, local, warn},
        seat::Seat,
        types::ShortcutConvention,
        xkb_tracker::keysym_to_lower,
    },
    ipc::local_dispatch::LocalProxy,
};
use lawn_toolkit::base::{
    dbus::{Connection, NameWatch},
    event_loop::EventLoop,
    json::Value as J,
    signal::{Signal, Subscription},
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
use xkbcommon::xkb::keysyms::*;
use zbus::object_server::SignalEmitter;
const SERVICE: &str = "org.cutefish.Shortcuts1";
const PATH: &str = "/org/cutefish/Shortcuts1";
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Status {
    #[default]
    Standby,
    Conflict,
    NonMeta,
}
fn s(n: &str) -> J {
    J::String(n.into())
}
fn obj<const N: usize>(entries: [(&str, J); N]) -> J {
    J::Object(entries.into_iter().map(|(k, v)| (k.into(), v)).collect())
}
fn result(r: ConfigResult) -> String {
    obj([("result", s(r.as_str()))]).serialize(true)
}
pub struct AcceleratorService {
    c: Rc<AcceleratorController>,
    seat: Weak<Seat>,
    dispatcher: SurfaceDispatcher,
    pending: Cell<Option<(Accelerator, u32)>>,
    status: Cell<Status>,
    owner: RefCell<String>,
    watch: RefCell<Option<NameWatch>>,
    transport: RefCell<Option<(Connection, LocalProxy<Self>)>>,
    export: RefCell<Option<DBusExport<Wire, Self>>>,
    _updated: Subscription,
    pub accelerators_changed: Signal<()>,
}
impl AcceleratorService {
    pub fn new(
        c: Rc<AcceleratorController>,
        seat: Option<&Rc<Seat>>,
        dispatcher: SurfaceDispatcher,
    ) -> Rc<Self> {
        Rc::new_cyclic(|w: &Weak<Self>| {
            let weak = w.clone();
            let updated = c
                .configuration
                .borrow()
                .accelerators_updated
                .connect(move |_| {
                    if let Some(s) = weak.upgrade() {
                        s.accelerators_changed.emit(());
                        if let Some(e) = &*s.export.borrow() {
                            e.emit_signal("acceleratorsChanged")
                        }
                    }
                });
            Self {
                c,
                seat: seat.map_or_else(Weak::new, Rc::downgrade),
                dispatcher,
                pending: Default::default(),
                status: Default::default(),
                owner: Default::default(),
                watch: Default::default(),
                transport: Default::default(),
                export: Default::default(),
                _updated: updated,
                accelerators_changed: Default::default(),
            }
        })
    }
    pub fn shortcut_convention(&self) -> String {
        if self.c.configuration.borrow().convention() == ShortcutConvention::Command {
            "command"
        } else {
            "pc"
        }
        .into()
    }
    fn json(&self, a: Accelerator, id: u32) -> J {
        obj([
            ("keyName", s(&keysym_name(a.keysym))),
            (
                "keyState",
                s(if a.key_state == KeyState::Pressed {
                    "pressed"
                } else {
                    "released"
                }),
            ),
            ("keyText", s(&keysym_text(a.keysym))),
            ("keysym", J::Number(a.keysym as f64)),
            ("modifiers", J::Number(a.modifiers() as f64)),
            (
                "type",
                s(
                    if self
                        .c
                        .configuration
                        .borrow()
                        .id_for_default(a)
                        .is_some_and(|act| act.id() == id)
                    {
                        "default"
                    } else {
                        "user"
                    },
                ),
            ),
        ])
    }
    pub fn accelerators(&self) -> String {
        let c = self.c.configuration.borrow();
        let mut actions = vec![];
        for (&id, keys) in c.accelerator_mapping() {
            let Some(a) = Action::from_id(id) else {
                continue;
            };
            let custom = c.custom_commands().get(&id);
            if matches!(a, Action::Custom(_)) && custom.is_none() {
                continue;
            }
            let mut entry = obj([
                (
                    "accelerators",
                    J::Array(keys.iter().map(|&k| self.json(k, id)).collect()),
                ),
                (
                    "defaults",
                    J::Array(
                        c.default_accelerators(id)
                            .iter()
                            .map(|&k| self.json(k, id))
                            .collect(),
                    ),
                ),
                ("name", s(&a.name())),
            ]);
            if let Some(custom) = custom {
                entry.insert(
                    "custom".into(),
                    obj([("command", s(&custom.command)), ("name", s(&custom.name))]),
                );
            }
            actions.push(entry)
        }
        obj([("actions", J::Array(actions))]).serialize(true)
    }
    #[allow(non_upper_case_globals)]
    fn resolve(&self, code: u32, sym: u32, mods: u32) -> Accelerator {
        let seat = self.seat.upgrade();
        let x = seat.as_ref().map(|s| s.xkb_tracker());
        let v = x
            .as_ref()
            .filter(|_| code != 0)
            .map_or(0, |k| k.base_keysym(code));
        let key = if v == 0 { keysym_to_lower(sym) } else { v };
        let m = mods & (SHIFT | CONTROL | META | ALT);
        self.c.resolve(
            Accelerator::at(
                key,
                code,
                m,
                if matches!(key, KEY_Super_L | KEY_Super_R) && m == 0 {
                    KeyState::Released
                } else {
                    KeyState::Pressed
                },
            ),
            x.as_deref(),
        )
    }
    fn id(&self, name: &str) -> Option<u32> {
        Action::from_name(name)
            .map(Action::id)
            .filter(|i| self.c.configuration.borrow().is_valid(*i))
    }
    #[allow(non_upper_case_globals)]
    fn validate(a: Accelerator) -> Option<ConfigResult> {
        if a.key_state == KeyState::Released {
            return None;
        }
        let m = a.modifiers() & (SHIFT | CONTROL | META | ALT);
        if m == 0 && !is_function_keysym(a.keysym) {
            Some(MissingModifier)
        } else if matches!(
            a.keysym,
            KEY_XF86PowerOff | KEY_XF86Sleep | KEY_Caps_Lock | KEY_Scroll_Lock | KEY_Num_Lock
        ) {
            Some(ReservedKeyNotAllowed)
        } else if a.keysym == 0 || is_modifier_keysym(a.keysym) {
            Some(KeyNotAllowed)
        } else if m == SHIFT {
            Some(ShiftOnlyNotAllowed)
        } else {
            None
        }
    }
    fn source_validate(&self, a: Accelerator, id: u32) -> Option<ConfigResult> {
        if self
            .c
            .configuration
            .borrow()
            .default_accelerators(id)
            .contains(&a)
        {
            None
        } else {
            Self::validate(a)
        }
    }
    fn confirm(&self, a: Accelerator, id: u32) -> Option<String> {
        let c = self.c.configuration.borrow();
        if let Some(conflict) = c.find(a) {
            let r = if conflict.id() == id {
                self.pending.set(None);
                Some(Conflict)
            } else if self.pending.get() != Some((a, id)) {
                self.pending.set(Some((a, id)));
                self.status.set(Status::Conflict);
                Some(ConflictCanOverride)
            } else {
                if self.status.get() == Status::Conflict {
                    self.status.set(Status::Standby)
                }
                None
            };
            if let Some(r) = r {
                return Some(
                    obj([
                        ("conflictAction", s(&conflict.name())),
                        ("result", s(r.as_str())),
                    ])
                    .serialize(true),
                );
            }
        }
        let mut status = Status::Standby;
        if !c.default_accelerators(id).contains(&a) {
            if matches!(Action::from_id(id), Some(Action::Custom(_))) {
                self.pending.set(None)
            } else {
                if self.status.get() != Status::NonMeta {
                    self.pending.set(None)
                }
                let m = a.modifiers();
                let clear = if c.convention() == ShortcutConvention::Command {
                    m & META != 0 && m & CONTROL != 0
                } else {
                    m & META != 0
                };
                if !clear
                    && !is_function_keysym(a.keysym)
                    && a.key_state == KeyState::Pressed
                    && self.pending.get() != Some((a, id))
                {
                    self.pending.set(Some((a, id)));
                    status = Status::NonMeta;
                }
            }
        }
        self.status.set(status);
        if status != Status::Standby {
            Some(result(NonMetaAcceleratorWarning))
        } else {
            self.pending.set(None);
            None
        }
    }
    pub fn add(&self, name: &str, code: u32, sym: u32, mods: u32) -> String {
        let Some(id) = self.id(name) else {
            return result(NotFound);
        };
        let a = self.resolve(code, sym, mods);
        if let Some(err) = self.source_validate(a, id) {
            self.pending.set(None);
            return result(err);
        }
        if self
            .c
            .configuration
            .borrow()
            .accelerators_for_action(id)
            .is_some_and(|v| v.len() >= 5)
        {
            return result(MaximumAcceleratorsReached);
        }
        if let Some(err) = self.confirm(a, id) {
            return err;
        }
        result(self.c.configuration.borrow_mut().add(id, a))
    }
    fn existing(&self, sym: u32, mods: u32) -> Accelerator {
        let mut a = self.resolve(0, sym, mods);
        if self.c.action(a).is_none() {
            a.key_state = KeyState::Released;
            if self.c.action(a).is_none() {
                a.key_state = KeyState::Pressed
            }
        }
        a
    }
    pub fn remove(&self, name: &str, sym: u32, mods: u32) -> String {
        let Some(id) = self.id(name) else {
            return result(NotFound);
        };
        let a = self.existing(sym, mods);
        result(self.c.configuration.borrow_mut().remove(id, a))
    }
    pub fn replace(
        &self,
        name: &str,
        old_sym: u32,
        old_mods: u32,
        code: u32,
        sym: u32,
        mods: u32,
    ) -> String {
        let Some(id) = self.id(name) else {
            return result(NotFound);
        };
        let old = self.existing(old_sym, old_mods);
        let a = self.resolve(code, sym, mods);
        if let Some(err) = self.source_validate(a, id) {
            return result(err);
        }
        if self.c.action(old).map(Action::id) != Some(id) {
            return result(NotFound);
        }
        if let Some(err) = self.confirm(a, id) {
            return err;
        }
        result(self.c.configuration.borrow_mut().replace(id, old, a))
    }
    pub fn restore_default(&self, name: &str) -> String {
        self.id(name).map_or_else(
            || result(NotFound),
            |id| result(self.c.configuration.borrow_mut().restore_default(id)),
        )
    }
    pub fn restore_all_defaults(&self) -> String {
        result(self.c.configuration.borrow_mut().restore_all())
    }
    pub fn custom(&self, a: &str, name: &str, cmd: &str) -> String {
        let mut id = None;
        if !a.is_empty() {
            let Some(v @ Action::Custom(_)) = Action::from_name(a) else {
                return result(NotFound);
            };
            id = Some(v.id());
        }
        if cmd.trim_matches([' ', '\t', '\n']).is_empty() {
            return obj([("result", s("invalid-command"))]).serialize(true);
        }
        let id = self.c.configuration.borrow_mut().set_custom_command(
            id,
            if name.is_empty() { cmd } else { name },
            cmd,
        );
        let Some(act) = id.and_then(Action::from_id) else {
            return obj([("result", s("no-free-slot"))]).serialize(true);
        };
        obj([("action", s(&act.name())), ("result", s("success"))]).serialize(true)
    }
    pub fn remove_custom(&self, name: &str) -> String {
        if let Some(a @ Action::Custom(_)) = Action::from_name(name)
            && self
                .c
                .configuration
                .borrow_mut()
                .remove_custom_command(a.id())
        {
            result(Success)
        } else {
            result(NotFound)
        }
    }
    pub fn describe(&self, code: u32, sym: u32) -> String {
        let a = self.resolve(code, sym, 0);
        obj([
            ("keyName", s(&keysym_name(a.keysym))),
            ("keyText", s(&keysym_text(a.keysym))),
            ("keysym", J::Number(a.keysym as f64)),
            ("modifierKey", J::Bool(is_modifier_keysym(a.keysym))),
        ])
        .serialize(true)
    }
    pub fn has_custom_accelerators(&self) -> bool {
        self.c.configuration.borrow().has_custom_accelerators()
    }
    pub fn perform(&self, name: &str) -> bool {
        Action::from_name(name).is_some_and(|a| {
            self.dispatcher
                .mutate(|t| self.c.perform_without_key(t, a))
                .unwrap_or(false)
        })
    }
    pub fn prevent(&self, on: bool, caller: &str) {
        self.pending.set(None);
        self.status.set(Status::Standby);
        self.c.set_prevent_processing(on);
        let owner = if on { caller } else { "" };
        if *self.owner.borrow() == owner {
            return;
        }
        self.watch.take();
        self.owner.replace(owner.into());
        if owner.is_empty() {
            return;
        }
        let Some((bus, proxy)) = self.transport.borrow().clone() else {
            return;
        };
        let watched = owner.to_string();
        let watch = async_io::block_on(bus.watch_name(owner, move |current| {
            if current.is_empty() {
                let name = watched.clone();
                proxy.post(move |s| s.owner_disappeared(&name));
            }
        }))
        .ok();
        self.watch.replace(watch);
    }
    pub fn owner_disappeared(&self, owner: &str) {
        if *self.owner.borrow() == owner {
            self.prevent(false, "")
        }
    }
    pub fn register_service(self: &Rc<Self>, ev: &Rc<EventLoop>) -> bool {
        if self.export.borrow().is_some() {
            return true;
        }
        let Ok(bus) = Connection::session() else {
            warn("Cannot export the shortcuts service: no session bus");
            return false;
        };
        self.register_with_bus(ev, bus)
    }
    pub fn register_with_bus(self: &Rc<Self>, ev: &Rc<EventLoop>, bus: Connection) -> bool {
        if self.export.borrow().is_some() {
            return true;
        }
        let connection = bus.clone();
        let Some(e) = DBusExport::publish(
            self,
            ev,
            bus,
            SERVICE,
            PATH,
            "the shortcuts service",
            |owner| {
                self.transport.replace(Some((connection, owner.clone())));
                Wire { owner }
            },
        ) else {
            self.transport.take();
            return false;
        };
        self.export.replace(Some(e));
        true
    }
}
struct Wire {
    owner: LocalProxy<AcceleratorService>,
}
#[zbus::interface(name = "org.cutefish.Shortcuts1")]
impl Wire {
    #[zbus(property(emits_changed_signal = "false"), name = "shortcutConvention")]
    async fn convention(&self) -> zbus::fdo::Result<String> {
        local(&self.owner, |s| s.shortcut_convention()).await
    }
    #[zbus(name = "preventProcessingAccelerators")]
    async fn prevent(
        &self,
        prevent: bool,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> zbus::fdo::Result<()> {
        let owner = header.sender().map_or("", |n| n.as_str()).to_string();
        local(&self.owner, move |s| s.prevent(prevent, &owner)).await
    }
    #[zbus(signal, name = "acceleratorsChanged")]
    async fn changed(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
    #[allow(non_snake_case)]
    #[zbus(name = "accelerators")]
    async fn accelerators(&self) -> zbus::fdo::Result<String> {
        local(&self.owner, move |s| s.accelerators()).await
    }
    #[allow(non_snake_case)]
    #[zbus(name = "addAccelerator", out_args("result"))]
    async fn add(
        &self,
        action: String,
        keycode: u32,
        keysym: u32,
        modifiers: u32,
    ) -> zbus::fdo::Result<String> {
        local(&self.owner, move |s| {
            s.add(&action, keycode, keysym, modifiers)
        })
        .await
    }
    #[allow(non_snake_case)]
    #[zbus(name = "removeAccelerator", out_args("result"))]
    async fn remove(
        &self,
        action: String,
        keysym: u32,
        modifiers: u32,
    ) -> zbus::fdo::Result<String> {
        local(&self.owner, move |s| s.remove(&action, keysym, modifiers)).await
    }
    #[allow(non_snake_case)]
    #[zbus(name = "replaceAccelerator", out_args("result"))]
    async fn replace(
        &self,
        action: String,
        oldKeysym: u32,
        oldModifiers: u32,
        keycode: u32,
        keysym: u32,
        modifiers: u32,
    ) -> zbus::fdo::Result<String> {
        local(&self.owner, move |s| {
            s.replace(&action, oldKeysym, oldModifiers, keycode, keysym, modifiers)
        })
        .await
    }
    #[allow(non_snake_case)]
    #[zbus(name = "restoreDefault", out_args("result"))]
    async fn restore_default(&self, action: String) -> zbus::fdo::Result<String> {
        local(&self.owner, move |s| s.restore_default(&action)).await
    }
    #[allow(non_snake_case)]
    #[zbus(name = "restoreAllDefaults")]
    async fn restore_all_defaults(&self) -> zbus::fdo::Result<String> {
        local(&self.owner, move |s| s.restore_all_defaults()).await
    }
    #[allow(non_snake_case)]
    #[zbus(name = "setCustomCommand", out_args("result"))]
    async fn custom(
        &self,
        action: String,
        name: String,
        command: String,
    ) -> zbus::fdo::Result<String> {
        local(&self.owner, move |s| s.custom(&action, &name, &command)).await
    }
    #[allow(non_snake_case)]
    #[zbus(name = "removeCustomCommand", out_args("result"))]
    async fn remove_custom(&self, action: String) -> zbus::fdo::Result<String> {
        local(&self.owner, move |s| s.remove_custom(&action)).await
    }
    #[allow(non_snake_case)]
    #[zbus(name = "describeKey", out_args("result"))]
    async fn describe(&self, keycode: u32, keysym: u32) -> zbus::fdo::Result<String> {
        local(&self.owner, move |s| s.describe(keycode, keysym)).await
    }
    #[allow(non_snake_case)]
    #[zbus(name = "hasCustomAccelerators")]
    async fn has_custom_accelerators(&self) -> zbus::fdo::Result<bool> {
        local(&self.owner, move |s| s.has_custom_accelerators()).await
    }
    #[allow(non_snake_case)]
    #[zbus(name = "performAction", out_args("result"))]
    async fn perform(&self, action: String) -> zbus::fdo::Result<bool> {
        local(&self.owner, move |s| s.perform(&action)).await
    }
}
