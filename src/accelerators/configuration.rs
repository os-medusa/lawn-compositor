// Copyright 2022 The Chromium Authors
// Use of this source code is governed by a BSD-style license in LICENSE.chromium.
// Cutefish accelerator_configuration.{h,cpp}; Chromium revision 8abbac30b9cf2fe976422c58c000c94685648b65.
use super::{
    accelerator::*,
    actions::{Action, CUSTOM_COUNT},
    manager::AcceleratorMap,
    table,
};
use crate::{
    core::preferences::preferences_file,
    input::{dbus_export::warn, types::ShortcutConvention, xkb_tracker::XkbTracker},
};
use lawn_toolkit::base::{json::Value as J, settings::Settings, signal::Signal};
use std::{collections::BTreeMap, path::PathBuf};
pub type Bindings = BTreeMap<u32, Vec<Accelerator>>;
const MODS: [(u32, &str); 5] = [
    (CONTROL, "Ctrl"),
    (ALT, "Alt"),
    (SHIFT, "Shift"),
    (META, "Meta"),
    (ALT_GR, "AltGr"),
];
const COMMANDS: &str = "CustomCommands";
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigResult {
    Success,
    Conflict,
    ConflictCanOverride,
    NotFound,
    KeyNotAllowed,
    MissingModifier,
    ShiftOnlyNotAllowed,
    MaximumAcceleratorsReached,
    RestoreSuccessWithConflicts,
    NonMetaAcceleratorWarning,
    ReservedKeyNotAllowed,
}
impl ConfigResult {
    pub fn as_str(self) -> &'static str {
        use ConfigResult::*;
        match self {
            Success => "success",
            Conflict => "conflict",
            ConflictCanOverride => "conflict-can-override",
            NotFound => "not-found",
            KeyNotAllowed => "key-not-allowed",
            MissingModifier => "missing-modifier",
            ShiftOnlyNotAllowed => "shift-only-not-allowed",
            MaximumAcceleratorsReached => "maximum-accelerators-reached",
            RestoreSuccessWithConflicts => "restore-success-with-conflicts",
            NonMetaAcceleratorWarning => "non-meta-accelerator-warning",
            ReservedKeyNotAllowed => "reserved-key-not-allowed",
        }
    }
}
use ConfigResult::{NotFound, RestoreSuccessWithConflicts, Success};
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomCommand {
    pub name: String,
    pub command: String,
}
fn js(v: &str) -> J {
    J::String(v.into())
}
fn sorted(v: J) -> J {
    match v {
        J::Object(o) => J::Object(
            o.into_iter()
                .map(|(k, v)| (k, sorted(v)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        J::Array(a) => J::Array(a.into_iter().map(sorted).collect()),
        other => other,
    }
}
fn entry(key: Accelerator, add: bool) -> J {
    J::Object(vec![
        ("action".into(), js(if add { "add" } else { "remove" })),
        ("key".into(), js(&keysym_name(key.keysym))),
        (
            "modifiers".into(),
            J::Array(
                MODS.iter()
                    .filter(|(f, _)| key.modifiers() & f != 0)
                    .map(|(_, n)| js(n))
                    .collect(),
            ),
        ),
        (
            "state".into(),
            js(if key.key_state == KeyState::Pressed {
                "pressed"
            } else {
                "released"
            }),
        ),
    ])
}
fn modification(v: &J) -> Option<(Accelerator, bool)> {
    let sym = keysym_from_name(v["key"].as_str(""));
    let add = match v["action"].as_str("") {
        "add" => true,
        "remove" => false,
        _ => return None,
    };
    if sym == 0 {
        return None;
    }
    let mut mods = 0;
    for n in v["modifiers"].to_array() {
        for (f, name) in MODS {
            if n.as_str("") == name {
                mods |= f
            }
        }
    }
    Some((
        Accelerator::at(
            sym,
            0,
            mods,
            if v["state"].as_str("") == "released" {
                KeyState::Released
            } else {
                KeyState::Pressed
            },
        ),
        add,
    ))
}
fn reverse(mut a: Accelerator) -> Accelerator {
    a.key_state = if a.key_state == KeyState::Pressed {
        KeyState::Released
    } else {
        KeyState::Pressed
    };
    a
}
fn lookup(entries: &[(Accelerator, Action)], ids: &mut Bindings, map: &mut AcceleratorMap<Action>) {
    for &(a, act) in entries {
        if !map.insert_new(a, act) {
            warn(format!(
                "Duplicate default accelerator {}",
                a.shortcut_text()
            ));
            continue;
        }
        ids.entry(act.id()).or_default().push(a)
    }
}
pub struct AcceleratorConfiguration {
    settings: Settings,
    convention: ShortcutConvention,
    overrides: BTreeMap<String, Vec<J>>,
    custom: BTreeMap<u32, CustomCommand>,
    keys: Vec<Accelerator>,
    current: Bindings,
    map: AcceleratorMap<Action>,
    defaults: Bindings,
    default_map: AcceleratorMap<Action>,
    pub accelerators_updated: Signal<()>,
}
impl AcceleratorConfiguration {
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            settings: Settings::new(path.unwrap_or_else(|| preferences_file("compositor"))),
            convention: ShortcutConvention::Pc,
            overrides: Default::default(),
            custom: Default::default(),
            keys: vec![],
            current: Default::default(),
            map: Default::default(),
            defaults: Default::default(),
            default_map: Default::default(),
            accelerators_updated: Default::default(),
        }
    }
    fn group(&self) -> &'static str {
        if self.convention == ShortcutConvention::Command {
            "CommandShortcuts"
        } else {
            "Shortcuts"
        }
    }
    pub fn initialize(&mut self) {
        self.load_overrides();
        self.load_commands();
        self.initialize_table(if self.convention == ShortcutConvention::Command {
            table::COMMAND
        } else {
            table::PC
        });
        self.apply_overrides();
    }
    pub fn initialize_table(&mut self, entries: &[(Accelerator, Action)]) {
        self.keys.clear();
        self.current.clear();
        self.map.clear();
        self.defaults.clear();
        self.default_map.clear();
        lookup(entries, &mut self.defaults, &mut self.default_map);
        for a in Action::all() {
            self.defaults.entry(a.id()).or_default();
            self.current.entry(a.id()).or_default();
        }
        lookup(entries, &mut self.current, &mut self.map);
        self.update();
    }
    pub fn set_convention(&mut self, c: ShortcutConvention) {
        if self.convention != c {
            self.convention = c;
            self.initialize()
        }
    }
    pub fn convention(&self) -> ShortcutConvention {
        self.convention
    }
    pub fn all_accelerators(&self) -> &[Accelerator] {
        &self.keys
    }
    pub fn accelerator_mapping(&self) -> &Bindings {
        &self.current
    }
    pub fn accelerators_for_action(&self, id: u32) -> Option<&[Accelerator]> {
        self.current.get(&id).map(Vec::as_slice)
    }
    pub fn find(&self, a: Accelerator) -> Option<Action> {
        self.map.find(a).copied()
    }
    pub fn resolve_shortcut(&self, key: Accelerator, xkb: Option<&XkbTracker>) -> Accelerator {
        let primary = self.map.remap(key);
        let Some(xkb) = xkb.filter(|_| key.evdev_code != 0) else {
            return primary;
        };
        let sym = xkb.shortcut_keysym(key.evdev_code, key.keysym);
        if sym == key.keysym {
            return primary;
        }
        let native = key.stripped();
        if self.find(native).is_some() {
            return native;
        }
        if primary != native && self.find(primary).is_some() {
            return primary;
        }
        Accelerator::at(sym, 0, key.modifiers(), key.key_state)
    }
    pub fn id_for_default(&self, a: Accelerator) -> Option<Action> {
        self.default_map.find(a).copied()
    }
    pub fn default_accelerators(&self, id: u32) -> &[Accelerator] {
        self.defaults.get(&id).map_or(&[], Vec::as_slice)
    }
    pub fn is_valid(&self, id: u32) -> bool {
        self.current.contains_key(&id) && self.defaults.contains_key(&id)
    }
    pub fn has_custom_accelerators(&self) -> bool {
        self.overrides.iter().any(|(n, list)| {
            !list.is_empty() && !matches!(Action::from_name(n), Some(Action::Custom(_)))
        })
    }
    pub fn custom_commands(&self) -> &BTreeMap<u32, CustomCommand> {
        &self.custom
    }
    pub fn set_custom_command(
        &mut self,
        id: Option<u32>,
        name: &str,
        command: &str,
    ) -> Option<u32> {
        let id = match id {
            Some(i) if matches!(Action::from_id(i), Some(Action::Custom(_))) => i,
            Some(_) => return None,
            None => (0..CUSTOM_COUNT)
                .map(|i| Action::Custom(i).id())
                .find(|i| {
                    !self.custom.contains_key(i) && self.current.get(i).is_none_or(Vec::is_empty)
                })?,
        };
        let action = Action::from_id(id)?;
        self.custom.insert(
            id,
            CustomCommand {
                name: name.into(),
                command: command.into(),
            },
        );
        let v = J::Object(vec![
            ("command".into(), js(command)),
            ("name".into(), js(name)),
        ]);
        self.settings
            .set_value(&format!("{COMMANDS}/{}", action.name()), &v.serialize(true));
        if self.settings.sync().is_err() {
            warn("Cannot persist custom shortcuts")
        }
        self.accelerators_updated.emit(());
        Some(id)
    }
    pub fn remove_custom_command(&mut self, id: u32) -> bool {
        let Some(a @ Action::Custom(_)) = Action::from_id(id) else {
            return false;
        };
        self.custom.remove(&id);
        self.settings.remove(&format!("{COMMANDS}/{}", a.name()));
        let other = if self.convention == ShortcutConvention::Command {
            "Shortcuts"
        } else {
            "CommandShortcuts"
        };
        self.settings.remove(&format!("{other}/{}", a.name()));
        self.restore_default(id);
        true
    }
    pub fn set_positional_lookup(&mut self, b: bool) {
        self.map.positional = b;
        self.default_map.positional = b
    }
    pub fn uses_positional_lookup(&self) -> bool {
        self.map.positional
    }
    pub fn add(&mut self, id: u32, a: Accelerator) -> ConfigResult {
        let r = self.do_add(id, a, true);
        if r == Success {
            self.update()
        }
        r
    }
    pub fn remove(&mut self, id: u32, a: Accelerator) -> ConfigResult {
        let r = self.do_remove(id, a, true);
        if r == Success {
            self.restore_owner(self.map.remap(a));
            self.update()
        }
        r
    }
    pub fn replace(&mut self, id: u32, old: Accelerator, new: Accelerator) -> ConfigResult {
        if self.find(old).map(Action::id) != Some(id) {
            return NotFound;
        }
        let r = self.do_remove(id, old, true);
        if r != Success {
            return r;
        }
        self.restore_owner(old);
        let r = self.do_add(id, new, true);
        if r == Success {
            self.update()
        }
        r
    }
    pub fn restore_default(&mut self, id: u32) -> ConfigResult {
        let Some(v) = self.current.get(&id).cloned() else {
            return NotFound;
        };
        for &a in &v {
            if self.find(a).map(Action::id) != Some(id) {
                return NotFound;
            }
            self.map.erase(a);
        }
        self.current.get_mut(&id).unwrap().clear();
        let act = Action::from_id(id).unwrap();
        self.overrides.remove(&act.name());
        for a in v {
            if self.id_for_default(a) != Some(act) {
                self.restore_owner(a)
            }
        }
        let mut r = Success;
        for &a in &self.defaults[&id] {
            if self.map.find(a).is_none() {
                self.current.get_mut(&id).unwrap().push(a);
                self.map.insert_new(a, act);
            } else {
                r = RestoreSuccessWithConflicts
            }
        }
        self.update();
        r
    }
    pub fn restore_all(&mut self) -> ConfigResult {
        self.overrides
            .retain(|n, _| matches!(Action::from_name(n), Some(Action::Custom(_))));
        self.keys.clear();
        self.current = self.defaults.clone();
        self.map = self.default_map.clone();
        for (n, list) in self.overrides.clone() {
            let id = Action::from_name(&n).unwrap().id();
            for v in list {
                if let Some((a, true)) = modification(&v) {
                    self.do_add(id, a, false);
                }
            }
        }
        self.update();
        Success
    }
    fn do_add(&mut self, id: u32, a: Accelerator, save: bool) -> ConfigResult {
        if !self.current.contains_key(&id) {
            return NotFound;
        }
        if let Some(conflict) = self.find(a) {
            let save_remove = self.id_for_default(a) != Some(conflict);
            let r = self.do_remove(conflict.id(), a, save_remove);
            if r != Success {
                return r;
            }
        }
        self.current.get_mut(&id).unwrap().push(a);
        self.map.insert_new(a, Action::from_id(id).unwrap());
        if save {
            self.change_override(id, a, true)
        }
        Success
    }
    fn do_remove(&mut self, id: u32, a: Accelerator, save: bool) -> ConfigResult {
        if self.find(a).map(Action::id) != Some(id) || !self.current.contains_key(&id) {
            return NotFound;
        }
        let stored = self.map.remap(a);
        let v = self.current.get_mut(&id).unwrap();
        v.retain(|k| *k != stored);
        self.map.erase(stored);
        let other = reverse(stored);
        if self.map.find(other).copied().map(Action::id) == Some(id) {
            v.retain(|k| *k != other);
            self.map.erase(other);
        }
        if save {
            self.change_override(id, stored, false)
        }
        Success
    }
    fn restore_owner(&mut self, a: Accelerator) {
        let Some(owner) = self.id_for_default(a) else {
            return;
        };
        let id = owner.id();
        let n = owner.name();
        if !self.current.contains_key(&id) {
            return;
        }
        for &candidate in self.defaults.get(&id).into_iter().flatten() {
            if candidate != a && candidate != reverse(a) {
                continue;
            }
            if self.map.find(candidate).is_some()
                || self.overrides.get(&n).is_some_and(|l| {
                    l.iter()
                        .any(|v| modification(v) == Some((candidate, false)))
                })
            {
                continue;
            }
            self.current.get_mut(&id).unwrap().push(candidate);
            self.map.insert_new(candidate, owner);
        }
    }
    fn change_override(&mut self, id: u32, a: Accelerator, add: bool) {
        let name = Action::from_id(id).unwrap().name();
        let v = self.overrides.entry(name.clone()).or_default();
        if let Some(i) = v
            .iter()
            .position(|v| modification(v).is_some_and(|(b, _)| b == a))
        {
            v.remove(i);
            if v.is_empty() {
                self.overrides.remove(&name);
            }
            return;
        }
        v.push(entry(a, add))
    }
    fn update(&mut self) {
        self.keys = self.map.iter().map(|(k, _)| *k).collect();
        let g = self.group();
        self.settings.remove(g);
        for (n, v) in &self.overrides {
            self.settings.set_value(
                &format!("{g}/{n}"),
                &sorted(J::Array(v.clone())).serialize(true),
            );
        }
        if self.settings.sync().is_err() {
            warn("Cannot persist shortcut overrides")
        }
        self.accelerators_updated.emit(());
    }
    fn load_overrides(&mut self) {
        self.overrides.clear();
        let _ = self.settings.sync();
        let g = self.group();
        for n in self.settings.child_keys(g) {
            if let Some(J::Array(v)) =
                J::parse(&self.settings.string_value(&format!("{g}/{n}"), ""))
            {
                self.overrides.insert(n, v);
            }
        }
    }
    fn load_commands(&mut self) {
        self.custom.clear();
        for n in self.settings.child_keys(COMMANDS) {
            let Some(a @ Action::Custom(_)) = Action::from_name(&n) else {
                continue;
            };
            let Some(v) = J::parse(&self.settings.string_value(&format!("{COMMANDS}/{n}"), ""))
            else {
                continue;
            };
            let cmd = v["command"].as_str("");
            if !cmd.is_empty() {
                self.custom.insert(
                    a.id(),
                    CustomCommand {
                        name: v["name"].as_str("").into(),
                        command: cmd.into(),
                    },
                );
            }
        }
    }
    fn apply_overrides(&mut self) {
        let names: Vec<_> = self.overrides.keys().cloned().collect();
        for n in names {
            let Some(act) = Action::from_name(&n).filter(|a| self.is_valid(a.id())) else {
                self.overrides.remove(&n);
                continue;
            };
            let id = act.id();
            let mut i = 0;
            while let Some(v) = self.overrides.get(&n).and_then(|l| l.get(i)).cloned() {
                let Some((a, add)) = modification(&v) else {
                    self.overrides.get_mut(&n).unwrap().remove(i);
                    continue;
                };
                if add {
                    self.do_add(id, a, false);
                } else if let Some(owner) = self.find(a) {
                    if owner.id() == id {
                        self.do_remove(id, a, false);
                    }
                } else {
                    self.overrides.get_mut(&n).unwrap().remove(i);
                    continue;
                }
                i += 1
            }
            if self.overrides.get(&n).is_some_and(Vec::is_empty) {
                self.overrides.remove(&n);
            }
        }
        if !self
            .current
            .iter()
            .all(|(id, v)| v.iter().all(|&k| self.find(k).map(Action::id) == Some(*id)))
            || !self
                .map
                .iter()
                .all(|(k, a)| self.current.get(&a.id()).is_some_and(|v| v.contains(k)))
        {
            self.restore_all();
            return;
        }
        self.update();
    }
}
