// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Ported and extended from tests/accelerator_test.cpp.
use lawn_compositor::accelerators::{accelerator::*, actions::*, history::*, manager::*, table::*};
use std::{cell::Cell, rc::Rc};
use xkbcommon::xkb::keysyms::*;
#[test]
fn identity_and_names() {
    let a = Accelerator::at(KEY_q, 16, CONTROL | SHIFT, KeyState::Pressed);
    let b = Accelerator::new(KEY_q, CONTROL | SHIFT);
    assert_eq!(a, b);
    assert_eq!(a.source_hash(), b.source_hash());
    assert_ne!(
        a,
        Accelerator::at(KEY_q, 0, CONTROL | SHIFT, KeyState::Released)
    );
    assert_eq!(a.shortcut_text(), "Ctrl+Shift+Q");
    assert_eq!(Accelerator::new(KEY_Up, META).shortcut_text(), "Meta+Up");
    assert_eq!(keysym_name(KEY_Up), "Up");
    assert_eq!(
        keysym_from_name("XF86AudioRaiseVolume"),
        KEY_XF86AudioRaiseVolume
    );
    assert_eq!(keysym_text(KEY_Tab), "");
    assert_eq!(keysym_text(KEY_bracketleft), "[");
    assert_eq!(keysym_text(KEY_eacute), "É");
    assert_eq!(keysym_text(KEY_ssharp), "SS");
}
#[test]
fn positional_punctuation() {
    let mut m = AcceleratorMap::default();
    m.insert_new(Accelerator::new(KEY_bracketright, ALT), 1);
    m.insert_new(Accelerator::new(KEY_semicolon, ALT), 2);
    let german = Accelerator::at(KEY_plus, 27, ALT, KeyState::Pressed);
    assert!(m.find(german).is_none());
    m.positional = true;
    assert_eq!(m.find(german), Some(&1));
    assert!(
        m.find(Accelerator::at(KEY_m, 39, ALT, KeyState::Pressed))
            .is_none()
    );
    assert_eq!(positional_us_keysym(30, KEY_a), 0);
}
#[test]
fn erase_remapped_key_only() {
    let mut m = AcceleratorMap::default();
    m.insert_new(Accelerator::new(KEY_bracketright, ALT), 1);
    m.insert_new(Accelerator::new(KEY_plus, ALT), 2);
    m.positional = true;
    let german = Accelerator::at(KEY_plus, 27, ALT, KeyState::Pressed);
    assert!(m.erase(german));
    assert!(m.find(german).is_none());
    assert_eq!(m.find(Accelerator::new(KEY_plus, ALT)), Some(&2));
}
struct Count(bool, Rc<Cell<i32>>);
impl AcceleratorTarget for Count {
    fn can_handle_accelerators(&self) -> bool {
        true
    }
    fn accelerator_pressed(&self, _: Accelerator) -> bool {
        self.1.set(self.1.get() + 1);
        self.0
    }
}
fn count(yes: bool) -> (Target, Rc<Cell<i32>>) {
    let c = Rc::new(Cell::new(0));
    (Rc::new(Count(yes, c.clone())), c)
}
#[test]
fn later_targets_and_priority() {
    let m = AcceleratorManager::default();
    let a = Accelerator::new(KEY_a, CONTROL);
    let (t1, c1) = count(true);
    let (t2, c2) = count(false);
    let (tp, cp) = count(true);
    m.register(&[a], false, &t1);
    m.register(&[a], false, &t2);
    assert!(m.process(a));
    assert_eq!((c1.get(), c2.get()), (1, 1));
    m.register(&[a], true, &tp);
    assert!(m.has_priority_handler(a));
    assert!(m.process(a));
    assert_eq!((cp.get(), c2.get()), (1, 1));
    m.unregister_all(&tp);
    m.unregister(a, &t2);
    m.unregister(a, &t1);
    assert!(!m.registered(a));
    assert!(!m.process(a));
}
#[test]
fn unregister_by_position() {
    let m = AcceleratorManager::default();
    m.set_positional_lookup(true);
    let us = Accelerator::new(KEY_bracketright, ALT);
    let de = Accelerator::at(KEY_plus, 27, ALT, KeyState::Pressed);
    let plus = Accelerator::new(KEY_plus, ALT);
    let (t1, _) = count(true);
    let (t2, c) = count(true);
    m.register(&[us], false, &t1);
    m.register(&[plus], false, &t2);
    assert!(m.registered(de));
    m.unregister(de, &t1);
    assert!(!m.registered(us));
    assert!(!m.process(de));
    assert!(m.registered(plus));
    assert!(m.process(plus));
    assert_eq!(c.get(), 1);
}
#[test]
fn history_avoids_repeat() {
    let mut h = AcceleratorHistory::default();
    let alt = Accelerator::new(KEY_Alt_L, ALT);
    let meta = Accelerator::new(KEY_Super_L, ALT | META);
    h.store(alt);
    h.store(meta);
    assert_eq!((h.current(), h.previous()), (meta, alt));
    h.store(Accelerator::at(KEY_Alt_L, 0, META, KeyState::Released));
    h.store(Accelerator::new(KEY_Super_L, META));
    assert_eq!(h.current().keysym, KEY_Alt_L);
    assert_eq!(h.currently_pressed_keys().len(), 1);
    h.store(Accelerator::at(KEY_z, 0, 0, KeyState::Released));
    assert!(h.currently_pressed_keys().is_empty());
}
#[test]
fn only_a_lone_meta_tap_triggers() {
    use LaunchpadState::*;
    let mut m = AcceleratorLaunchpadStateMachine::default();
    m.on_key(KEY_Super_L, true, || true);
    assert_eq!(m.state, Primed);
    m.on_key(KEY_Super_L, false, || false);
    assert_eq!(m.state, Trigger);
    assert!(m.can_handle_launchpad());
    m.on_key(KEY_Super_L, true, || true);
    m.on_key(KEY_l, true, || true);
    assert_eq!(m.state, Suppress);
    m.on_key(KEY_l, false, || true);
    assert_eq!(m.state, Suppress);
    m.on_key(KEY_Super_L, false, || false);
    assert_eq!(m.state, Start);
    m.on_key(KEY_Super_L, true, || true);
    m.on_pointer_button(true, || true);
    m.on_pointer_button(false, || true);
    m.on_key(KEY_Super_L, false, || false);
    assert!(!m.can_handle_launchpad());
}
#[test]
fn action_names_and_defaults() {
    assert_eq!(Action::from_name("custom-002"), Some(Action::Custom(2)));
    for n in ["custom-32", "custom-x", "custom-", "custom-0000"] {
        assert!(Action::from_name(n).is_none())
    }
    for a in Action::all() {
        assert_eq!(Action::from_name(&a.name()), Some(a));
        assert_eq!(Action::from_id(a.id()), Some(a));
    }
    for t in [PC, COMMAND] {
        let mut seen = std::collections::HashSet::new();
        for (k, a) in t {
            assert!(seen.insert(*k));
            assert!(BUILTINS.iter().any(|(v, _)| v == a));
        }
    }
}
#[test]
fn callback_can_unregister_and_change_layout_during_one_dispatch() {
    struct Flip(std::rc::Weak<AcceleratorManager>, Target);
    impl AcceleratorTarget for Flip {
        fn accelerator_pressed(&self, _: Accelerator) -> bool {
            let m = self.0.upgrade().unwrap();
            m.set_positional_lookup(false);
            m.unregister_all(&self.1);
            false
        }
        fn can_handle_accelerators(&self) -> bool {
            true
        }
    }
    let m = Rc::new(AcceleratorManager::default());
    let key = Accelerator::new(KEY_bracketright, ALT);
    let native = Accelerator::at(KEY_plus, 27, ALT, KeyState::Pressed);
    let (retained, yes) = count(true);
    let (removed, no) = count(false);
    let flip: Target = Rc::new(Flip(Rc::downgrade(&m), removed.clone()));
    m.register(&[key], false, &retained);
    m.register(&[key], false, &removed);
    m.register(&[key], true, &flip);
    m.set_positional_lookup(true);
    assert!(m.process(native));
    assert_eq!((yes.get(), no.get()), (1, 0));
    assert!(!m.process(native));
}
