// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    input::touchpad_click::{TouchpadContact, is_two_finger_click},
    render::output_scheduler::{MILLISECOND, SECOND},
};
use lawn_toolkit::base::geometry::{PointF, SizeF};
const PRESS: i64 = 10 * SECOND;
const PAD: SizeF = SizeF::new(116.2, 60.9);
fn finger(x: f64, y: f64, age: i64) -> TouchpadContact {
    let pos = PointF::new(x, y);
    TouchpadContact {
        origin: pos,
        position: pos,
        down_time: PRESS - age * MILLISECOND,
    }
}
#[test]
fn original_staggered_fingers_and_ellipse() {
    for (a, b) in [
        (finger(47.1, 41.5, 62), finger(60.9, 21.2, 46)),
        (finger(62.4, 7., 68), finger(34., 40.6, 68)),
        (finger(34.9, 41., 713), finger(62., 8.6, 137)),
    ] {
        assert!(is_two_finger_click(&a, &b, PRESS, PAD));
        assert!(is_two_finger_click(&b, &a, PRESS, PAD));
    }
    for (a, b) in [
        (finger(10.8, 34.2, 62), finger(101.8, 28.5, 45)),
        (finger(50., 5., 60), finger(50., 52., 60)),
        (finger(30., 30., 60), finger(77., 30., 60)),
        (finger(30., 30., 60), finger(75., 30., 60)),
    ] {
        assert!(!is_two_finger_click(&a, &b, PRESS, PAD));
    }
}
#[test]
fn original_resting_thumb_is_ignored_but_moved_finger_counts() {
    let thumb = finger(20., 55., 800);
    let index = finger(50., 40., 150);
    assert!(!is_two_finger_click(&thumb, &index, PRESS, PAD));
    assert!(is_two_finger_click(
        &finger(20., 55., 60),
        &finger(50., 40., 50),
        PRESS,
        PAD
    ));
    let moved = TouchpadContact {
        origin: PointF::new(60., 30.),
        ..thumb
    };
    assert!(is_two_finger_click(&moved, &index, PRESS, PAD));
    assert!(!is_two_finger_click(
        &finger(45., 55., 300),
        &finger(50., 30., 150),
        PRESS,
        PAD
    ));
}
#[test]
fn original_palm_edge_uses_origin_and_minimum_pad_width() {
    let palm = TouchpadContact {
        origin: PointF::new(3., 30.),
        ..finger(30., 30., 60)
    };
    let other = finger(45., 25., 60);
    assert!(!is_two_finger_click(&palm, &other, PRESS, PAD));
    assert!(is_two_finger_click(
        &palm,
        &other,
        PRESS,
        SizeF::new(65., 60.9)
    ));
}
