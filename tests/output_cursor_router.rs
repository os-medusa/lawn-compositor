// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/display/extended_mouse_warp_controller_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_compositor::{
    cursor::output_cursor_router::{OutputCursorRouter, Target},
    display::{display_types::DisplayRotation, mirror_transform::MirrorTransform},
    render::cursor_sink::{CursorImage, CursorSink},
};
use lawn_toolkit::base::geometry::{Point, PointF, Rect, Size};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
struct Sink {
    images: Cell<usize>,
    hides: Cell<usize>,
    position: Cell<PointF>,
    accept: Cell<bool>,
    last: RefCell<Vec<u8>>,
}
impl Default for Sink {
    fn default() -> Self {
        Self {
            images: 0.into(),
            hides: 0.into(),
            position: PointF::default().into(),
            accept: true.into(),
            last: RefCell::default(),
        }
    }
}
impl CursorSink for Sink {
    fn set_cursor_image(&self, image: CursorImage<'_>) -> bool {
        self.images.set(self.images.get() + 1);
        self.last.replace(image.pixels.to_vec());
        self.accept.get()
    }
    fn hide_cursor(&self) {
        self.hides.set(self.hides.get() + 1)
    }
    fn move_cursor(&self, position: PointF) {
        self.position.set(position);
    }
}
fn target(bounds: Rect, sink: &Rc<Sink>) -> Target {
    transformed(bounds, sink, MirrorTransform::default())
}
fn transformed(bounds: Rect, sink: &Rc<Sink>, transform: MirrorTransform) -> Target {
    let erased: Rc<dyn CursorSink> = sink.clone();
    Target::new(bounds, Some(&erased), transform)
}
fn pixel() -> CursorImage<'static> {
    CursorImage {
        pixels: &[255; 4],
        size: Size::new(1, 1),
        stride: 4,
        hotspot: Point::default(),
    }
}
fn p(x: f64, y: f64) -> PointF {
    PointF::new(x, y)
}
#[test]
fn source_crossing_hides_old_plane_and_uses_local_coordinates() {
    let left = Rc::new(Sink::default());
    let right = Rc::new(Sink::default());
    let r = OutputCursorRouter::default();
    r.set_targets(vec![
        target(Rect::new(0, 0, 100, 100), &left),
        target(Rect::new(100, 20, 200, 100), &right),
    ]);
    assert!(r.set_cursor_image(pixel()));
    r.move_cursor(p(40., 30.));
    assert_eq!(left.position.get(), p(40., 30.));
    r.move_cursor(p(150., 50.));
    assert_eq!(left.hides.get(), 1);
    assert_eq!(right.images.get(), 1);
    assert_eq!(right.position.get(), p(50., 30.));
    assert_eq!(r.active_target(), 1);
}
#[test]
fn source_every_mirrored_destination_shows_cursor() {
    let first = Rc::new(Sink::default());
    let second = Rc::new(Sink::default());
    let r = OutputCursorRouter::default();
    r.set_targets(vec![
        target(Rect::new(0, 0, 100, 100), &first),
        target(Rect::new(0, 0, 200, 200), &second),
    ]);
    r.move_cursor(p(40., 30.));
    assert!(r.set_cursor_image(pixel()));
    r.move_cursor(p(50., 40.));
    for sink in [&first, &second] {
        assert_eq!(sink.position.get(), p(50., 40.));
        assert_eq!(sink.images.get(), 1);
    }
}
#[test]
fn source_exact_mirror_destination_transforms() {
    let wide = Rc::new(Sink::default());
    let rotated = Rc::new(Sink::default());
    let r = OutputCursorRouter::default();
    let bounds = Rect::new(-100, 20, 100, 100);
    r.set_targets(vec![
        transformed(
            bounds,
            &wide,
            MirrorTransform::new(bounds, Rect::new(0, 50, 200, 200), DisplayRotation::Normal),
        ),
        transformed(
            bounds,
            &rotated,
            MirrorTransform::new(
                bounds,
                Rect::new(10, 0, 100, 200),
                DisplayRotation::Rotate90,
            ),
        ),
    ]);
    r.move_cursor(p(-75., 70.));
    assert!(r.set_cursor_image(pixel()));
    r.move_cursor(p(-50., 45.));
    assert_eq!(wide.position.get(), p(100., 100.));
    assert_eq!(rotated.position.get(), p(35., 100.));
}
#[test]
fn source_reconfiguration_refreshes_stationary_cursor() {
    let sink = Rc::new(Sink::default());
    let r = OutputCursorRouter::default();
    let bounds = Rect::new(0, 0, 100, 100);
    r.set_targets(vec![target(bounds, &sink)]);
    assert!(r.set_cursor_image(pixel()));
    r.move_cursor(p(40., 30.));
    r.set_targets(vec![transformed(
        bounds,
        &sink,
        MirrorTransform::new(bounds, Rect::new(0, 0, 200, 200), DisplayRotation::Normal),
    )]);
    assert_eq!(sink.images.get(), 2);
    assert_eq!(sink.position.get(), p(80., 60.));
    assert_eq!(r.active_target(), 0);
}
#[test]
fn source_animation_replaces_not_appends_active_target() {
    let sink = Rc::new(Sink::default());
    let r = OutputCursorRouter::default();
    r.set_targets(vec![target(Rect::new(0, 0, 100, 100), &sink)]);
    r.move_cursor(p(40., 30.));
    for _ in 0..3 {
        assert!(r.set_cursor_image(pixel()));
    }
    r.move_cursor(p(40., 30.));
    assert_eq!(sink.images.get(), 3);
    assert_eq!(sink.hides.get(), 0);
    assert_eq!(sink.position.get(), p(40., 30.));
    assert_eq!(r.active_target(), 0);
}
#[test]
fn source_image_between_outputs_stays_on_active_output() {
    let left = Rc::new(Sink::default());
    let right = Rc::new(Sink::default());
    let r = OutputCursorRouter::default();
    r.set_targets(vec![
        target(Rect::new(0, 0, 100, 100), &left),
        target(Rect::new(200, 0, 100, 100), &right),
    ]);
    r.move_cursor(p(250., 50.));
    assert!(r.set_cursor_image(pixel()));
    r.move_cursor(p(150., 50.));
    assert!(r.set_cursor_image(pixel()));
    assert_eq!(right.images.get(), 2);
    assert_eq!(right.hides.get(), 0);
    assert_eq!(left.images.get(), 0);
    assert_eq!(r.active_target(), 1);
}
#[test]
fn source_failed_destination_falls_back_and_crossing_recovers() {
    let left = Rc::new(Sink::default());
    let right = Rc::new(Sink::default());
    right.accept.set(false);
    let r = OutputCursorRouter::default();
    r.set_targets(vec![
        target(Rect::new(0, 0, 100, 100), &left),
        target(Rect::new(100, 0, 100, 100), &right),
    ]);
    assert!(r.set_cursor_image(pixel()));
    assert_eq!(r.hardware_cursor_active(), Some(true));
    r.move_cursor(p(100., 20.));
    assert_eq!(r.hardware_cursor_active(), Some(false));
    assert_eq!(left.hides.get(), 1);
    r.move_cursor(p(99.9, 20.));
    assert_eq!(r.hardware_cursor_active(), Some(true));
    assert_eq!(left.images.get(), 2);
    r.hide_cursor();
    assert_eq!(left.hides.get(), 2);
}
#[test]
fn owned_image_survives_caller_and_retired_output_is_safe() {
    let sink = Rc::new(Sink::default());
    let r = OutputCursorRouter::default();
    let bounds = Rect::new(0, 0, 100, 100);
    r.set_targets(vec![target(bounds, &sink)]);
    {
        let bytes = vec![1, 2, 3, 4, 5, 6, 7, 8];
        assert!(r.set_cursor_image(CursorImage {
            pixels: &bytes,
            size: Size::new(1, 1),
            stride: 8,
            hotspot: Point::default()
        }));
    }
    r.refresh();
    assert_eq!(*sink.last.borrow(), vec![1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(r.active_target(), 0);
    assert!(!r.set_cursor_image(CursorImage {
        pixels: &[1, 2, 3],
        ..pixel()
    }));
    drop(sink);
    assert_eq!(r.hardware_cursor_active(), Some(false));
    r.move_cursor(p(1., 1.));
    r.hide_cursor();
}
