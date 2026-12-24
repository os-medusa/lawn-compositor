// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::surface::{PlacementAnchor, PlacementEdge, Surface},
    wm::{
        anchored_placement::place_at_anchor,
        placement::{
            Placement, adjust_bounds_smaller_than, adjust_bounds_to_ensure_minimum_visibility,
            adjust_bounds_to_fit,
        },
        stacking::{StackingLayer, layer_for_role},
        types::{PanelBehavior, ScreenEdge, WindowRole, WindowStateType},
        window_snap::{
            SnapType, are_bounds_valid_snapped_bounds, can_snap_size, non_snap_area, snap_bounds,
            snap_type_at,
        },
        wm_event::WmEvent,
        work_area::ExclusiveZones,
    },
};
use lawn_toolkit::base::geometry::{PointF, Rect, Size};
#[test]
fn source_placement_centers_in_offset_area_and_clamps_each_dimension() {
    let placement = Placement;
    let work = Rect::new(-1000, 30, 1000, 721);
    for (size, expected) in [
        (Size::new(300, 200), Rect::new(-650, 290, 300, 200)),
        (Size::new(1200, 200), Rect::new(-1000, 290, 1000, 200)),
        (Size::new(300, 900), Rect::new(-650, 30, 300, 721)),
    ] {
        assert_eq!(placement.place(size, work), expected);
    }
    assert_eq!(
        placement.place(Size::default(), Rect::default()),
        Rect::new(0, 0, 1, 1)
    );
    assert_eq!(
        placement.place_transient(
            Size::new(300, 200),
            Rect::new(0, 100, 600, 400),
            36,
            Rect::new(0, 0, 1000, 800)
        ),
        Rect::new(150, 218, 300, 200)
    );
}
#[test]
fn source_anchored_placement_flips_slides_and_clamps() {
    let work = Rect::new(0, 30, 1000, 770);
    let below = PlacementAnchor {
        rect: Rect::new(700, 12, 0, 0),
        anchor: PlacementEdge::Bottom,
        gravity: PlacementEdge::Bottom,
    };
    assert_eq!(
        place_at_anchor(Size::new(300, 200), &below, work),
        Rect::new(550, 30, 300, 200)
    );
    let corner = PlacementAnchor {
        rect: Rect::new(950, 40, 0, 0),
        ..below
    };
    assert_eq!(
        place_at_anchor(Size::new(300, 200), &corner, work),
        Rect::new(700, 40, 300, 200)
    );
    let top_left = PlacementAnchor {
        rect: Rect::new(100, 300, 0, 0),
        anchor: PlacementEdge::TopLeft,
        gravity: PlacementEdge::BottomRight,
    };
    assert_eq!(
        place_at_anchor(Size::new(300, 200), &top_left, work),
        Rect::new(100, 300, 300, 200)
    );
    assert_eq!(
        place_at_anchor(Size::new(1200, 900), &below, work),
        Rect::new(0, 30, 1000, 770)
    );
    let item = PlacementAnchor {
        rect: Rect::new(500, 770, 40, 30),
        ..below
    };
    let output = Rect::new(0, 0, 1000, 770);
    assert_eq!(
        place_at_anchor(Size::new(300, 200), &item, output),
        Rect::new(370, 570, 300, 200)
    );
    assert_eq!(
        place_at_anchor(Size::new(300, 770), &item, output),
        Rect::new(370, 0, 300, 770)
    );
    let mut surface = Surface::default();
    assert_eq!(surface.placement_anchor(), None);
    surface.set_placement_anchor(Some(top_left));
    assert_eq!(surface.placement_anchor(), Some(top_left));
    surface.set_placement_anchor(None);
    assert_eq!(surface.placement_anchor(), None);
}
#[test]
fn original_visibility_fit_resizable_grab_and_non_resizable() {
    let output = Rect::new(0, 30, 1000, 770);
    let mut bounds = Rect::new(-400, -500, 300, 200);
    adjust_bounds_to_ensure_minimum_visibility(output, &mut bounds, Rect::default(), true);
    assert_eq!(bounds, Rect::new(-270, 30, 300, 200));
    let mut bounds = Rect::new(999, 790, 500, 500);
    adjust_bounds_to_ensure_minimum_visibility(
        output,
        &mut bounds,
        Rect::new(0, 30, 1000, 300),
        false,
    );
    assert_eq!(bounds, Rect::new(970, 300, 500, 500));
    let mut bounds = Rect::new(-50, 0, 1200, 900);
    adjust_bounds_smaller_than(output.size(), &mut bounds);
    assert_eq!(bounds, Rect::new(-50, 0, 1000, 770));
    adjust_bounds_to_fit(output, &mut bounds);
    assert_eq!(bounds, output);
}
#[test]
fn original_exclusive_zones_no_stack_largest_wins_and_change_detection() {
    let output = Rect::new(0, 0, 1920, 1080);
    let mut zones = ExclusiveZones::default();
    assert!(zones.is_empty());
    assert_eq!(zones.apply(output), output);
    assert!(!zones.set(0, ScreenEdge::Top, 30, "", false));
    assert!(zones.set(1, ScreenEdge::Top, 30, "", false));
    assert!(zones.set(2, ScreenEdge::Bottom, 70, "", false));
    assert_eq!(zones.apply(output), Rect::new(0, 30, 1920, 980));
    assert!(zones.set(3, ScreenEdge::Top, 50, "", false));
    assert_eq!(zones.apply(output), Rect::new(0, 50, 1920, 960));
    assert!(!zones.set(3, ScreenEdge::Top, 50, "", false));
    assert!(zones.set(3, ScreenEdge::Top, 0, "", false));
    assert_eq!(zones.apply(output), Rect::new(0, 30, 1920, 980));
    assert!(zones.set(1, ScreenEdge::Top, 2000, "", false));
    assert_eq!(zones.apply(output), output);
}
#[test]
fn original_exclusive_zones_output_scope_and_yield_to_maximize() {
    let output = Rect::new(0, 0, 1920, 1080);
    let mut zones = ExclusiveZones::default();
    zones.set(1, ScreenEdge::Top, 30, "", false);
    assert!(!zones.has_yielding_zone());
    zones.set(2, ScreenEdge::Bottom, 70, "", true);
    assert!(zones.has_yielding_zone());
    assert_eq!(
        zones.apply_output(output, "", true, false),
        Rect::new(0, 30, 1920, 980)
    );
    assert_eq!(
        zones.apply_output(output, "", true, true),
        Rect::new(0, 30, 1920, 1050)
    );
    assert!(zones.set(2, ScreenEdge::Bottom, 70, "", false));
    assert_eq!(
        zones.apply_output(output, "", true, true),
        Rect::new(0, 30, 1920, 980)
    );
    zones.clear(2);
    zones.set(3, ScreenEdge::Bottom, 60, "DP-2", false);
    assert_eq!(
        zones.apply_output(output, "eDP-1", true, false),
        Rect::new(0, 30, 1920, 1050)
    );
    assert_eq!(
        zones.apply_output(output, "DP-2", false, false),
        Rect::new(0, 0, 1920, 1020)
    );
    zones.clear(1);
    zones.clear(3);
    assert!(zones.is_empty());
}
#[test]
fn original_stacking_role_order_and_cover_policy() {
    let behavior = PanelBehavior::StayAbove;
    let order = [
        WindowRole::Desktop,
        WindowRole::Normal,
        WindowRole::Launchpad,
        WindowRole::Dock,
        WindowRole::Notification,
        WindowRole::Osd,
        WindowRole::Capture,
    ];
    for pair in order.windows(2) {
        assert!(layer_for_role(pair[0], behavior) < layer_for_role(pair[1], behavior));
    }
    assert!(
        layer_for_role(WindowRole::Panel, behavior)
            < layer_for_role(WindowRole::Launchpad, behavior)
    );
    assert_eq!(
        layer_for_role(WindowRole::Panel, PanelBehavior::WindowsCanCover),
        StackingLayer::Normal
    );
    assert_eq!(
        layer_for_role(WindowRole::Dock, PanelBehavior::WindowsCanCover),
        StackingLayer::Normal
    );
}
#[test]
fn original_snap_edge_tolerances_half_bounds_and_state_payloads() {
    let output = Rect::new(0, 0, 1000, 800);
    assert_eq!(non_snap_area(output, output), Rect::new(32, 8, 936, 792));
    let with_left_dock = Rect::new(60, 0, 940, 800);
    assert_eq!(
        non_snap_area(with_left_dock, output),
        Rect::new(60, 8, 908, 792)
    );
    for (x, y, expect) in [
        (20., 400., SnapType::Primary),
        (980., 400., SnapType::Secondary),
        (500., 4., SnapType::Maximize),
        (500., 400., SnapType::None),
        (4., 2., SnapType::Primary),
    ] {
        assert_eq!(snap_type_at(PointF::new(x, y), output, output), expect);
    }
    assert_eq!(
        snap_bounds(SnapType::Primary, output),
        Rect::new(0, 0, 500, 800)
    );
    assert_eq!(
        snap_bounds(SnapType::Secondary, output),
        Rect::new(500, 0, 500, 800)
    );
    assert_eq!(
        SnapType::Primary.state_type(),
        WindowStateType::PrimarySnapped
    );
    assert_eq!(snap_bounds(SnapType::Maximize, output), output);
    assert!(can_snap_size(Size::new(500, 800), output));
    assert!(!can_snap_size(Size::new(501, 800), output));
    assert!(are_bounds_valid_snapped_bounds(
        WindowStateType::PrimarySnapped,
        Rect::new(0, 0, 400, 800),
        output
    ));
    assert!(!are_bounds_valid_snapped_bounds(
        WindowStateType::SecondarySnapped,
        Rect::new(0, 0, 400, 800),
        output
    ));
    assert_eq!(WmEvent::SetBounds(output), WmEvent::SetBounds(output));
}
