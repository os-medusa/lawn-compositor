// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::compositor::{
    output::{Output, OutputTransform, OutputView, preferred_scale_for},
    output_scale::OutputScale,
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::rc::Rc;
fn scale(n: u32) -> OutputScale {
    OutputScale::from_numerator(n).unwrap()
}
fn view(id: &str, bounds: Rect, n: u32) -> OutputView {
    OutputView {
        id: id.into(),
        bounds,
        scale: scale(n),
        wayland_name: id.into(),
    }
}
#[test]
fn original_mode_pixels_oriented_logical_override_and_presentation_identity() {
    let mut output = Output::default();
    assert_eq!(output.physical_size_mm, Size::new(-1, -1));
    assert_eq!(output.pixel_size, Size::new(-1, -1));
    output.pixel_size = Size::new(1921, 1081);
    output.scale = scale(150);
    assert_eq!(output.logical_size(), Size::new(1537, 865));
    output.transform = OutputTransform::Rotate90;
    assert_eq!(output.oriented_pixel_size(), Size::new(1081, 1921));
    assert_eq!(output.logical_size(), Size::new(865, 1537));
    output.logical_extent = Size::new(800, 600);
    assert_eq!(output.logical_size(), Size::new(800, 600));
    assert_eq!(output.pixel_size, Size::new(1921, 1081));
    assert!(Rc::ptr_eq(
        &output.presentation,
        &output.clone().presentation
    ));
}
#[test]
fn original_max_overlap_else_nearest_and_stable_ties() {
    let views = vec![
        view("a", Rect::new(-100, 0, 100, 100), 150),
        view("b", Rect::new(0, 0, 100, 100), 240),
        view("empty", Rect::new(500, 0, 0, 100), 480),
    ];
    assert_eq!(preferred_scale_for(None, &views, scale(180)), 180);
    assert_eq!(
        preferred_scale_for(Some(Rect::new(-10, 0, 20, 20)), &views, scale(180)),
        240
    );
    assert_eq!(
        preferred_scale_for(Some(Rect::new(-80, 0, 20, 20)), &views, scale(180)),
        150
    );
    assert_eq!(
        preferred_scale_for(Some(Rect::new(500, 10, 0, 0)), &views, scale(180)),
        240
    );
    assert_eq!(
        preferred_scale_for(Some(Rect::new(-500, 0, 0, 0)), &views, scale(180)),
        150
    );
    let tied = vec![
        view("a", Rect::new(0, 0, 10, 10), 150),
        view("b", Rect::new(11, 0, 10, 10), 240),
    ];
    assert_eq!(
        preferred_scale_for(Some(Rect::new(10, 0, 1, 0)), &tied, scale(180)),
        150
    );
    assert_eq!(
        preferred_scale_for(Some(Rect::new(0, 0, 0, 0)), &[], scale(180)),
        180
    );
}
