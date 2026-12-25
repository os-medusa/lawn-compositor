// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/display/display_layout_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_compositor::display::{
    display_layout::{MAXIMUM_COORDINATE, PREFERRED_MINIMUM_SHARED_EDGE, resolve},
    display_types::{DisplayErrorCode, DisplayId, DisplayPlacement, LayoutEdge},
};
use lawn_toolkit::base::geometry::{Point, Rect, Size};
use std::collections::BTreeMap;
fn id(value: &str) -> DisplayId {
    DisplayId::new(value)
}
fn placement(display: &str, parent: &str, edge: LayoutEdge, offset: i32) -> DisplayPlacement {
    DisplayPlacement {
        display: id(display),
        parent: id(parent),
        edge,
        offset,
    }
}
fn sizes(values: &[(&str, i32, i32)]) -> BTreeMap<DisplayId, Size> {
    values
        .iter()
        .map(|(id_name, w, h)| (id(id_name), Size::new(*w, *h)))
        .collect()
}
#[test]
fn source_negative_coordinates_normalize_shared_edge() {
    let sizes = sizes(&[("internal", 100, 80), ("left", 60, 120), ("top", 50, 50)]);
    let result = resolve(
        &id("internal"),
        &sizes,
        &[
            placement("left", "internal", LayoutEdge::Left, -1000),
            placement("top", "internal", LayoutEdge::Top, 80),
        ],
        PREFERRED_MINIMUM_SHARED_EDGE,
    );
    assert!(result.succeeded, "{}", result.error.message);
    assert_eq!(result.bounds[&id("internal")], Rect::new(0, 0, 100, 80));
    assert_eq!(result.bounds[&id("left")], Rect::new(-60, -88, 60, 120));
    assert_eq!(result.bounds[&id("top")], Rect::new(68, -50, 50, 50));
    assert_eq!(result.placements[0].offset, -88);
    assert_eq!(result.placements[1].offset, 68);
}
#[test]
fn source_reroots_same_adjacency_graph_at_new_primary() {
    let sizes = sizes(&[("a", 100, 100), ("b", 80, 60), ("c", 40, 40)]);
    let placements = [
        placement("b", "a", LayoutEdge::Right, 20),
        placement("c", "b", LayoutEdge::Bottom, 10),
    ];
    let a = resolve(&id("a"), &sizes, &placements, PREFERRED_MINIMUM_SHARED_EDGE);
    let b = resolve(&id("b"), &sizes, &placements, PREFERRED_MINIMUM_SHARED_EDGE);
    assert!(a.succeeded && b.succeeded);
    assert_eq!(b.bounds[&id("b")].top_left(), Point::new(0, 0));
    let translation = a.bounds[&id("b")].top_left();
    for key in sizes.keys() {
        assert_eq!(
            b.bounds[key].top_left(),
            a.bounds[key].top_left() - translation
        );
    }
}
#[test]
fn source_rejects_disconnected_cycles_missing_ids_overlap() {
    let sizes = sizes(&[("a", 100, 100), ("b", 100, 100), ("c", 100, 100)]);
    for placements in [
        [
            placement("b", "a", LayoutEdge::Right, 0),
            placement("a", "b", LayoutEdge::Left, 0),
        ],
        [
            placement("b", "missing", LayoutEdge::Right, 0),
            placement("c", "a", LayoutEdge::Left, 0),
        ],
        [
            placement("b", "a", LayoutEdge::Right, 0),
            placement("c", "a", LayoutEdge::Right, 0),
        ],
    ] {
        let result = resolve(&id("a"), &sizes, &placements, 32);
        assert!(!result.succeeded);
        assert_eq!(result.error.code, DisplayErrorCode::InvalidLayout);
        assert!(result.bounds.is_empty());
    }
}
#[test]
fn source_supports_single_display_and_rejects_geometry_outside_range() {
    let result = resolve(&id("only"), &sizes(&[("only", 1920, 1080)]), &[], 32);
    assert!(result.succeeded);
    assert_eq!(result.bounds[&id("only")], Rect::new(0, 0, 1920, 1080));
    let huge = sizes(&[("a", i32::MAX, i32::MAX), ("b", i32::MAX, i32::MAX)]);
    let result = resolve(
        &id("a"),
        &huge,
        &[placement("b", "a", LayoutEdge::Right, 0)],
        32,
    );
    assert_eq!(
        result.error.message,
        "The resolved layout is outside the supported range"
    );
    let normal = sizes(&[("a", 100, 100), ("b", 100, 100)]);
    let result = resolve(
        &id("a"),
        &normal,
        &[placement(
            "b",
            "a",
            LayoutEdge::Right,
            MAXIMUM_COORDINATE + 1,
        )],
        32,
    );
    assert_eq!(
        result.error.message,
        "A placement offset is outside the supported range"
    );
    assert!(!resolve(&id("a"), &normal, &[], -1).succeeded);
}
