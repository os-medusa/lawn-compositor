// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Cutefish counterpart to the XkbTracker half of
// chromium/src/components/exo/keyboard_unittest.cc.
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use lawn_compositor::input::{
    types::keyboard_led,
    xkb_tracker::{KeyStroke, XkbTracker},
};
use xkbcommon::xkb::{self, keysyms::*};
const EV_1: u32 = 2;
const EV_2: u32 = 3;
const EV_0: u32 = 11;
const EV_MINUS: u32 = 12;
const EV_EQUAL: u32 = 13;
const EV_Q: u32 = 16;
const EV_Y: u32 = 21;
const EV_LEFTBRACE: u32 = 26;
const EV_RIGHTBRACE: u32 = 27;
const EV_CTRL: u32 = 29;
const EV_A: u32 = 30;
const EV_S: u32 = 31;
const EV_SHIFT: u32 = 42;
const EV_Z: u32 = 44;
const EV_SLASH: u32 = 53;
const EV_CAPS: u32 = 58;
const EV_NUM: u32 = 69;
const EV_KP1: u32 = 79;
const EV_RIGHTALT: u32 = 100;
fn ids(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).into()).collect()
}
fn press(t: &mut XkbTracker, key: u32) {
    t.update_key(key, true);
    t.update_key(key, false);
}
#[test]
fn original_default_keymap_compiles_and_serializes_evdev_offset() {
    let t = XkbTracker::default();
    let text = t.keymap();
    assert!(text.contains("xkb_keymap") && text.contains("xkb_symbols"));
    assert_eq!(t.keysym(EV_A), KEY_a);
    assert_eq!(t.keysym(EV_1), KEY_1);
    assert!(t.key_repeats(EV_A));
    assert!(!t.key_repeats(EV_SHIFT));
}
#[test]
fn original_default_keymap_ignores_environment_names() {
    // Separate test process so the test runner's other XKB contexts aren't
    // affected by concurrent environment changes.
    let marker = "LAWN_XKB_ENV_CHILD";
    if std::env::var_os(marker).is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "original_default_keymap_ignores_environment_names",
            ])
            .env(marker, "1")
            .env("XKB_DEFAULT_LAYOUT", "de")
            .env("XKB_DEFAULT_VARIANT", "nodeadkeys")
            .env("XKB_DEFAULT_OPTIONS", "ctrl:nocaps")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stdout)
        );
        return;
    }
    let mut t = XkbTracker::default();
    assert_eq!(t.keysym(EV_Y), KEY_y);
    assert_eq!(t.keysym(EV_CAPS), KEY_Caps_Lock);
    assert!(t.update_keyboard_layout("de"));
    assert_eq!(t.keysym(EV_Y), KEY_z);
    assert!(t.update_keyboard_layout(""));
    assert_eq!(t.keysym(EV_Y), KEY_y);
    assert_eq!(t.keysym(EV_CAPS), KEY_Caps_Lock);
}
#[test]
fn original_shift_effective_keysym_and_depressed_mask() {
    let mut t = XkbTracker::default();
    assert_eq!(t.modifiers().depressed, 0);
    t.update_key(EV_SHIFT, true);
    assert_ne!(t.modifiers().depressed, 0);
    assert_eq!(t.keysym(EV_A), KEY_A);
    assert!(t.modifier_pressed(xkb::MOD_NAME_SHIFT));
    t.update_key(EV_SHIFT, false);
    assert_eq!(t.modifiers().depressed, 0);
    assert_eq!(t.keysym(EV_A), KEY_a);
}
#[test]
fn original_caps_num_lock_lights_and_keys() {
    let mut t = XkbTracker::default();
    assert!(!t.num_lock());
    assert!(!t.modifier_active(xkb::MOD_NAME_NUM));
    assert_eq!(t.leds(), 0);
    assert_eq!(t.keysym(EV_KP1), KEY_KP_End);
    press(&mut t, EV_NUM);
    assert!(t.num_lock());
    assert_eq!(t.leds(), keyboard_led::NUM_LOCK);
    assert_eq!(t.keysym(EV_KP1), KEY_KP_1);
    press(&mut t, EV_CAPS);
    assert_ne!(t.modifiers().locked, 0);
    assert_eq!(t.modifiers().depressed, 0);
    assert_eq!(t.keysym(EV_A), KEY_A);
    t.update_key(EV_SHIFT, true);
    assert!(!t.set_num_lock(true));
    assert!(t.set_num_lock(false));
    assert!(!t.num_lock());
    assert_eq!(t.leds(), keyboard_led::CAPS_LOCK);
    assert!(t.modifier_pressed(xkb::MOD_NAME_SHIFT));
    assert!(t.set_num_lock(true));
    assert_eq!(t.leds(), keyboard_led::CAPS_LOCK | keyboard_led::NUM_LOCK);
    assert!(t.modifier_pressed(xkb::MOD_NAME_SHIFT));
    assert!(t.update_keyboard_layout("de"));
    assert_eq!(t.leds(), keyboard_led::CAPS_LOCK | keyboard_led::NUM_LOCK);
    assert!(!t.modifier_pressed(xkb::MOD_NAME_SHIFT));
    press(&mut t, EV_NUM);
    assert_eq!(t.leds(), keyboard_led::CAPS_LOCK);
    press(&mut t, EV_CAPS);
    assert_eq!(t.leds(), 0);
}
#[test]
fn original_copy_locks_preserves_held_modifiers() {
    let mut t = XkbTracker::default();
    let mut source = XkbTracker::new(t.shared_keymap());
    press(&mut source, EV_CAPS);
    t.update_key(EV_SHIFT, true);
    assert!(t.copy_locks(&source));
    assert!(!t.copy_locks(&source));
    assert_eq!(t.leds(), keyboard_led::CAPS_LOCK);
    assert!(t.modifier_pressed(xkb::MOD_NAME_SHIFT));
    t.update_key(EV_SHIFT, false);
    assert!(!t.modifier_pressed(xkb::MOD_NAME_SHIFT));
    assert_eq!(t.leds(), keyboard_led::CAPS_LOCK);
}
#[test]
fn original_layout_change_preserves_locks_and_empty_name_resets_default() {
    let mut t = XkbTracker::default();
    let original = t.keymap();
    press(&mut t, EV_CAPS);
    t.update_key(EV_SHIFT, true);
    assert!(t.update_keyboard_layout("de"));
    let previous = t.layout_name();
    assert_eq!(previous, "de");
    let german = t.keymap();
    assert_ne!(original, german);
    assert_eq!(t.base_keysym(EV_Y), KEY_z);
    assert!(t.modifier_active(xkb::MOD_NAME_CAPS));
    assert!(!t.modifier_pressed(xkb::MOD_NAME_SHIFT));
    assert!(t.update_keyboard_layout("de-"));
    assert_eq!(t.keymap(), german);
    assert_eq!(t.layout_name(), "de-");
    assert_eq!(previous, "de");
    assert!(t.update_keyboard_layout(""));
    assert_eq!(t.layout_name(), "");
    assert_eq!(t.keymap(), original);
    assert!(t.modifier_active(xkb::MOD_NAME_CAPS));
}
#[test]
fn original_compiled_keymap_has_layout_groups_in_order() {
    let mut t = XkbTracker::default();
    assert!(t.update_keyboard_layouts(&ids(&["us", "ru", "ua"])));
    assert_eq!(t.modifiers().group, 0);
    assert_eq!(t.keysym(EV_S), KEY_s);
    let context = xkb::Context::new(xkb::CONTEXT_NO_ENVIRONMENT_NAMES);
    let keymap = xkb::Keymap::new_from_string(
        &context,
        t.keymap(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap();
    assert_eq!(keymap.num_layouts(), 3);
    let sym = |group| keymap.key_get_syms_by_level(xkb::Keycode::new(EV_S + 8), group, 0)[0].raw();
    assert_eq!(
        [sym(0), sym(1), sym(2)],
        [KEY_s, KEY_Cyrillic_yeru, KEY_Ukrainian_i]
    );
}
#[test]
fn original_group_switch_keeps_keymap_modifiers_and_locks() {
    let mut t = XkbTracker::default();
    assert!(t.update_keyboard_layouts(&ids(&["us", "ru", "ua"])));
    let original = t.keymap();
    press(&mut t, EV_CAPS);
    t.update_key(EV_SHIFT, true);
    let before = t.modifiers();
    assert!(t.set_active_layout("ru"));
    let after = t.modifiers();
    assert_eq!(after.group, 1);
    assert_eq!(
        (after.depressed, after.locked, after.latched),
        (before.depressed, before.locked, before.latched)
    );
    assert_eq!(t.keysym(EV_S), KEY_Cyrillic_yeru);
    assert_eq!(t.layout_name(), "ru");
    assert_eq!(t.keymap(), original);
    assert!(!t.set_active_layout("ru"));
    assert!(!t.set_active_layout("fr"));
    assert_eq!(t.latin_keysym(EV_S), KEY_s);
    assert!(t.set_active_layout("us"));
    assert_eq!(t.keysym(EV_S), KEY_s);
    t.update_key(EV_SHIFT, false);
    assert_eq!(t.modifiers().depressed, 0);
    assert!(t.modifier_active(xkb::MOD_NAME_CAPS));
}
#[test]
fn original_empty_name_selects_first_group() {
    let mut t = XkbTracker::default();
    assert!(t.update_keyboard_layouts(&ids(&["ru", "us"])));
    assert!(t.set_active_layout("us"));
    assert_eq!(t.modifiers().group, 1);
    assert!(t.set_active_layout(""));
    assert_eq!(t.modifiers().group, 0);
    assert_eq!(t.layout_name(), "ru");
}
#[test]
fn original_invalid_lists_or_uncompilable_layout_keep_previous_map() {
    let mut t = XkbTracker::default();
    assert!(t.update_keyboard_layouts(&ids(&["us", "ru"])));
    let original = t.keymap();
    for invalid in [
        &[][..],
        &[""],
        &["us", ""],
        &["us", "us"],
        &["us", "ru,ua"],
        &["us", "de-"],
        &["us", "ru", "ua", "de", "fr"],
        &["us", "bad\0name"],
    ] {
        assert!(!t.update_keyboard_layouts(&ids(invalid)));
        assert_eq!(t.keymap(), original);
        assert_eq!(t.modifiers().group, 0);
    }
    assert!(!t.update_keyboard_layout("definitely-not-a-layout"));
    assert!(!t.update_keyboard_layout("de\0"));
    assert_eq!(t.keymap(), original);
}
#[test]
fn original_keystroke_fewest_modifiers_and_altgr() {
    let mut t = XkbTracker::default();
    assert_eq!(
        t.key_stroke(KEY_a),
        Some(KeyStroke {
            key: EV_A,
            modifiers: vec![]
        })
    );
    assert_eq!(
        t.key_stroke(KEY_exclam),
        Some(KeyStroke {
            key: EV_1,
            modifiers: vec![EV_SHIFT]
        })
    );
    assert!(t.key_stroke(KEY_Greek_alpha).is_none());
    assert!(t.key_stroke(KEY_NoSymbol).is_none());
    assert!(t.update_keyboard_layout("de"));
    assert_eq!(
        t.key_stroke(KEY_z),
        Some(KeyStroke {
            key: EV_Y,
            modifiers: vec![]
        })
    );
    assert_eq!(
        t.key_stroke(KEY_at),
        Some(KeyStroke {
            key: EV_Q,
            modifiers: vec![EV_RIGHTALT]
        })
    );
    press(&mut t, EV_CAPS);
    assert_eq!(
        t.key_stroke(KEY_A),
        Some(KeyStroke {
            key: EV_A,
            modifiers: vec![]
        })
    );
}
#[test]
fn original_latin_fallback_for_non_latin_layout_only() {
    let mut t = XkbTracker::default();
    assert_eq!(t.latin_keysym(EV_Z), KEY_z);
    assert!(t.update_keyboard_layout("ru"));
    assert_ne!(t.base_keysym(EV_Z), KEY_z);
    assert_eq!(t.latin_keysym(EV_Z), KEY_z);
    assert_eq!(t.latin_keysym(EV_A), KEY_a);
    assert!(t.update_keyboard_layout("de"));
    assert_eq!(t.latin_keysym(EV_MINUS), KEY_ssharp);
    assert_eq!(t.latin_keysym(EV_LEFTBRACE), KEY_udiaeresis);
    assert!(t.update_keyboard_layout("fr"));
    assert_eq!(t.base_keysym(EV_0), KEY_agrave);
    assert_eq!(t.latin_keysym(EV_0), KEY_agrave);
    assert_eq!(t.latin_keysym(EV_2), KEY_eacute);
    assert!(t.update_keyboard_layout("ru"));
    assert_eq!(t.latin_keysym(EV_Z), KEY_z);
}
#[test]
fn original_shifted_keysym_independent_of_current_modifiers() {
    let mut t = XkbTracker::default();
    assert_eq!(t.shifted_keysym(EV_EQUAL), KEY_plus);
    assert_eq!(t.shifted_keysym(EV_SLASH), KEY_question);
    assert_eq!(t.shifted_keysym(EV_A), KEY_a);
    assert_eq!(t.base_keysym(EV_EQUAL), KEY_equal);
    t.update_key(EV_CTRL, true);
    assert_eq!(t.keysym(EV_EQUAL), KEY_equal);
    assert_eq!(t.shifted_keysym(EV_EQUAL), KEY_plus);
    t.update_key(EV_CTRL, false);
    assert!(t.update_keyboard_layout("de"));
    assert_eq!(t.base_keysym(EV_RIGHTBRACE), KEY_plus);
    assert_eq!(t.shifted_keysym(EV_RIGHTBRACE), KEY_asterisk);
}
#[test]
fn original_compositor_shortcuts_preserve_special_keys_and_first_latin_group() {
    let mut t = XkbTracker::default();
    assert!(t.update_keyboard_layouts(&ids(&["ru", "de", "us"])));
    let lookup = |t: &XkbTracker, key| t.shortcut_keysym(key, t.base_keysym(key));
    for active in ["de", "ru"] {
        assert!(t.set_active_layout(active));
        assert_eq!(lookup(&t, EV_Y), KEY_z);
        assert_eq!(lookup(&t, EV_Z), KEY_y);
        for key in [115, EV_CTRL, EV_RIGHTALT, 1, 59, EV_KP1] {
            assert_eq!(lookup(&t, key), t.base_keysym(key));
        }
    }
    assert!(t.set_active_layout("de"));
    assert_eq!(lookup(&t, EV_LEFTBRACE), KEY_udiaeresis);
    assert!(t.set_active_layout("us"));
    assert_eq!(lookup(&t, EV_Y), KEY_y);
}
#[test]
fn source_shared_keymap_preparation_replays_held_keys_without_changing_other_state() {
    let mut physical = XkbTracker::default();
    let mut delivered = XkbTracker::new(physical.shared_keymap());
    physical.update_key(EV_SHIFT, true);
    delivered.update_key(EV_CTRL, true);
    press(&mut physical, EV_CAPS);
    assert!(delivered.copy_locks(&physical));
    let keymap = physical.compile_keymaps(&ids(&["ru", "de"])).unwrap();
    let group = keymap.group_for("de").unwrap();
    let first = physical.prepare_state(&keymap, &[EV_SHIFT], group).unwrap();
    let second = delivered.prepare_state(&keymap, &[EV_CTRL], group).unwrap();
    assert_eq!(physical.modifiers().group, 0);
    assert_eq!(delivered.modifiers().group, 0);
    assert!(physical.apply_keymap(keymap.clone(), first));
    assert!(delivered.apply_keymap(keymap.clone(), second));
    assert!(std::rc::Rc::ptr_eq(
        &physical.shared_keymap().unwrap(),
        &delivered.shared_keymap().unwrap()
    ));
    assert_eq!(physical.layout_name(), "de");
    assert_eq!(delivered.layout_name(), "de");
    assert!(physical.modifier_pressed(xkb::MOD_NAME_SHIFT));
    assert!(!physical.modifier_pressed(xkb::MOD_NAME_CTRL));
    assert!(delivered.modifier_pressed(xkb::MOD_NAME_CTRL));
    assert!(!delivered.modifier_pressed(xkb::MOD_NAME_SHIFT));
    assert_eq!(physical.leds(), keyboard_led::CAPS_LOCK);
    assert_eq!(delivered.leds(), keyboard_led::CAPS_LOCK);
    physical.update_key(EV_SHIFT, false);
    delivered.update_key(EV_CTRL, false);
    assert_eq!(physical.modifiers().depressed, 0);
    assert_eq!(delivered.modifiers().depressed, 0);
}
#[test]
fn source_lock_release_after_replacing_layout_finishes_original_action() {
    let mut t = XkbTracker::default();
    press(&mut t, EV_CAPS);
    assert_eq!(t.leds(), keyboard_led::CAPS_LOCK);
    t.update_key(EV_CAPS, true);
    let next = t.compile_keymap("us-colemak").unwrap();
    let prepared = t.prepare_state(&next, &[EV_CAPS], 0).unwrap();
    assert!(t.apply_keymap(next, prepared));
    // The original held lock action (unlock on release) must complete even if
    // colemak's Caps key now sends a different symbol.
    t.update_key(EV_CAPS, false);
    assert_eq!(t.leds() & keyboard_led::CAPS_LOCK, 0);
}
