// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::input::{
    keyboard_modifier_layout::{KeyboardIdentity, keyboard_modifier_layout},
    types::*,
};
use lawn_toolkit::base::geometry::PointF;
#[test]
fn source_keyboard_modifiers_apple_vendor_name_and_kernel_swap() {
    use KeyboardModifierLayout::*;
    let layout = |vendor, name, kernel, host| {
        keyboard_modifier_layout(&KeyboardIdentity { vendor, name }, kernel, host)
    };
    assert_eq!(layout(0x05ac, "Magic Keyboard", false, false), Apple);
    assert_eq!(
        layout(0x004c, "Magic Keyboard with Touch ID", false, false),
        Apple
    );
    assert_eq!(
        layout(0x1234, "Apple Inc. Apple Internal Keyboard", false, false),
        Apple
    );
    assert_eq!(layout(0x1234, "aPPle.Keyboard", false, false), Apple);
    assert_eq!(layout(0x046d, "Logitech USB Keyboard", false, false), Pc);
    assert_eq!(layout(0x05ac, "Magic Keyboard", true, false), Pc);
    assert_eq!(layout(0x0627, "QEMU QEMU USB Keyboard", false, true), Apple);
    assert_eq!(layout(0x0627, "QEMU QEMU USB Keyboard", false, false), Pc);
    assert_eq!(layout(0x046d, "Logitech USB Keyboard", false, true), Pc);
    assert_eq!(layout(0x1234, "Apple-Keyboard", false, false), Pc);
}
#[test]
fn source_input_flags_repeat_defaults_and_fuzzy_geometry() {
    assert_eq!(
        [0x110, 0x111, 0x112, 0x114, 0x113, 0x115, 0x116, 0x1ff].map(button_flag_from_evdev),
        [1, 2, 4, 8, 16, 0, 0, 0]
    );
    assert_eq!(AXIS_UNITS_PER_CLICK, 10.);
    assert_eq!(
        [
            keyboard_led::NUM_LOCK,
            keyboard_led::CAPS_LOCK,
            keyboard_led::SCROLL_LOCK
        ],
        [1, 2, 4]
    );
    let repeat = KeyRepeatSettings::default();
    assert!(repeat.enabled);
    assert_eq!(repeat.delay.as_millis(), 500);
    assert_eq!(repeat.interval.as_millis(), 40);
    assert_eq!(
        KeyboardModifiers::default(),
        KeyboardModifiers {
            depressed: 0,
            locked: 0,
            latched: 0,
            group: 0
        }
    );
    assert!(fuzzy_equal(PointF::default(), PointF::new(1e-13, -1e-13)));
    assert!(!fuzzy_equal(PointF::default(), PointF::new(1e-7, 0.)));
    assert!(fuzzy_equal(
        PointF::new(10., -10.),
        PointF::new(10. + 1e-12, -10.)
    ));
}
