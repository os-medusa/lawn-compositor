// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Pure source model/geometry. No live GUI, input device, screen, microphone or
// notification service is accessed.
use lawn_compositor::shell::{
    common::file_thread::wait_for_file_thread,
    screenshot::{
        capture_overlay::{self, CaptureOverlay, Key, Modifiers, PointerEvent, Shape},
        capture_settings::{CLIPBOARD, CUSTOM, CaptureSettings, DESKTOP, Values},
        capture_toolbar::{
            self, ArrowEdge, ButtonId, ButtonState, CaptureToolbar, CaptureTooltip, MenuAction,
            MenuRowKind, Microphone,
        },
        screen_capture::{Kind, Output, Picked, PickedKind, ScreenCapture, Source},
    },
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    file::TemporaryDirectory,
    geometry::{Point, PointF, Rect, RectF, SizeF},
};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};
struct Fixture {
    ev: Rc<EventLoop>,
    capture: ScreenCapture,
    settings: Rc<CaptureSettings>,
    output: Output,
    _tmp: TemporaryDirectory,
}
impl Fixture {
    fn new() -> Self {
        let ev = EventLoop::new().unwrap();
        let tmp = TemporaryDirectory::new().unwrap();
        let settings = CaptureSettings::new(&ev, tmp.path().join("capture.conf"));
        let until = Instant::now() + Duration::from_secs(5);
        while !settings.ready() {
            ev.dispatch().unwrap();
            std::thread::sleep(Duration::from_millis(1));
            assert!(Instant::now() < until);
        }
        let capture = ScreenCapture::new(settings.clone(), Rc::new(|| true), Rc::new(|| 0));
        let output = Output {
            name: "fixture".into(),
            bounds: Rect::new(-100, 20, 100, 80),
        };
        Self {
            ev,
            capture,
            settings,
            output,
            _tmp: tmp,
        }
    }
    fn outputs(&self) -> [Output; 1] {
        [self.output.clone()]
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        wait_for_file_thread();
    }
}
fn event(x: f64, y: f64) -> PointerEvent {
    PointerEvent::left(PointF::new(x, y))
}
fn no_pick(_: Point) -> Option<Picked> {
    None
}
fn partial(f: &Fixture) -> CaptureOverlay {
    f.capture.start_partial(false);
    let mut overlay = CaptureOverlay::new(f.output.clone());
    overlay.sync(&f.capture);
    overlay
}
#[test]
fn source_crosshair_alt_shift_space_edge_hysteresis_and_clipboard_geometry() {
    let f = Fixture::new();
    let mut overlay = partial(&f);
    assert_eq!(overlay.shape(&f.capture, None, false), Shape::Crosshair);
    overlay.hover_move(&f.capture, event(10.4, 12.6), &no_pick);
    assert_eq!(overlay.coordinates(&f.capture).as_deref(), Some("10\n13"));
    assert!(
        overlay
            .coordinates_geometry(SizeF::new(20., 16.))
            .fuzzy_compare(RectF::new(22.4, 24.6, 20., 16.))
    );
    overlay.pointer_press(&f.capture, event(20., 20.));
    overlay.pointer_move(&f.capture, event(40., 35.), &no_pick);
    assert_eq!(overlay.draft(), RectF::new(20., 20., 20., 15.));
    let mut alt = event(45., 40.);
    alt.modifiers.alt = true;
    overlay.pointer_move(&f.capture, alt, &no_pick);
    assert_eq!(overlay.draft(), RectF::new(0., 0., 45., 40.));
    let mut shift = event(50., 42.);
    shift.modifiers.shift = true;
    overlay.pointer_move(&f.capture, shift, &no_pick);
    assert_eq!(overlay.draft(), RectF::new(20., 0., 30., 40.));
    let mut shift = event(52., 70.);
    shift.modifiers.shift = true;
    overlay.pointer_move(&f.capture, shift, &no_pick);
    assert_eq!(overlay.draft(), RectF::new(0., 20., 45., 50.));
    assert!(
        overlay
            .key_press(
                &f.capture,
                Key::Space,
                false,
                Modifiers::default(),
                &f.outputs(),
                None,
                &no_pick
            )
            .0
    );
    overlay.pointer_move(&f.capture, event(57., 75.), &no_pick);
    assert_eq!(overlay.draft(), RectF::new(5., 25., 45., 50.));
    assert!(!overlay.key_release(Key::Space, false));
    overlay.pointer_move(&f.capture, event(99.2, 79.2), &no_pick);
    assert_eq!(overlay.draft(), RectF::new(25., 25., 75., 55.));
    overlay.pointer_move(&f.capture, event(98.5, 78.5), &no_pick);
    assert_eq!(overlay.draft(), RectF::new(25., 25., 75., 55.));
    overlay.pointer_move(&f.capture, event(97.8, 77.8), &no_pick);
    assert_eq!(overlay.coordinates(&f.capture).as_deref(), Some("73\n53"));
    assert!(
        overlay
            .coordinates_geometry(SizeF::new(20., 16.))
            .fuzzy_compare(RectF::new(65.8, 49.8, 20., 16.))
    );
    let mut release = event(97.8, 77.8);
    release.modifiers.control = true;
    let result = overlay
        .pointer_release(&f.capture, release, &f.outputs(), &no_pick)
        .unwrap();
    assert_eq!(result.target.region, Rect::new(-75, 45, 73, 53));
    assert!(result.to_clipboard);
    assert!(!f.capture.active());
    overlay.sync(&f.capture);
    assert!(overlay.coordinates(&f.capture).is_none());
}
#[test]
fn source_toolbar_selection_handles_move_resize_return_and_touch_cancel() {
    let f = Fixture::new();
    f.capture.start_toolbar(&f.outputs(), Some(&f.output));
    let mut overlay = CaptureOverlay::new(f.output.clone());
    overlay.sync(&f.capture);
    assert_eq!(f.capture.selection(), Rect::new(-76, 39, 50, 40));
    let s = f.capture.selection();
    let screen = f.output.bounds;
    let corner_points = [(24., 19.), (74., 19.), (74., 59.), (24., 59.)];
    for (i, (x, y)) in corner_points.into_iter().enumerate() {
        assert_eq!(
            capture_overlay::handle_at(screen, s, PointF::new(x, y)),
            i as i32
        );
    }
    assert_eq!(
        capture_overlay::handle_at(screen, s, PointF::new(49., 20.)),
        4
    );
    assert_eq!(
        capture_overlay::handle_at(screen, s, PointF::new(74., 39.)),
        5
    );
    assert_eq!(
        capture_overlay::handle_at(screen, s, PointF::new(49., 59.)),
        6
    );
    assert_eq!(
        capture_overlay::handle_at(screen, s, PointF::new(24., 39.)),
        7
    );
    assert_eq!(
        capture_overlay::handle_at(screen, s, PointF::new(49., 39.)),
        8
    );
    overlay.hover_move(&f.capture, event(49., 39.), &no_pick);
    assert_eq!(overlay.shape(&f.capture, None, false), Shape::OpenHand);
    assert_eq!(
        overlay.shape(&f.capture, Some(RectF::new(40., 30., 30., 20.)), false),
        Shape::Arrow
    );
    overlay.pointer_press(&f.capture, event(49., 39.));
    assert_eq!(overlay.drag_handle(), 8);
    assert_eq!(overlay.shape(&f.capture, None, false), Shape::ClosedHand);
    overlay.pointer_move(&f.capture, event(100., 80.), &no_pick);
    assert_eq!(f.capture.selection(), Rect::new(-50, 60, 50, 40));
    assert!(
        overlay
            .pointer_release(&f.capture, event(100., 80.), &f.outputs(), &no_pick)
            .is_none()
    );
    assert!(f.capture.active());
    overlay.pointer_press(&f.capture, event(50., 40.));
    assert_eq!(overlay.drag_handle(), 0);
    assert_eq!(
        overlay.shape(&f.capture, None, false),
        Shape::ResizeDiagonal
    );
    overlay.pointer_move(&f.capture, event(60., 45.), &no_pick);
    assert_eq!(f.capture.selection(), Rect::new(-40, 65, 40, 35));
    overlay.pointer_release(&f.capture, event(60., 45.), &f.outputs(), &no_pick);
    let (handled, result) = overlay.key_press(
        &f.capture,
        Key::Return,
        false,
        Modifiers {
            control: true,
            ..Default::default()
        },
        &f.outputs(),
        Some(&f.output),
        &no_pick,
    );
    assert!(handled);
    let result = result.unwrap();
    assert_eq!(result.target.region, Rect::new(-40, 65, 40, 35));
    assert!(result.to_clipboard);
    f.capture.start_partial(false);
    overlay.sync(&f.capture);
    overlay.pointer_press(&f.capture, event(10., 10.));
    overlay.pointer_move(&f.capture, event(30., 30.), &no_pick);
    let mut release = event(30., 30.);
    release.touch = true;
    release.pointer_inside = false;
    assert!(
        overlay
            .pointer_release(&f.capture, release, &f.outputs(), &no_pick)
            .is_none()
    );
    assert!(!overlay.dragging());
    assert!(overlay.draft().is_empty());
    assert!(f.capture.active());
}
#[test]
fn source_partial_space_window_picker_and_countdown_badge() {
    let f = Fixture::new();
    let mut overlay = partial(&f);
    let seen = RefCell::new(Vec::new());
    let pick = |p: Point| {
        seen.borrow_mut().push(p);
        Some(Picked {
            kind: PickedKind::Window,
            id: Some((p.x + 101) as u64),
            geometry: Rect::new(-100, 20, 40, 40),
            output: "fixture".into(),
            radius: 0.,
        })
    };
    // No established pointer: toggling to Window must not resolve a default
    // synthetic point.
    overlay.key_press(
        &f.capture,
        Key::Space,
        false,
        Modifiers::default(),
        &f.outputs(),
        None,
        &pick,
    );
    assert_eq!(f.capture.source(), Source::Window);
    assert!(seen.borrow().is_empty());
    overlay.key_press(
        &f.capture,
        Key::Space,
        true,
        Modifiers::default(),
        &f.outputs(),
        None,
        &pick,
    );
    assert_eq!(f.capture.source(), Source::Window);
    overlay.hover_move(&f.capture, event(12., 7.), &pick);
    assert_eq!(seen.borrow().as_slice(), [Point::new(-88, 27)]);
    assert_eq!(overlay.shape(&f.capture, None, false), Shape::Camera);
    overlay.pointer_press(&f.capture, event(12., 7.));
    let intent = overlay
        .pointer_release(&f.capture, event(15., 9.), &f.outputs(), &pick)
        .unwrap();
    assert_eq!(seen.borrow().last(), Some(&Point::new(-85, 29)));
    assert_eq!(intent.target.window, Some(16));
    overlay.sync(&f.capture);
    f.capture.start_toolbar(&f.outputs(), Some(&f.output));
    f.capture
        .set_mode(Kind::Image, Source::Screen, Some(&f.output));
    f.settings.set_timer(5);
    overlay.sync(&f.capture);
    assert!(
        overlay
            .key_press(
                &f.capture,
                Key::KeypadEnter,
                false,
                Modifiers::default(),
                &f.outputs(),
                Some(&f.output),
                &no_pick
            )
            .1
            .is_none()
    );
    assert_eq!(f.capture.countdown(), 5);
    assert_eq!(overlay.shape(&f.capture, None, false), Shape::Arrow);
    assert_eq!(
        overlay.countdown_badge(&f.capture),
        Some((5, RectF::new(2., -8., 96., 96.)))
    );
    overlay.pointer_press(&f.capture, event(30., 30.));
    assert!(!overlay.dragging());
    assert!(
        overlay
            .key_press(
                &f.capture,
                Key::Escape,
                false,
                Modifiers::default(),
                &f.outputs(),
                None,
                &no_pick
            )
            .0
    );
    assert!(!f.capture.active());
}
#[test]
fn source_toolbar_model_geometry_button_interaction_and_drag_menu_tooltip() {
    let f = Fixture::new();
    let icon = SizeF::new(40., 36.);
    let options = capture_toolbar::button_size(Some(42.3), true, 12.);
    let action = capture_toolbar::button_size(Some(38.2), false, 12.);
    assert_eq!(options, SizeF::new(83., 36.));
    assert_eq!(action, SizeF::new(63., 36.));
    let mut sizes = [Some(icon); 9];
    sizes[7] = Some(options);
    sizes[8] = Some(action);
    let measured = capture_toolbar::layout(sizes, 6., 1.25);
    assert_eq!(measured.size, SizeF::new(499., 48.));
    assert_eq!(measured.separators, [54., 195., 336.]);
    assert_eq!(measured.buttons[1], Some(RectF::new(63., 6., 40., 36.)));
    sizes[8] = None;
    assert_eq!(
        capture_toolbar::layout(sizes, 6., 1.25).size,
        SizeF::new(434., 48.)
    );
    let modes = capture_toolbar::mode_states(Kind::Video, Source::Region, true);
    assert!(modes[5].checked);
    assert!(modes[..3].iter().all(|m| m.enabled));
    assert!(modes[3..].iter().all(|m| !m.enabled));
    assert_eq!(capture_toolbar::action_text(Kind::Video), "Record");
    assert!(!capture_toolbar::action_visible(Source::Window));
    let mut button = ButtonState::default();
    button.pointer_enter();
    assert!(button.pointer_press(true));
    assert!(!button.pointer_release(true, PointF::new(40., 20.), icon));
    assert!(button.pointer_press(true));
    assert!(button.pointer_release(true, PointF::new(39., 20.), icon));
    button.pointer_press(true);
    button.set_enabled(false);
    assert!(!button.pressed && !button.hovered);
    let mut toolbar = CaptureToolbar::default();
    let rect = RectF::new(20., 30., 100., 40.);
    toolbar.pointer_press(true, rect, PointF::new(10., 8.));
    assert!(
        toolbar
            .pointer_move(rect, PointF::new(20., 18.), SizeF::new(200., 100.))
            .is_none()
    );
    let moved = toolbar
        .pointer_move(rect, PointF::new(21., 18.), SizeF::new(200., 100.))
        .unwrap();
    assert_eq!(moved, RectF::new(31., 40., 100., 40.));
    assert!(toolbar.is_dragging());
    let clamped = toolbar
        .pointer_move(moved, PointF::new(200., 200.), SizeF::new(200., 100.))
        .unwrap();
    assert_eq!(clamped, RectF::new(100., 60., 100., 40.));
    assert!(toolbar.pointer_release(true));
    assert!(!toolbar.is_dragging());
    CaptureToolbar::save_moved_geometry(
        &f.settings,
        f.output.bounds,
        RectF::new(10.5, 5.5, 40., 36.),
    );
    assert_eq!(
        f.settings.values().toolbar_geometry,
        Rect::new(-89, 26, 40, 36)
    );
    toolbar.menu_opened(true);
    assert!(toolbar.pressed_outside_menu());
    assert!(!toolbar.options_clicked());
    assert!(toolbar.options_clicked());
    let menu = capture_toolbar::menu_placement(
        RectF::new(20., 10., 100., 40.),
        RectF::new(30., 0., 40., 36.),
        6.,
        SizeF::new(120., 80.),
        SizeF::new(120., 70.),
        80.,
    );
    assert_eq!(menu.arrow, ArrowEdge::Top);
    assert_eq!(menu.anchor, PointF::new(70., 50.));
    assert_eq!(menu.popup, PointF::new(30., 56.));
    let mut tooltip = CaptureTooltip::default();
    tooltip.show_for(ButtonId::Close, "Close".into(), false);
    assert!(tooltip.visible(true, false, true));
    assert!(!tooltip.visible(true, true, true));
    tooltip.leave(ButtonId::Close);
    assert!(tooltip.hide_pending());
    assert_eq!(
        capture_toolbar::TOOLTIP_HIDE_DELAY,
        Duration::from_millis(150)
    );
    tooltip.timeout();
    assert!(!tooltip.visible(true, false, true));
    tooltip.show_for(ButtonId::Close, "Close".into(), false);
    tooltip.dragging_changed(true);
    assert!(!tooltip.visible(true, false, true));
    tooltip.dragging_changed(false);
    assert!(tooltip.visible(true, false, true));
    tooltip.release();
    assert!(!tooltip.visible(true, false, true));
    // Source toolbar placement honors saved global centre and JS-rounded edges.
    assert_eq!(
        capture_overlay::place_toolbar(
            f.output.bounds,
            f.output.bounds,
            Rect::new(-99, 21, 40, 20),
            SizeF::new(70., 30.)
        ),
        RectF::new(1., 1., 70., 30.)
    );
    assert_eq!(
        capture_overlay::place_toolbar(
            f.output.bounds,
            f.output.bounds,
            Rect::default(),
            SizeF::new(70., 30.)
        ),
        RectF::new(15., 50., 70., 30.)
    );
    f.ev.dispatch().unwrap();
}
#[test]
fn source_options_menu_order_microphone_filter_and_exact_settings_actions() {
    let f = Fixture::new();
    let settings = Values {
        image_destination: CLIPBOARD.into(),
        custom_image_folder: "/fixture/custom".into(),
        video_destination: CUSTOM.into(),
        custom_video_folder: "/fixture/movies".into(),
        timer: 5,
        microphone: "node-b".into(),
        ..Default::default()
    };
    let microphones = [
        Microphone {
            node: "virtual".into(),
            description: "Virtual".into(),
            virtual_device: true,
        },
        Microphone {
            node: "node-a".into(),
            description: "".into(),
            virtual_device: false,
        },
        Microphone {
            node: "node-b".into(),
            description: "Synthetic B".into(),
            virtual_device: false,
        },
    ];
    let rows = capture_toolbar::options_rows(false, &settings, &microphones);
    let visible: Vec<_> = rows
        .iter()
        .filter(|r| r.kind != MenuRowKind::Separator)
        .map(|r| r.text.as_str())
        .collect();
    assert_eq!(
        visible,
        [
            "Save to",
            "Screenshots",
            "Desktop",
            "Documents",
            "Clipboard",
            "custom",
            "Other Location…",
            "Timer",
            "None",
            "5 Seconds",
            "10 Seconds",
            "Options",
            "Show Mouse Pointer",
            "Remember Last Selection"
        ]
    );
    assert!(rows.iter().find(|r| r.text == "Clipboard").unwrap().checked);
    assert!(rows.iter().find(|r| r.text == "5 Seconds").unwrap().checked);
    let video = capture_toolbar::options_rows(true, &settings, &microphones);
    assert!(
        !video
            .iter()
            .any(|r| r.text == "Clipboard" || r.text == "Virtual")
    );
    assert!(video.iter().find(|r| r.text == "movies").unwrap().checked);
    let node = video.iter().find(|r| r.text == "node-a").unwrap();
    assert_eq!(node.maximum_width, Some(320));
    assert!(
        video
            .iter()
            .find(|r| r.text == "Synthetic B")
            .unwrap()
            .checked
    );
    assert_eq!(
        video.iter().find(|r| r.text == "Microphone").unwrap().kind,
        MenuRowKind::Header
    );
    assert!(!capture_toolbar::activate_option(
        &f.settings,
        &MenuAction::Destination {
            video: false,
            value: DESKTOP.into()
        }
    ));
    assert_eq!(f.settings.values().image_destination, DESKTOP);
    assert!(capture_toolbar::activate_option(
        &f.settings,
        &MenuAction::ChooseFolder
    ));
    capture_toolbar::activate_option(&f.settings, &MenuAction::Timer(10));
    assert_eq!(f.settings.values().timer, 10);
    capture_toolbar::activate_option(&f.settings, &MenuAction::Microphone("node-a".into()));
    assert_eq!(f.settings.values().microphone, "node-a");
    let image = f.settings.values().show_pointer;
    let video = f.settings.values().record_pointer;
    capture_toolbar::activate_option(&f.settings, &MenuAction::TogglePointer { video: true });
    assert_eq!(f.settings.values().record_pointer, !video);
    assert_eq!(f.settings.values().show_pointer, image);
    capture_toolbar::activate_option(&f.settings, &MenuAction::TogglePointer { video: false });
    assert_eq!(f.settings.values().show_pointer, !image);
    let remember = f.settings.values().remember_selection;
    capture_toolbar::activate_option(&f.settings, &MenuAction::ToggleRememberSelection);
    assert_eq!(f.settings.values().remember_selection, !remember);
}

#[test]
fn source_global_pointer_across_output_focus_and_remember_selection_on_end() {
    let f = Fixture::new();
    let other = Output {
        name: "other".into(),
        bounds: Rect::new(0, 0, 100, 100),
    };
    let outputs = [f.output.clone(), other.clone()];
    let mut left = partial(&f);
    let mut focused = CaptureOverlay::new(other.clone());
    focused.sync(&f.capture);
    let points = RefCell::new(Vec::new());
    let resolve = |p: Point| {
        points.borrow_mut().push(p);
        Some(Picked {
            kind: PickedKind::Window,
            id: Some(12),
            geometry: Rect::new(-100, 20, 20, 20),
            output: "fixture".into(),
            radius: 0.,
        })
    };
    // Hover is on left, keyboard focus belongs to other. The source pointer
    // is owned by ScreenCapture, not by whichever overlay consumed Space.
    left.hover_move(&f.capture, event(9., 10.), &resolve);
    assert!(points.borrow().is_empty());
    focused.key_press(
        &f.capture,
        Key::Space,
        false,
        Modifiers::default(),
        &outputs,
        Some(&other),
        &resolve,
    );
    assert_eq!(points.borrow().as_slice(), [Point::new(-91, 30)]);
    focused.key_press(
        &f.capture,
        Key::Escape,
        false,
        Modifiers::default(),
        &outputs,
        Some(&other),
        &resolve,
    );
    f.capture.start_partial(false);
    focused.sync(&f.capture);
    focused.key_press(
        &f.capture,
        Key::Space,
        false,
        Modifiers::default(),
        &outputs,
        Some(&other),
        &resolve,
    );
    assert_eq!(
        points.borrow().len(),
        1,
        "end must clear the old source pointer"
    );
    f.capture.cancel();
    f.capture.start_toolbar(&outputs, Some(&f.output));
    let saved = Rect::new(-85, 50, 30, 20);
    f.capture.set_selection(saved);
    f.capture
        .set_mode(Kind::Image, Source::Screen, Some(&f.output));
    f.capture.cancel();
    assert_eq!(f.settings.values().last_selection, saved);
    f.settings.set_remember_selection(false);
    f.capture.start_toolbar(&outputs, Some(&f.output));
    f.capture.set_selection(Rect::new(-90, 30, 40, 30));
    f.capture.cancel();
    assert_eq!(f.settings.values().last_selection, saved);
}
