// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/components/exo/wayland/wayland_positioner_unittest.cc
use lawn_compositor::wayland::protocols::xdg_positioner::WaylandPositioner;
use lawn_toolkit::base::geometry::{Point, Rect, Size};
const ALL: u32 = u32::MAX;
const SLIDE_X: u32 = 1;
const SLIDE_Y: u32 = 2;
const FLIP_X: u32 = 4;
const FLIP_Y: u32 = 8;
const RESIZE_X: u32 = 16;
const RESIZE_Y: u32 = 32;
const NONE: u32 = 0;
const TOP: u32 = 1;
const BOTTOM: u32 = 2;
const LEFT: u32 = 3;
const RIGHT: u32 = 4;
const TOP_LEFT: u32 = 5;
const BOTTOM_LEFT: u32 = 6;
const TOP_RIGHT: u32 = 7;
const BOTTOM_RIGHT: u32 = 8;
fn solve(
    size: (i32, i32),
    anchor_rect: Rect,
    anchor: u32,
    gravity: u32,
    adjustment: u32,
    work: Rect,
) -> Rect {
    let mut p = WaylandPositioner::default();
    p.set_size(Size::new(size.0, size.1));
    p.set_anchor_rect(anchor_rect);
    p.set_anchor(anchor);
    p.set_gravity(gravity);
    p.set_adjustment(adjustment);
    p.calculate_bounds(work).to_rect()
}
fn grid(size: (i32, i32), anchor: u32, gravity: u32, adjustment: u32) -> Rect {
    solve(
        size,
        Rect::new(2, 2, 1, 1),
        anchor,
        gravity,
        adjustment,
        Rect::new(0, 0, 5, 5),
    )
}
#[test]
fn source_unconstrained_cases() {
    assert_eq!(grid((1, 1), NONE, NONE, 0), Rect::new(2, 2, 1, 1));
    assert_eq!(grid((2, 1), RIGHT, NONE, 0), Rect::new(2, 2, 2, 1));
    assert_eq!(grid((2, 1), LEFT, NONE, 0), Rect::new(1, 2, 2, 1));
    for (gravity, y) in [(TOP, 0), (BOTTOM, 2)] {
        assert_eq!(
            solve(
                (1, 2),
                Rect::new(2, 2, 0, 0),
                NONE,
                gravity,
                0,
                Rect::new(0, 0, 5, 5)
            ),
            Rect::new(2, y, 1, 2)
        );
    }
    assert_eq!(
        grid((2, 2), BOTTOM_LEFT, BOTTOM_LEFT, 0),
        Rect::new(0, 3, 2, 2)
    );
    assert_eq!(
        grid((2, 2), TOP_RIGHT, BOTTOM_LEFT, 0),
        Rect::new(1, 2, 2, 2)
    );
}
#[test]
fn source_flip_slide_resize_priority() {
    for (adjustment, expected) in [
        (ALL, Rect::new(2, 2, 2, 2)),
        (!FLIP_X, Rect::new(3, 2, 2, 2)),
        (!FLIP_Y, Rect::new(2, 3, 2, 2)),
        (RESIZE_X | RESIZE_Y, Rect::new(4, 4, 1, 1)),
    ] {
        assert_eq!(
            solve(
                (2, 2),
                Rect::new(4, 4, 0, 0),
                BOTTOM_RIGHT,
                BOTTOM_RIGHT,
                adjustment,
                Rect::new(0, 0, 5, 5)
            ),
            expected
        );
    }
}
#[test]
fn source_maximize_area_and_initial_flip() {
    assert_eq!(
        solve(
            (4, 10),
            Rect::new(2, 4, 0, 0),
            BOTTOM_RIGHT,
            BOTTOM_RIGHT,
            ALL,
            Rect::new(0, 0, 5, 5)
        ),
        Rect::new(1, 0, 4, 5)
    );
    assert_eq!(
        solve(
            (2, 2),
            Rect::new(3, 1, 0, 0),
            BOTTOM_RIGHT,
            BOTTOM_RIGHT,
            ALL,
            Rect::new(0, 0, 5, 5)
        ),
        Rect::new(3, 1, 2, 2)
    );
}
#[test]
fn source_avoid_anchor_occlusion_preference() {
    assert_eq!(
        grid((3, 3), BOTTOM_LEFT, BOTTOM_RIGHT, ALL),
        Rect::new(2, 3, 3, 2)
    );
    assert_eq!(
        grid((4, 4), TOP_LEFT, BOTTOM_RIGHT, ALL),
        Rect::new(1, 1, 4, 4)
    );
    assert_eq!(
        grid((4, 4), BOTTOM_LEFT, BOTTOM_RIGHT, !(RESIZE_X | RESIZE_Y)),
        Rect::new(1, 1, 4, 4)
    );
}
#[test]
fn source_resize_never_empty_and_additional_adjustments() {
    assert_eq!(
        solve(
            (3, 3),
            Rect::new(1, -10, 4, 4),
            BOTTOM,
            BOTTOM,
            ALL,
            Rect::new(0, 0, 5, 5)
        ),
        Rect::new(2, 0, 3, 1)
    );
    assert_eq!(
        solve(
            (3, 3),
            Rect::new(-10, 2, 4, 4),
            RIGHT,
            RIGHT,
            ALL,
            Rect::new(0, 0, 5, 5)
        ),
        Rect::new(0, 2, 1, 3)
    );
    assert_eq!(
        solve(
            (10, 10),
            Rect::new(0, 0, 0, 0),
            NONE,
            BOTTOM_RIGHT,
            SLIDE_X | SLIDE_Y,
            Rect::new(0, 0, 5, 5)
        ),
        Rect::new(0, 0, 5, 5)
    );
}
#[test]
fn source_nonzero_work_area_and_client_offset() {
    assert_eq!(
        solve(
            (2, 2),
            Rect::new(104, 204, 0, 0),
            BOTTOM_RIGHT,
            BOTTOM_RIGHT,
            ALL,
            Rect::new(100, 200, 5, 5)
        ),
        Rect::new(102, 202, 2, 2)
    );
    let mut p = WaylandPositioner::default();
    p.set_anchor_rect(Rect::new(2, 2, 1, 1));
    p.set_size(Size::new(1, 1));
    p.set_offset(Point::new(1, -1));
    assert_eq!(
        p.calculate_bounds(Rect::new(0, 0, 5, 5)).to_rect(),
        Rect::new(3, 1, 1, 1)
    );
    assert_eq!(
        p.calculate_bounds_offset(Rect::new(100, 200, 5, 5), Point::new(100, 200))
            .to_rect(),
        Rect::new(103, 201, 1, 1)
    );
}

#[test]
fn flipped_resize_outside_work_area_cannot_outscore_visible_popup() {
    // Real Panel failure: top work area begins at y=32. A 36px popup
    // anchored below the bar fits at y=38. The flipped+resized candidate
    // is wholly outside the work area, formerly scored abs(-38)=38.
    // Exercise all four output edges, including nonzero work origins.
    for (size, anchor_rect, anchor, gravity, flags, offset, work, expected) in [
        (
            (168, 36),
            Rect::new(49, 0, 1, 32),
            BOTTOM_LEFT,
            BOTTOM_RIGHT,
            SLIDE_X | FLIP_Y | RESIZE_Y,
            Point::new(0, 6),
            Rect::new(0, 32, 1920, 1048),
            Rect::new(49, 38, 168, 36),
        ),
        (
            (168, 36),
            Rect::new(49, 1048, 1, 32),
            TOP_LEFT,
            TOP_RIGHT,
            SLIDE_X | FLIP_Y | RESIZE_Y,
            Point::new(0, -6),
            Rect::new(0, 0, 1920, 1048),
            Rect::new(49, 1006, 168, 36),
        ),
        (
            (36, 168),
            Rect::new(0, 49, 32, 1),
            TOP_RIGHT,
            BOTTOM_RIGHT,
            SLIDE_Y | FLIP_X | RESIZE_X,
            Point::new(6, 0),
            Rect::new(32, 0, 1888, 1080),
            Rect::new(38, 49, 36, 168),
        ),
        (
            (36, 168),
            Rect::new(1888, 49, 32, 1),
            TOP_LEFT,
            BOTTOM_LEFT,
            SLIDE_Y | FLIP_X | RESIZE_X,
            Point::new(-6, 0),
            Rect::new(0, 0, 1888, 1080),
            Rect::new(1846, 49, 36, 168),
        ),
    ] {
        let mut p = WaylandPositioner::default();
        p.set_size(Size::new(size.0, size.1));
        p.set_anchor_rect(anchor_rect);
        p.set_anchor(anchor);
        p.set_gravity(gravity);
        p.set_adjustment(flags);
        p.set_offset(offset);
        assert_eq!(
            p.calculate_bounds(work).to_rect(),
            expected,
            "anchor={anchor} gravity={gravity}"
        );
    }
}

#[test]
fn flipped_resize_retains_actual_positive_intersection_and_zero_fallback() {
    let mut p = WaylandPositioner::default();
    p.set_size(Size::new(168, 100));
    p.set_anchor_rect(Rect::new(49, 0, 1, 32));
    p.set_anchor(BOTTOM_LEFT);
    p.set_gravity(BOTTOM_RIGHT);
    p.set_adjustment(SLIDE_X | FLIP_Y | RESIZE_Y);
    p.set_offset(Point::new(0, 6));
    // Actual resize is required: positive intersection ends at y=92.
    assert_eq!(
        p.calculate_bounds(Rect::new(0, 32, 1920, 60)).to_rect(),
        Rect::new(49, 38, 168, 54)
    );
    p.set_anchor_rect(Rect::new(49, 32, 1, 1));
    p.set_size(Size::new(168, 36));
    p.set_offset(Point::default());
    // A flipped candidate exactly touching the work area has zero
    // intersection; it cannot displace the valid unflipped popup.
    assert_eq!(
        p.calculate_bounds(Rect::new(0, 32, 1920, 1048)).to_rect(),
        Rect::new(49, 33, 168, 36)
    );
}
