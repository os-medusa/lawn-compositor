// Copyright 2013 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/display/root_window_transformers_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_compositor::{
    compositor::output_scale::OutputScale,
    display::{
        display_transform::DisplayTransform, display_types::DisplayRotation,
        mirror_transform::MirrorTransform,
    },
};
use lawn_toolkit::base::geometry::{Point, PointF, Rect, RectF, Size};
const ROTATIONS: [DisplayRotation; 4] = [
    DisplayRotation::Normal,
    DisplayRotation::Rotate90,
    DisplayRotation::Rotate180,
    DisplayRotation::Rotate270,
];
fn near(a: f64, b: f64) {
    assert!((a - b).abs() < 0.0001, "{a} != {b}");
}
fn near_point(a: PointF, b: PointF) {
    near(a.x, b.x);
    near(a.y, b.y);
}
#[test]
fn source_fractional_scale_uses_rotated_logical_extent() {
    let scale = OutputScale::from_numerator(150).unwrap();
    let normal = DisplayTransform::new(
        Point::new(-300, 40),
        Size::new(1920, 1080),
        scale,
        DisplayRotation::Normal,
    );
    let rotated = DisplayTransform::new(
        Point::default(),
        Size::new(1920, 1080),
        scale,
        DisplayRotation::Rotate90,
    );
    assert_eq!(normal.logical_bounds(), Rect::new(-300, 40, 1536, 864));
    assert_eq!(rotated.logical_size(), Size::new(864, 1536));
    assert!(normal.contains_global(PointF::new(-300., 40.)));
    assert!(!normal.contains_global(PointF::new(1236., 40.)));
}
#[test]
fn source_every_rotation_round_trips_points_and_rectangles() {
    let scale = OutputScale::from_numerator(180).unwrap();
    for rotation in ROTATIONS {
        let transform =
            DisplayTransform::new(Point::new(-640, 120), Size::new(1513, 819), scale, rotation);
        let global = PointF::new(-500.25, 300.75);
        near_point(
            transform.native_to_global(transform.global_to_native(global)),
            global,
        );
        let rect = RectF::new(-510.5, 150.25, 80.75, 100.5);
        let mapped = transform.native_rect_to_global(transform.global_rect_to_native(rect));
        near(mapped.x(), rect.x());
        near(mapped.y(), rect.y());
        near(mapped.width(), rect.width());
        near(mapped.height(), rect.height());
    }
}
#[test]
fn source_adjacent_half_open_bounds_have_one_owner() {
    let left = DisplayTransform::new(
        Point::new(-100, 0),
        Size::new(100, 100),
        OutputScale::default(),
        DisplayRotation::Normal,
    );
    let right = DisplayTransform::new(
        Point::default(),
        Size::new(100, 100),
        OutputScale::default(),
        DisplayRotation::Normal,
    );
    assert!(left.contains_global(PointF::new(-0.001, 50.)));
    assert!(!left.contains_global(PointF::new(0., 50.)));
    assert!(right.contains_global(PointF::new(0., 50.)));
}
#[test]
fn source_mirror_maps_logical_source_into_letterboxed_destination() {
    let transform = MirrorTransform::new(
        Rect::new(-1280, 40, 1280, 720),
        Rect::new(0, 240, 3840, 2160),
        DisplayRotation::Normal,
    );
    assert_eq!(
        transform.logical_to_native(PointF::new(-640., 400.)),
        PointF::new(1920., 1320.)
    );
    assert_eq!(
        transform.native_to_logical(PointF::new(1920., 1320.)),
        Some(PointF::new(-640., 400.))
    );
    assert!(
        transform
            .native_to_logical(PointF::new(20., 100.))
            .is_none()
    );
}
#[test]
fn source_mirror_round_trips_every_rotation() {
    for rotation in ROTATIONS {
        let transform = MirrorTransform::new(
            Rect::new(0, 0, 1600, 900),
            Rect::new(100, 50, 1800, 1000),
            rotation,
        );
        let source = PointF::new(240.25, 600.75);
        near_point(
            transform
                .native_to_logical(transform.logical_to_native(source))
                .unwrap(),
            source,
        );
    }
}
#[test]
fn source_mirror_pixel_at_fractional_scale_comes_back_to_same_pixel() {
    let transform = MirrorTransform::new(
        Rect::new(0, 0, 1440, 960),
        Rect::new(0, 0, 2160, 1440),
        DisplayRotation::Normal,
    );
    for x in (0..2160).step_by(7) {
        for y in (0..1440).step_by(11) {
            let logical = transform
                .native_to_logical(PointF::new(f64::from(x), f64::from(y)))
                .unwrap();
            assert_eq!(
                transform.logical_to_native(logical).to_point(),
                Point::new(x, y)
            );
        }
    }
}
