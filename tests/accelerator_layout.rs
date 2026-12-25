// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source accelerator_test.cpp physical layout-chord cases; no desktop actions invoked.
use lawn_compositor::{
    accelerators::layout_chord::{LayoutChordFilter, LayoutSwitch},
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    core::main_loop::MainLoop,
    input::{
        evdev_codes::*,
        event_sink::EventSink,
        input_manager::InputManager,
        keyboard_settings::KeyboardSettings,
        seat::Seat,
        types::{KeyboardModifierLayout, ShortcutConvention},
    },
    scene::{node::Node, scene::Scene},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
const SPACE: u32 = 57;
#[derive(Default)]
struct Fixture {
    f: LayoutChordFilter,
    n: u32,
}
impl Fixture {
    fn event(&mut self, name: &str, code: u32, press: bool, secure: bool, inhibited: bool) -> bool {
        self.f.physical_key(code, press, None, || Some(name.into()));
        self.f.switch_for_key(
            secure,
            inhibited,
            None,
            || Some(name.into()),
            || {
                self.n += 1;
                true
            },
        )
    }
    fn send(&mut self, name: &str, sequence: &[(u32, bool)]) {
        for &(c, p) in sequence {
            assert!(!self.event(name, c, p, false, false));
        }
    }
}
#[test]
fn alt_shift_fires_on_first_release_in_both_orders() {
    let mut f = Fixture::default();
    for (a, b) in [(KEY_LEFTALT, KEY_LEFTSHIFT), (KEY_LEFTSHIFT, KEY_LEFTALT)] {
        let prev = f.n;
        f.send("Alt+Shift", &[(a, true), (b, true)]);
        assert_eq!(f.n, prev);
        f.send("Alt+Shift", &[(b, false)]);
        assert_eq!(f.n, prev + 1);
        f.send("Alt+Shift", &[(a, false)]);
        assert_eq!(f.n, prev + 1)
    }
    f.send(
        "Alt+Shift",
        &[
            (KEY_LEFTCTRL, true),
            (KEY_LEFTALT, true),
            (KEY_LEFTSHIFT, true),
            (KEY_LEFTSHIFT, false),
            (KEY_LEFTALT, false),
            (KEY_LEFTCTRL, false),
        ],
    );
    assert_eq!(f.n, 2);
}
#[test]
fn repeats_are_not_presses_and_unrelated_keys_block() {
    let mut f = Fixture::default();
    let a = KEY_LEFTALT;
    let s = KEY_LEFTSHIFT;
    f.send(
        "Alt+Shift",
        &[
            (a, true),
            (s, true),
            (s, true),
            (a, true),
            (s, false),
            (a, false),
        ],
    );
    assert_eq!(f.n, 1);
    f.send(
        "Alt+Shift",
        &[
            (KEY_A, true),
            (a, true),
            (s, true),
            (s, false),
            (a, false),
            (KEY_A, false),
        ],
    );
    assert_eq!(f.n, 1);
    f.send(
        "Alt+Shift",
        &[
            (KEY_RIGHTALT, true),
            (KEY_RIGHTSHIFT, true),
            (KEY_RIGHTSHIFT, false),
            (KEY_RIGHTALT, false),
        ],
    );
    assert_eq!(f.n, 2);
}
#[test]
fn third_key_cancels_even_if_released_first() {
    let mut f = Fixture::default();
    for (n, m) in [("Alt+Shift", KEY_LEFTALT), ("Ctrl+Shift", KEY_LEFTCTRL)] {
        f.send(
            n,
            &[
                (m, true),
                (KEY_LEFTSHIFT, true),
                (KEY_A, true),
                (KEY_A, false),
                (KEY_LEFTSHIFT, false),
                (m, false),
            ],
        );
        assert_eq!(f.n, 0);
    }
}
#[test]
fn spent_chord_does_not_rearm_before_release() {
    let mut f = Fixture::default();
    let a = KEY_LEFTALT;
    let s = KEY_LEFTSHIFT;
    f.send(
        "Alt+Shift",
        &[
            (a, true),
            (s, true),
            (s, false),
            (s, true),
            (s, false),
            (a, false),
        ],
    );
    assert_eq!(f.n, 1);
    f.send("Alt+Shift", &[(a, true), (s, true), (a, false), (s, false)]);
    assert_eq!(f.n, 2);
}
#[test]
fn duplicate_physical_modifier_is_not_a_chord() {
    let mut f = Fixture::default();
    f.send(
        "Alt+Shift",
        &[
            (KEY_LEFTSHIFT, true),
            (KEY_RIGHTSHIFT, true),
            (KEY_LEFTALT, true),
            (KEY_LEFTALT, false),
            (KEY_RIGHTSHIFT, false),
            (KEY_LEFTSHIFT, false),
        ],
    );
    assert_eq!(f.n, 0);
}
#[test]
fn shortcut_queried_each_event() {
    let mut f = Fixture::default();
    f.send("Alt+Shift", &[(KEY_LEFTALT, true)]);
    f.send(
        "Ctrl+Shift",
        &[
            (KEY_LEFTSHIFT, true),
            (KEY_LEFTSHIFT, false),
            (KEY_LEFTALT, false),
        ],
    );
    assert_eq!(f.n, 0);
    f.send(
        "Ctrl+Shift",
        &[
            (KEY_LEFTCTRL, true),
            (KEY_LEFTSHIFT, true),
            (KEY_LEFTSHIFT, false),
            (KEY_LEFTCTRL, false),
        ],
    );
    assert_eq!(f.n, 1);
}
#[test]
fn inhibitor_keeps_shortcut_but_secure_path_can_cycle() {
    let mut f = Fixture::default();
    for secure in [false, true] {
        assert!(!f.event("Super+Space", KEY_LEFTMETA, true, secure, true));
        assert_eq!(f.event("Super+Space", SPACE, true, secure, true), secure);
        assert!(!f.event("Super+Space", SPACE, false, secure, true));
        assert!(!f.event("Super+Space", KEY_LEFTMETA, false, secure, true));
    }
    assert_eq!(f.n, 1);
}
#[test]
fn right_alt_level_three_is_not_alt() {
    let s = Seat::new();
    assert!(s.set_keyboard_layout("de"));
    let x = s.xkb_tracker();
    let mut f = LayoutChordFilter::default();
    let n = Cell::new(0);
    for (c, p) in [
        (KEY_RIGHTALT, true),
        (KEY_LEFTSHIFT, true),
        (KEY_LEFTSHIFT, false),
        (KEY_RIGHTALT, false),
    ] {
        f.physical_key(c, p, Some(&x), || Some("Alt+Shift".into()));
        f.switch_for_key(
            false,
            false,
            Some(&x),
            || Some("Alt+Shift".into()),
            || {
                n.set(n.get() + 1);
                true
            },
        );
    }
    assert_eq!(n.get(), 0);
}
struct ReadLogical {
    switch: Rc<LayoutSwitch>,
    events: RefCell<Vec<(u32, bool, bool)>>,
}
impl EventSink for ReadLogical {
    fn key_in_tree(&self, _: &mut SurfaceHierarchy, _: i64, logical: u32, pressed: bool) -> bool {
        let used = self.switch.switch_for_key(false);
        self.events.borrow_mut().push((logical, pressed, used));
        used
    }
}
#[test]
fn physical_events_stay_original_under_command_and_change_real_xkb_group() {
    let ev = MainLoop::new().unwrap();
    let scene = Scene::default();
    let node = scene.root().add_child(Node::new("surfaces")).unwrap();
    let d = node
        .with(|n| SurfaceDispatcher::with_surface_container(ev.event_loop().clone(), n))
        .unwrap();
    let seat = Seat::new();
    let i = InputManager::new(seat.clone(), d.clone(), ev.event_loop().clone());
    let path = std::env::temp_dir().join(format!("lawn-layout-input-{}.conf", std::process::id()));
    let settings =
        KeyboardSettings::with_system_files(Some(path.clone()), &[] as &[std::path::PathBuf]);
    settings.attach_seat_layouts(&seat);
    assert!(settings.set_layouts(&["us".into(), "de".into()]));
    seat.set_shortcut_convention(ShortcutConvention::Command);
    let s = LayoutSwitch::for_settings(&seat, &settings);
    s.install_physical(&i);
    let logical = Rc::new(ReadLogical {
        switch: s,
        events: Default::default(),
    });
    let sink: Rc<dyn EventSink> = logical.clone();
    i.set_event_sink(Some(&sink));
    d.mutate(|t| {
        for (c, p) in [
            (KEY_LEFTMETA, true),
            (SPACE, true),
            (SPACE, false),
            (KEY_LEFTMETA, false),
        ] {
            i.on_key(t, 1, c, p, KeyboardModifierLayout::Pc);
        }
    })
    .unwrap();
    assert_eq!(seat.xkb_tracker().layout_name(), "de");
    assert_eq!(settings.layout(), "de");
    assert!(
        logical
            .events
            .borrow()
            .iter()
            .any(|(c, p, used)| *c == SPACE && *p && *used)
    );
    assert!(
        logical
            .events
            .borrow()
            .iter()
            .any(|(c, p, _)| *c == KEY_LEFTALT && *p)
    );
    assert!(settings.set_layout_switch_shortcut("Alt+Shift"));
    d.mutate(|t| {
        for (c, p) in [
            (KEY_LEFTALT, true),
            (KEY_LEFTSHIFT, true),
            (KEY_LEFTALT, false),
            (KEY_LEFTSHIFT, false),
        ] {
            i.on_key(t, 2, c, p, KeyboardModifierLayout::Pc);
        }
    })
    .unwrap();
    assert_eq!(seat.xkb_tracker().layout_name(), "us");
    std::fs::remove_file(path).unwrap();
}
