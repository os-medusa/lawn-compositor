// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// tests/accelerator_test.cpp: all six configuration tests.
use lawn_compositor::{
    accelerators::{
        accelerator::*,
        actions::Action::{self, *},
        configuration::{AcceleratorConfiguration as C, ConfigResult::*},
    },
    input::types::ShortcutConvention::{Command, Pc},
};
use lawn_toolkit::base::settings::Settings;
use std::{cell::Cell, path::PathBuf, rc::Rc};
use xkbcommon::xkb::keysyms::*;
struct Temp(PathBuf);
impl Temp {
    fn new(n: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("lawn-shortcuts-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir.join("compositor.conf"))
    }
    fn create(&self) -> C {
        let mut c = C::new(Some(self.0.clone()));
        c.initialize();
        c
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let _ = std::fs::remove_dir(self.0.parent().unwrap());
    }
}
fn k(s: u32, m: u32) -> Accelerator {
    Accelerator::new(s, m)
}
#[test]
fn add_remove_replace_restore() {
    let tmp = Temp::new("modify");
    let mut c = tmp.create();
    let cnt = Rc::new(Cell::new(0));
    let track = cnt.clone();
    let _s = c
        .accelerators_updated
        .connect(move |_| track.set(track.get() + 1));
    let max = ToggleMaximized.id();
    let min = WindowMinimize.id();
    let up = k(KEY_Up, META);
    let down = k(KEY_Down, META);
    let custom = k(KEY_k, META | CONTROL);
    assert_eq!(c.find(up), Some(ToggleMaximized));
    assert!(!c.has_custom_accelerators());
    assert_eq!(c.add(max, custom), Success);
    assert_eq!(c.find(custom), Some(ToggleMaximized));
    assert!(c.has_custom_accelerators());
    assert_eq!(cnt.get(), 1);
    assert_eq!(c.add(max, down), Success);
    assert_eq!(c.find(down), Some(ToggleMaximized));
    assert_eq!(c.accelerators_for_action(min).unwrap().len(), 1);
    assert_eq!(c.replace(max, custom, k(KEY_j, META | CONTROL)), Success);
    assert_eq!(c.find(custom), None);
    assert_eq!(c.replace(min, custom, up), NotFound);
    assert_eq!(c.remove(max, up), Success);
    assert_eq!(c.find(up), None);
    assert_eq!(c.remove(max, up), NotFound);
    assert_eq!(c.restore_default(min), RestoreSuccessWithConflicts);
    assert_eq!(c.restore_default(max), Success);
    assert_eq!(c.find(up), Some(ToggleMaximized));
    assert_eq!(c.find(down), Some(WindowMinimize));
    assert!(!c.has_custom_accelerators());
    assert_eq!(c.add(max, down), Success);
    assert_eq!(c.remove(max, down), Success);
    assert_eq!(c.find(down), Some(WindowMinimize));
    assert_eq!(c.remove(min, down), Success);
    assert_eq!(c.add(max, down), Success);
    assert_eq!(c.remove(max, down), Success);
    assert_eq!(c.find(down), None);
    assert_eq!(c.restore_all(), Success);
    assert_eq!(c.find(down), Some(WindowMinimize));
    assert!(!c.has_custom_accelerators());
    assert_eq!(
        c.default_accelerators(max),
        c.accelerators_for_action(max).unwrap()
    );
}
#[test]
fn removing_by_position() {
    let tmp = Temp::new("position");
    let mut c = tmp.create();
    c.set_positional_lookup(true);
    let id = WindowCycleSnapRight.id();
    let us = k(KEY_bracketright, ALT);
    let de = Accelerator::at(KEY_plus, 27, ALT, KeyState::Pressed);
    let n = c.accelerators_for_action(id).unwrap().len();
    assert!(c.find(de).is_some());
    assert_eq!(c.remove(id, de), Success);
    assert_eq!(c.find(us), None);
    assert_eq!(c.accelerators_for_action(id).unwrap().len(), n - 1);
    let again = tmp.create();
    assert!(again.find(us).is_none());
}
#[test]
fn persistence_across_instances() {
    let tmp = Temp::new("persist");
    let mut c = tmp.create();
    let lock = k(KEY_l, META);
    let custom = k(KEY_Escape, META | SHIFT);
    let down = k(KEY_Down, META);
    assert_eq!(c.remove(LockScreen.id(), lock), Success);
    assert_eq!(c.add(ToggleMaximized.id(), custom), Success);
    assert_eq!(c.add(ToggleMaximized.id(), down), Success);
    drop(c);
    let mut c = tmp.create();
    assert!(c.find(lock).is_none());
    assert_eq!(c.find(custom), Some(ToggleMaximized));
    assert_eq!(c.find(down), Some(ToggleMaximized));
    assert_eq!(
        c.accelerators_for_action(WindowMinimize.id())
            .unwrap()
            .len(),
        1
    );
    assert_eq!(c.add(LockScreen.id(), lock), Success);
    c.restore_all();
    drop(c);
    let c = tmp.create();
    assert!(!c.has_custom_accelerators());
    assert_eq!(c.find(lock), Some(LockScreen));
}
#[test]
fn separate_convention_overrides() {
    let tmp = Temp::new("conventions");
    let mut c = tmp.create();
    let pc = k(KEY_k, META | CONTROL);
    let command = k(KEY_space, META);
    assert_eq!(c.add(ToggleMaximized.id(), pc), Success);
    c.set_convention(Command);
    assert!(c.find(pc).is_none());
    assert!(!c.has_custom_accelerators());
    assert_eq!(c.add(ToggleAppList.id(), command), Success);
    c.set_convention(Pc);
    assert_eq!(c.find(pc), Some(ToggleMaximized));
    assert!(c.find(command).is_none());
    let mut again = C::new(Some(tmp.0.clone()));
    again.set_convention(Command);
    assert_eq!(again.find(command), Some(ToggleAppList));
    assert!(again.find(pc).is_none());
}
#[test]
fn malformed_overrides_removed_and_bytes_match() {
    let tmp = Temp::new("malformed");
    let mut raw = Settings::new(tmp.0.clone());
    raw.set_value("Shortcuts/no-such-action", "[]");
    raw.set_value("Shortcuts/lock-screen", "not json");
    raw.set_value("Shortcuts/toggle-maximized",r#"[{"key":"NoSuchKey","action":"add"},{"key":"Home","modifiers":["Meta"],"state":"pressed","action":"add"}]"#);
    raw.sync().unwrap();
    let c = tmp.create();
    assert!(c.find(k(KEY_Home, META)).is_some());
    assert_eq!(c.find(k(KEY_l, META)), Some(LockScreen));
    let raw = Settings::new(tmp.0.clone());
    assert_eq!(raw.child_keys("Shortcuts"), ["toggle-maximized"]);
    assert_eq!(raw.raw_value("Shortcuts/toggle-maximized"),Some(br#""[{\"action\":\"add\",\"key\":\"Home\",\"modifiers\":[\"Meta\"],\"state\":\"pressed\"}]""#.as_slice()));
}
#[test]
fn custom_commands_persist_restore_and_remove_without_execution() {
    let tmp = Temp::new("commands");
    let mut c = tmp.create();
    let a = k(KEY_space, META);
    assert!(c.custom_commands().is_empty());
    let slot = c
        .set_custom_command(None, "Launcher", "launcher --toggle")
        .unwrap();
    assert_eq!(Action::from_id(slot), Some(Custom(0)));
    assert!(c.is_valid(slot));
    assert!(c.default_accelerators(slot).is_empty());
    assert_eq!(c.add(slot, a), Success);
    assert_eq!(c.find(a), Some(Custom(0)));
    assert!(!c.has_custom_accelerators());
    c.restore_all();
    assert_eq!(c.find(a), Some(Custom(0)));
    drop(c);
    let mut c = tmp.create();
    assert_eq!(c.custom_commands()[&slot].name, "Launcher");
    assert_eq!(c.custom_commands()[&slot].command, "launcher --toggle");
    assert_eq!(c.find(a), Some(Custom(0)));
    assert_eq!(
        c.set_custom_command(Some(slot), "Search", "launcher --search"),
        Some(slot)
    );
    assert_eq!(c.custom_commands()[&slot].name, "Search");
    assert_eq!(c.find(a), Some(Custom(0)));
    assert_eq!(c.set_custom_command(Some(LockScreen.id()), "x", "y"), None);
    assert!(c.remove_custom_command(slot));
    assert!(!c.custom_commands().contains_key(&slot));
    assert!(c.find(a).is_none());
    drop(c);
    let mut c = tmp.create();
    assert!(c.custom_commands().is_empty());
    assert!(c.find(a).is_none());
    assert_eq!(c.set_custom_command(None, "Again", "true"), Some(slot));
}
