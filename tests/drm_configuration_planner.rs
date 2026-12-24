// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/drm_gpu_display_manager_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_compositor::backend::drm::{drm_configuration_planner::*, drm_mode_fallback_planner::*};
fn route(connector_id: u32, possible_crtcs: u32, current_crtc_id: u32) -> DrmRouteCandidate {
    DrmRouteCandidate {
        connector_id,
        possible_crtcs,
        current_crtc_id,
        ..Default::default()
    }
}
fn enabled(connector_id: u32, mask: u32, crtc: u32, plane: u32) -> DrmRouteCandidate {
    DrmRouteCandidate {
        current_primary_plane_id: plane,
        was_enabled: true,
        ..route(connector_id, mask, crtc)
    }
}
fn crtc(id: u32, index: i32, planes: &[u32]) -> DrmCrtcCandidate {
    DrmCrtcCandidate {
        crtc_id: id,
        index,
        primary_planes: planes.to_vec(),
    }
}
#[test]
fn backtracks_across_asymmetric_crtc_compatibility() {
    let routes = [route(10, 0b11, 100), route(20, 0b01, 0)];
    let crtcs = [crtc(100, 0, &[1000]), crtc(200, 1, &[2000])];
    let plan = DrmConfigurationPlanner::assign(&routes, &crtcs, 0).unwrap();
    assert_eq!(
        plan.iter().map(|r| r.crtc_id).collect::<Vec<_>>(),
        vec![200, 100]
    );
    assert_ne!(plan[0].primary_plane_id, plan[1].primary_plane_id);
}
#[test]
fn rejects_shared_or_insufficient_primary_planes() {
    let routes = [route(10, 0b11, 0), route(20, 0b11, 0)];
    let crtcs = [crtc(100, 0, &[1000]), crtc(200, 1, &[1000])];
    assert!(DrmConfigurationPlanner::assign(&routes, &crtcs, 0).is_none());
    assert_eq!(
        DrmConfigurationPlanner::assign_available(&routes, &crtcs, 0)
            .unwrap()
            .len(),
        1
    );
}
#[test]
fn overbooked_topology_prefers_existing_enabled_routes_and_planes() {
    let routes = [
        route(30, 0b11, 0),
        enabled(10, 0b11, 100, 1000),
        enabled(20, 0b11, 200, 2000),
    ];
    let crtcs = [crtc(100, 0, &[2000, 1000]), crtc(200, 1, &[1000, 2000])];
    assert!(DrmConfigurationPlanner::assign(&routes, &crtcs, 0).is_none());
    let plan = DrmConfigurationPlanner::assign_available(&routes, &crtcs, 0).unwrap();
    assert_eq!(
        plan,
        vec![
            DrmRouteAssignment {
                connector_id: 10,
                crtc_id: 100,
                crtc_index: 0,
                primary_plane_id: 1000
            },
            DrmRouteAssignment {
                connector_id: 20,
                crtc_id: 200,
                crtc_index: 1,
                primary_plane_id: 2000
            }
        ]
    );
    let next = DrmConfigurationPlanner::assign_available(&routes, &crtcs, 1).unwrap();
    assert_eq!(next.len(), 2);
    assert_ne!(next[0].primary_plane_id, plan[0].primary_plane_id);
}
#[test]
fn admits_reachable_connectors_despite_shared_and_missing_resources() {
    let routes = [
        enabled(10, 0b011, 100, 1000),
        route(20, 0b001, 0),
        route(30, 0b100, 0),
    ];
    let crtcs = [
        crtc(100, 0, &[1000, 2000]),
        crtc(200, 1, &[1000]),
        crtc(300, 2, &[]),
    ];
    let plan = DrmConfigurationPlanner::assign_available(&routes, &crtcs, 0).unwrap();
    assert_eq!(
        plan,
        vec![
            DrmRouteAssignment {
                connector_id: 10,
                crtc_id: 200,
                crtc_index: 1,
                primary_plane_id: 1000
            },
            DrmRouteAssignment {
                connector_id: 20,
                crtc_id: 100,
                crtc_index: 0,
                primary_plane_id: 2000
            }
        ]
    );
}
#[test]
fn enumerates_exact_alternatives_and_rejects_out_of_bound_indices() {
    let routes = [route(10, 0b11, 100), route(20, 0b11, 200)];
    let crtcs = [crtc(100, 0, &[1000]), crtc(200, 1, &[2000])];
    let first = DrmConfigurationPlanner::assign(&routes, &crtcs, 0).unwrap();
    let next = DrmConfigurationPlanner::assign(&routes, &crtcs, 1).unwrap();
    assert_eq!(first[0].crtc_id, 100);
    assert_eq!(next[0].crtc_id, 200);
    for alternative in [2, 8, -1] {
        assert!(DrmConfigurationPlanner::assign(&routes, &crtcs, alternative).is_none());
    }
    assert!(
        DrmConfigurationPlanner::assign(&[], &crtcs, 0)
            .unwrap()
            .is_empty()
    );
    assert!(DrmConfigurationPlanner::assign(&[], &crtcs, 1).is_none());
}
#[test]
fn resource_matching_matches_exhaustive_small_subset_oracle() {
    // Compare the exact maximum cardinality contract, not an approximate
    // matching. Shared primary planes make connector/CRTC-only matching wrong.
    let crtcs = [
        crtc(100, 0, &[1, 2]),
        crtc(200, 1, &[1]),
        crtc(300, 2, &[2, 3]),
    ];
    for a in 0..8 {
        for b in 0..8 {
            for c in 0..8 {
                let routes = [route(1, a, 0), route(2, b, 0), route(3, c, 0)];
                let mut best = 0;
                for subset in 0..8 {
                    let selected = routes
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| subset & (1 << i) != 0)
                        .map(|(_, r)| r.clone())
                        .collect::<Vec<_>>();
                    if DrmConfigurationPlanner::assign(&selected, &crtcs, 0).is_some() {
                        best = best.max(selected.len());
                    }
                }
                let plan = DrmConfigurationPlanner::assign_available(&routes, &crtcs, 0).unwrap();
                assert_eq!(plan.len(), best, "masks {a} {b} {c}");
            }
        }
    }
}
fn mode(
    key: &str,
    width: i32,
    height: i32,
    refresh_millihz: i32,
    pixel_clock_khz: i32,
    preferred: bool,
) -> DrmModeCandidate {
    DrmModeCandidate {
        key: key.into(),
        width,
        height,
        refresh_millihz,
        pixel_clock_khz,
        preferred,
    }
}
fn head(
    id: u32,
    name: &str,
    branch: &str,
    internal: bool,
    modes: Vec<DrmModeCandidate>,
) -> DrmFallbackHead {
    DrmFallbackHead {
        connector_id: id,
        connector_name: name.into(),
        base_connector_key: branch.into(),
        internal,
        modes,
    }
}
fn success() -> DrmFallbackTestResult {
    DrmFallbackTestResult {
        succeeded: true,
        message: "tested".into(),
        ..Default::default()
    }
}
#[test]
fn mst_fallback_downgrades_only_failed_branch_within_bound() {
    let heads = [
        head(
            10,
            "eDP-1",
            "internal",
            true,
            vec![
                mode("panel", 2560, 1600, 60000, 250000, true),
                mode("panel-low", 1280, 800, 60000, 90000, false),
            ],
        ),
        head(
            20,
            "DP-1-1",
            "DP-1",
            false,
            vec![
                mode("4k", 3840, 2160, 60000, 600000, true),
                mode("1080p", 1920, 1080, 60000, 148500, false),
            ],
        ),
        head(
            30,
            "HDMI-A-1",
            "HDMI-A-1",
            false,
            vec![
                mode("1440p", 2560, 1440, 60000, 241500, true),
                mode("720p", 1280, 720, 60000, 74250, false),
            ],
        ),
    ];
    let plan = DrmModeFallbackPlanner::choose(
        &heads,
        Some(&mut |modes| {
            if modes[1].pixel_clock_khz > 200000 {
                DrmFallbackTestResult {
                    failed_base_connector_keys: vec!["DP-1".into()],
                    message: "MST link bandwidth".into(),
                    ..Default::default()
                }
            } else {
                success()
            }
        }),
        4,
    )
    .unwrap();
    assert_eq!(
        plan.modes
            .iter()
            .map(|m| m.key.as_str())
            .collect::<Vec<_>>(),
        vec!["panel", "1080p", "1440p"]
    );
    assert_eq!(plan.downgraded_connectors, vec!["DP-1-1"]);
    assert_eq!(plan.attempts, 2);
}
#[test]
fn mode_fallback_order_preferred_area_refresh_key() {
    let heads = [head(
        1,
        "DP-1",
        "DP-1",
        false,
        vec![
            mode("z", 1920, 1080, 60000, 1, false),
            mode("a", 1920, 1080, 60000, 1, false),
            mode("fast", 1920, 1080, 144000, 1, false),
            mode("4k", 3840, 2160, 60000, 1, false),
            mode("preferred-low", 1280, 720, 60000, 1, true),
        ],
    )];
    let mut visited = Vec::new();
    assert!(
        DrmModeFallbackPlanner::choose(
            &heads,
            Some(&mut |modes| {
                visited.push(modes[0].key.clone());
                DrmFallbackTestResult::default()
            }),
            64
        )
        .is_none()
    );
    assert_eq!(visited, vec!["preferred-low", "4k", "fast", "a", "z"]);
}
#[test]
fn mode_fallback_obeys_attempt_bound_and_non_retryable_and_internal() {
    let heads = [
        head(
            1,
            "eDP",
            "eDP",
            true,
            vec![
                mode("internal", 1920, 1080, 60000, 1, true),
                mode("smaller", 1280, 720, 60000, 1, false),
            ],
        ),
        head(
            2,
            "DP",
            "DP",
            false,
            vec![
                mode("hi", 1920, 1080, 60000, 1, true),
                mode("lo", 1280, 720, 60000, 1, false),
            ],
        ),
    ];
    let mut calls = 0;
    assert!(
        DrmModeFallbackPlanner::choose(
            &heads,
            Some(&mut |_| {
                calls += 1;
                DrmFallbackTestResult::default()
            }),
            1
        )
        .is_none()
    );
    assert_eq!(calls, 1);
    calls = 0;
    assert!(
        DrmModeFallbackPlanner::choose(
            &heads,
            Some(&mut |_| {
                calls += 1;
                DrmFallbackTestResult {
                    retryable: false,
                    ..Default::default()
                }
            }),
            64
        )
        .is_none()
    );
    assert_eq!(calls, 1);
    calls = 0;
    assert!(
        DrmModeFallbackPlanner::choose(
            &heads,
            Some(&mut |modes| {
                calls += 1;
                assert_eq!(modes[0].key, "internal");
                DrmFallbackTestResult {
                    failed_base_connector_keys: vec!["eDP".into()],
                    ..Default::default()
                }
            }),
            64
        )
        .is_none()
    );
    assert_eq!(calls, 1);
    assert!(DrmModeFallbackPlanner::choose(&heads, None, 64).is_none());
}
