// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
#![cfg(feature = "gpui-content")]
use gpui::{
    MouseButton as NativeButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent,
    PlatformInput, ScrollDelta, ScrollSource, TouchPhase, point, px,
};
use lawn_compositor::{input::types::ButtonFlag, toolkit::gpui_pointer_input::GpuiPointerInput};
use lawn_toolkit::{
    base::geometry::PointF,
    ui::event::{CONTROL_MODIFIER, MouseButton, SHIFT_MODIFIER, ScrollEvent},
};
fn p(x: f64, y: f64) -> PointF {
    PointF::new(x, y)
}
fn down(input: PlatformInput) -> MouseDownEvent {
    let PlatformInput::MouseDown(e) = input else {
        panic!("native GPUI mouse down")
    };
    e
}
fn up(input: PlatformInput) -> MouseUpEvent {
    let PlatformInput::MouseUp(e) = input else {
        panic!("native GPUI mouse up")
    };
    e
}
fn motion(input: PlatformInput) -> MouseMoveEvent {
    let PlatformInput::MouseMove(e) = input else {
        panic!("native GPUI mouse move")
    };
    e
}
fn exit(input: PlatformInput) -> MouseExitEvent {
    let PlatformInput::MouseExited(e) = input else {
        panic!("native GPUI mouse exit")
    };
    e
}
fn click(mapper: &mut GpuiPointerInput, time: i64, at: PointF, button: MouseButton) -> usize {
    let a = down(mapper.button(time, at, button, true, 0, false).unwrap());
    let b = up(mapper
        .button(time + 1, at, button, false, 0, false)
        .unwrap());
    assert_eq!(a.click_count, b.click_count);
    a.click_count
}
#[test]
fn exact_native_click_interval_distance_button_and_source_focus() {
    let mut mapper = GpuiPointerInput::default();
    assert!(mapper.motion(0, p(0., 0.), 0, 0).is_none());
    assert!(
        mapper
            .button(0, p(0., 0.), MouseButton::Left, true, 0, false)
            .is_none()
    );
    let hover = motion(mapper.enter(p(10., 20.), CONTROL_MODIFIER).unwrap());
    assert_eq!(hover.position, point(px(10.), px(20.)));
    assert!(hover.pressed_button.is_none() && hover.modifiers.control);
    assert!(mapper.enter(p(10., 20.), 0).is_none());
    let first = down(
        mapper
            .button(0, p(10., 20.), MouseButton::Left, true, 0, true)
            .unwrap(),
    );
    assert_eq!(first.click_count, 1);
    assert!(first.first_mouse);
    assert!(
        mapper
            .button(1, p(10., 20.), MouseButton::Left, true, 0, false)
            .is_none()
    );
    assert_eq!(
        up(mapper
            .button(2, p(10., 20.), MouseButton::Left, false, 0, false)
            .unwrap())
        .click_count,
        1
    );

    // Strict 400ms interval and inclusive 5 logical pixels along **each**
    // axis (not Euclidean radius). Native sequence allows third+ clicks.
    assert_eq!(
        click(&mut mapper, 399_999_999, p(15., 25.), MouseButton::Left),
        2
    );
    assert_eq!(
        click(&mut mapper, 799_999_998, p(20., 30.), MouseButton::Left),
        3
    );
    assert_eq!(
        click(&mut mapper, 1_199_999_998, p(20., 30.), MouseButton::Left),
        1
    );
    assert_eq!(
        click(&mut mapper, 1_200_000_000, p(25.25, 30.), MouseButton::Left),
        1
    );
    assert_eq!(
        click(
            &mut mapper,
            1_200_000_002,
            p(25.25, 30.),
            MouseButton::Right
        ),
        1
    );
    assert_eq!(
        click(
            &mut mapper,
            1_200_000_004,
            p(25.25, 30.),
            MouseButton::Right
        ),
        2
    );

    let leave = exit(mapper.leave(CONTROL_MODIFIER).unwrap());
    assert_eq!(leave.position, point(px(25.25), px(30.)));
    assert!(leave.pressed_button.is_none() && leave.modifiers.control);
    assert!(mapper.leave(0).is_none());
    assert!(
        mapper
            .button(
                1_200_000_006,
                p(25., 30.),
                MouseButton::Right,
                false,
                0,
                false
            )
            .is_none()
    );
    // Ordinary completed hover exit/reenter does not reset Fast click count.
    mapper.enter(p(25., 30.), 0).unwrap();
    assert_eq!(
        click(&mut mapper, 1_200_000_008, p(25., 30.), MouseButton::Right),
        3
    );
    mapper.cancel(0).unwrap();
    mapper.enter(p(25., 30.), 0).unwrap();
    assert_eq!(
        click(&mut mapper, 1_200_000_010, p(25., 30.), MouseButton::Right),
        1
    );
    // A source timestamp regression cannot seed a delayed double click.
    assert_eq!(
        click(&mut mapper, 1_100_000_000, p(25., 30.), MouseButton::Right),
        1
    );
    assert_eq!(
        click(&mut mapper, 1_200_000_012, p(25., 30.), MouseButton::Right),
        1
    );
}
#[test]
fn source_buttons_grab_hover_cancel_and_no_synthetic_press_replay() {
    let mut mapper = GpuiPointerInput::default();
    mapper.enter(p(1., 2.), 0).unwrap();
    let left = ButtonFlag::LeftButton as u32;
    let right = ButtonFlag::RightButton as u32;
    // Existing physical buttons do not become new PlatformInput presses.
    assert!(
        motion(mapper.motion(1, p(2., 3.), left, 0).unwrap())
            .pressed_button
            .is_none()
    );
    assert!(
        mapper
            .button(2, p(2., 3.), MouseButton::Left, false, 0, false)
            .is_none()
    );
    let pressed = down(
        mapper
            .button(
                3,
                p(2., 3.),
                MouseButton::Left,
                true,
                CONTROL_MODIFIER,
                false,
            )
            .unwrap(),
    );
    assert_eq!(pressed.button, NativeButton::Left);
    assert!(pressed.modifiers.control);
    assert_eq!(
        motion(mapper.motion(4, p(-9., 80.), left, 0).unwrap()).pressed_button,
        Some(NativeButton::Left)
    );
    down(
        mapper
            .button(5, p(-9., 80.), MouseButton::Right, true, 0, false)
            .unwrap(),
    );
    assert_eq!(
        motion(mapper.motion(6, p(-9., 81.), left | right, 0).unwrap()).pressed_button,
        Some(NativeButton::Right)
    );
    up(mapper
        .button(7, p(-9., 81.), MouseButton::Left, false, 0, false)
        .unwrap());
    // Pinned native Fast clears its single pressed_button on any release.
    assert_eq!(
        motion(mapper.motion(8, p(-9., 82.), right, 0).unwrap()).pressed_button,
        None
    );
    up(mapper
        .button(9, p(-9., 82.), MouseButton::Right, false, 0, false)
        .unwrap());
    assert!(
        mapper
            .button(10, p(0., 0.), MouseButton::Back, true, 0, false)
            .is_none()
    );

    down(
        mapper
            .button(11, p(-9., 82.), MouseButton::Middle, true, 0, false)
            .unwrap(),
    );
    let leave = exit(mapper.leave(0).unwrap());
    assert_eq!(leave.pressed_button, Some(NativeButton::Middle));
    mapper.enter(p(-9., 82.), 0).unwrap();
    assert!(
        mapper
            .button(12, p(-9., 82.), MouseButton::Middle, false, 0, false)
            .is_none()
    );
    assert_eq!(
        down(
            mapper
                .button(13, p(-9., 82.), MouseButton::Middle, true, 0, false)
                .unwrap()
        )
        .click_count,
        1
    );
    // Withdrawing actual source flags interrupts the partial click; it does
    // not synthesize an up or make a later genuine press a double-click.
    assert!(
        motion(mapper.motion(14, p(-9., 82.), 0, 0).unwrap())
            .pressed_button
            .is_none()
    );
    assert!(
        mapper
            .button(15, p(-9., 82.), MouseButton::Middle, false, 0, false)
            .is_none()
    );
    assert_eq!(click(&mut mapper, 16, p(-9., 82.), MouseButton::Middle), 1);
}
#[test]
fn exact_native_wheel_continuous_shift_and_source_stop_once() {
    let mut mapper = GpuiPointerInput::default();
    assert!(mapper.scroll(ScrollEvent::default()).is_none());
    mapper.enter(p(12., 34.), 0).unwrap();
    let wheel = ScrollEvent {
        delta_x: 5.,
        delta_y: -20.,
        value120_x: 60,
        value120_y: -240,
        modifiers: CONTROL_MODIFIER,
        ..Default::default()
    };
    let PlatformInput::Scroll(scroll) = mapper.scroll(wheel).unwrap() else {
        panic!()
    };
    assert_eq!(scroll.position, point(px(12.), px(34.)));
    assert!(scroll.modifiers.control);
    assert_eq!(scroll.source, ScrollSource::Pointer);
    assert_eq!(scroll.touch_phase, TouchPhase::Moved);
    assert!(matches!(scroll.delta,ScrollDelta::Lines(delta) if delta==point(-1.5,6.)));
    let PlatformInput::Scroll(scroll) = mapper
        .scroll(ScrollEvent {
            modifiers: SHIFT_MODIFIER,
            ..wheel
        })
        .unwrap()
    else {
        panic!()
    };
    assert!(scroll.modifiers.shift);
    assert!(matches!(scroll.delta,ScrollDelta::Lines(delta) if delta==point(4.5,0.)));
    // Only the exact value120 wins for a wheel, not its duplicate axis units.
    let PlatformInput::Scroll(scroll) = mapper
        .scroll(ScrollEvent {
            value120_x: 0,
            value120_y: 0,
            ..wheel
        })
        .unwrap()
    else {
        panic!()
    };
    assert!(matches!(scroll.delta,ScrollDelta::Lines(delta) if delta==point(0.,0.)));

    let precise = ScrollEvent {
        delta_x: 0.5,
        delta_y: -1.25,
        precise: true,
        ..Default::default()
    };
    let PlatformInput::Scroll(scroll) = mapper.scroll(precise).unwrap() else {
        panic!()
    };
    assert!(matches!(scroll.delta,ScrollDelta::Pixels(delta) if delta==point(px(-1.5),px(3.75))));
    let PlatformInput::Scroll(scroll) = mapper
        .scroll(ScrollEvent {
            modifiers: SHIFT_MODIFIER,
            ..precise
        })
        .unwrap()
    else {
        panic!()
    };
    assert!(matches!(scroll.delta,ScrollDelta::Pixels(delta) if delta==point(px(2.25),px(0.))));
    let PlatformInput::Scroll(scroll) = mapper
        .scroll(ScrollEvent {
            precise: true,
            stop: true,
            ..Default::default()
        })
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(scroll.source, ScrollSource::Pointer);
    assert_eq!(scroll.touch_phase, TouchPhase::Ended);
    assert!(matches!(scroll.delta,ScrollDelta::Pixels(delta) if delta==point(px(0.),px(0.))));
    mapper.leave(0).unwrap();
    assert!(mapper.scroll(precise).is_none());
}
