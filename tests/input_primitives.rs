// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::input::{
    keyboard_modifier_layout::{KeyboardIdentity, keyboard_modifier_layout},
    pointer_acceleration::{AccelerationPoints, acceleration_points, mouse_dpi, pointer_gain},
    types::*,
};
use lawn_toolkit::base::geometry::PointF;
fn near(a: f64, b: f64, tolerance: f64) {
    assert!(
        (a - b).abs() <= tolerance,
        "{a} != {b}, tolerance {tolerance}"
    );
}
fn profile_speed(curve: &AccelerationPoints, counts_per_ms: f64) -> f64 {
    let position = counts_per_ms / curve.step;
    let index = position as usize;
    if index + 1 >= curve.points.len() {
        return *curve.points.last().unwrap();
    }
    let t = position - index as f64;
    curve.points[index] * (1. - t) + curve.points[index + 1] * t
}
#[test]
fn source_parametric_pointer_curve() {
    for (v, expected, tolerance) in [
        (1., 389., 4.),
        (4., 886., 9.),
        (8., 1504., 15.),
        (16., 1860., 19.),
    ] {
        near(pointer_gain(v, 0.), expected, tolerance);
    }
}
#[test]
fn source_slow_motion_is_precise_and_flick_crosses_screen() {
    assert!(pointer_gain(0.25, 0.) < 300.);
    assert!(pointer_gain(12., 0.) > 1500.);
    let mut previous_gain = pointer_gain(0.01, 0.);
    let mut previous_speed = 0.;
    let mut v = 0.05;
    while v <= 20. {
        let gain = pointer_gain(v, 0.);
        assert!(gain * v > previous_speed, "{v}");
        assert!((gain / previous_gain - 1.).abs() < 0.05, "{v}");
        previous_gain = gain;
        previous_speed = gain * v;
        v += 0.05;
    }
    assert!(pointer_gain(20., 0.) < pointer_gain(16., 0.));
    for join in [8.4 / 1.34, 17. / 1.34] {
        near(
            pointer_gain(join - 1e-4, 0.),
            pointer_gain(join + 1e-4, 0.),
            0.5,
        );
    }
}
#[test]
fn source_slider_selects_and_interpolates_table_entries() {
    for v in [0.5, 2., 8.] {
        let mut previous = 0.;
        for speed in [-1., -0.5, 0., 0.5, 1.] {
            let gain = pointer_gain(v, speed);
            assert!(gain > previous);
            previous = gain;
        }
        assert_eq!(pointer_gain(v, 5.), pointer_gain(v, 1.));
        assert_eq!(pointer_gain(v, -5.), pointer_gain(v, -1.));
    }
    near(pointer_gain(0.5, -1.), 240., 1.);
    near(pointer_gain(4., -1.), 240., 1.);
    near(pointer_gain(1., 1. / 6.), 478., 5.);
    assert!(pointer_gain(1., 1. / 12.) > pointer_gain(1., 0.));
    assert!(pointer_gain(1., 1. / 12.) < pointer_gain(1., 1. / 6.));
}
#[test]
fn source_same_hand_speed_moves_alike_at_every_resolution() {
    for dpi in [400, 800, 1000, 1600, 3200] {
        let curve = acceleration_points(dpi, 0.);
        assert_eq!(curve.points.len(), 64);
        assert_eq!(curve.points[0], 0.);
        assert!(curve.points.windows(2).all(|p| p[1] > p[0]));
        for v in [0.5, 3., 10.] {
            let counts = v * f64::from(dpi) / 1000.;
            let expected = v * pointer_gain(v, 0.) / 1000.;
            near(profile_speed(&curve, counts), expected, expected * 0.01);
        }
    }
    assert_eq!(acceleration_points(0, 0.), acceleration_points(1000, 0.));
}
#[test]
fn source_mouse_dpi_chooses_starred_default_and_native_decimal_prefix() {
    for (property, expected) in [
        (None, 1000),
        (Some(""), 1000),
        (Some("1000@125"), 1000),
        (Some("800"), 800),
        (Some("400 *800 1600@125"), 800),
        (Some("400 800 *1600@1000"), 1600),
        (Some("400 1600"), 400),
        (Some("garbage"), 1000),
        (Some("400 *bad"), 1000),
        (Some(" *+800@125"), 800),
        (Some("-1"), 1000),
        (Some("9999999999999"), 1000),
    ] {
        assert_eq!(mouse_dpi(property), expected);
    }
}
#[test]
fn source_pointer_cpp_oracle_all_gains_and_profile_points() {
    let mut gains = 0;
    let mut profiles = 0;
    let mut points = 0;
    for line in include_str!("fixtures/pointer_acceleration_cpp.tsv").lines() {
        let mut fields = line.split('\t');
        let kind = fields.next().unwrap();
        let speed: f64 = fields.next().unwrap().parse().unwrap();
        let input = fields.next().unwrap();
        let expected: f64 = fields.next().unwrap().parse().unwrap();
        if kind == "gain" {
            near(
                pointer_gain(input.parse().unwrap(), speed),
                expected,
                expected.abs() * 1e-12 + 1e-12,
            );
            gains += 1;
        } else {
            assert_eq!(kind, "profile");
            let curve = acceleration_points(input.parse().unwrap(), speed);
            near(curve.step, expected, expected.abs() * 1e-12 + 1e-12);
            let values: Vec<f64> = fields.map(|s| s.parse().unwrap()).collect();
            assert_eq!(values.len(), 64);
            for (a, b) in curve.points.iter().zip(values) {
                near(*a, b, b.abs() * 1e-12 + 1e-12);
                points += 1;
            }
            profiles += 1;
        }
    }
    assert_eq!((gains, profiles, points), (325, 150, 9600));
}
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
