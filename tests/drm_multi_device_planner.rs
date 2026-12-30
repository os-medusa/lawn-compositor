// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/drm_gpu_display_manager_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_compositor::backend::drm::drm_multi_device_planner::*;
use lawn_toolkit::base::geometry::Size;
use std::cell::{Cell, RefCell};

fn transaction<'a>(
    key: &str,
    test: impl FnMut() -> bool + 'a,
    commit: impl FnMut() -> bool + 'a,
    rollback: impl FnMut() -> bool + 'a,
) -> DrmDeviceTransaction<'a> {
    DrmDeviceTransaction {
        device_key: key.into(),
        test: Some(Box::new(test)),
        commit: Some(Box::new(commit)),
        rollback: Some(Box::new(rollback)),
    }
}
#[test]
fn rolls_back_prior_device_on_partial_commit_failure() {
    let commits = Cell::new(0);
    let rollbacks = Cell::new(0);
    let mut devices = [
        transaction(
            "card0",
            || true,
            || {
                commits.set(commits.get() + 1);
                true
            },
            || {
                rollbacks.set(rollbacks.get() + 1);
                true
            },
        ),
        transaction("card1", || true, || false, || true),
    ];
    let r = DrmMultiDeviceCommitCoordinator::run(&mut devices, 4, Some(&mut || 4));
    assert!(!r.succeeded);
    assert!(r.rolled_back);
    assert_eq!(r.failed_device, "card1");
    assert_eq!(commits.get(), 1);
    assert_eq!(rollbacks.get(), 1);
}
#[test]
fn generation_change_between_test_and_commit_cancels() {
    let generation = Cell::new(8);
    let mut devices = [transaction(
        "card0",
        || {
            generation.set(9);
            true
        },
        || panic!("commit after invalidation"),
        || true,
    )];
    let r = DrmMultiDeviceCommitCoordinator::run(&mut devices, 8, Some(&mut || generation.get()));
    assert!(!r.succeeded);
    assert!(!r.rolled_back);
    assert_eq!(r.failed_device, "card0");
}
#[test]
fn chooses_original_bounded_transfer_preference() {
    let mut cap = CrossGpuCapabilities {
        dma_buf_import: true,
        gpu_copy: true,
        cpu_mappable: true,
        frame_pixels: 8_000_000,
        ..Default::default()
    };
    assert_eq!(
        choose_cross_gpu_transfer(&cap),
        CrossGpuTransfer::DmaBufImport
    );
    cap.same_device = true;
    assert_eq!(choose_cross_gpu_transfer(&cap), CrossGpuTransfer::Direct);
    cap.same_device = false;
    cap.dma_buf_import = false;
    assert_eq!(choose_cross_gpu_transfer(&cap), CrossGpuTransfer::GpuCopy);
    cap.gpu_copy = false;
    for pixels in [1280 * 720, 3840 * 2160, 1] {
        cap.frame_pixels = pixels;
        assert_eq!(choose_cross_gpu_transfer(&cap), CrossGpuTransfer::CpuCopy);
    }
    for pixels in [5120 * 2880, 0, -1] {
        cap.frame_pixels = pixels;
        assert_eq!(
            choose_cross_gpu_transfer(&cap),
            CrossGpuTransfer::Unavailable
        );
    }
    cap.frame_pixels = 1;
    cap.cpu_mappable = false;
    assert_eq!(
        choose_cross_gpu_transfer(&cap),
        CrossGpuTransfer::Unavailable
    );
}
fn tile(id: u32, column: i32) -> DrmTileSnapshot {
    DrmTileSnapshot {
        connector_id: id,
        group_id: "wall".into(),
        column,
        row: 0,
        columns: 2,
        rows: 1,
        tile_size: Size::new(1920, 2160),
    }
}
#[test]
fn groups_only_complete_tiled_monitors_and_clone_capability() {
    let grouped = group_drm_tiles(&[tile(11, 1), tile(10, 0)]).unwrap();
    assert_eq!(
        grouped,
        vec![DrmTiledMonitor {
            group_id: "wall".into(),
            combined_size: Size::new(3840, 2160),
            connectors: vec![10, 11]
        }]
    );
    assert!(group_drm_tiles(&[tile(10, 0)]).is_none());
    assert!(group_drm_tiles(&[tile(10, 0), tile(11, 0)]).is_none());
    assert!(group_drm_tiles(&[tile(10, 0), tile(11, 2)]).is_none());
    assert!(hardware_clone_eligible(
        "card0", "card0", "1080p60", "1080p60", 0b11, 0b10
    ));
    assert!(!hardware_clone_eligible(
        "card0", "card1", "1080p60", "1080p60", 0b11, 0b10
    ));
    assert!(!hardware_clone_eligible(
        "card0", "card0", "1080p60", "1080p50", 0b11, 0b10
    ));
    assert!(!hardware_clone_eligible(
        "card0", "card0", "1080p60", "1080p60", 1, 2
    ));
}
#[test]
fn group_order_mismatch_ignored_untiled_and_dimension_overflow() {
    let mut other = tile(11, 1);
    other.tile_size = Size::new(1920, 1080);
    assert!(group_drm_tiles(&[tile(10, 0), other]).is_none());
    let mut a = tile(10, 0);
    let mut b = tile(11, 1);
    a.tile_size = Size::new(i32::MAX, 1);
    b.tile_size = a.tile_size;
    assert!(group_drm_tiles(&[a, b]).is_none());
    let mut z = tile(2, 0);
    z.group_id = "z".into();
    z.columns = 1;
    let mut a = tile(1, 0);
    a.group_id = "a".into();
    a.columns = 1;
    let result = group_drm_tiles(&[z, DrmTileSnapshot::default(), a]).unwrap();
    assert_eq!(
        result
            .iter()
            .map(|m| m.group_id.as_str())
            .collect::<Vec<_>>(),
        vec!["a", "z"]
    );
}
#[test]
fn device_test_failure_prevents_all_commits() {
    let commits = Cell::new(0);
    let commit = || {
        commits.set(commits.get() + 1);
        true
    };
    let mut devices = [
        transaction("card0", || true, commit, || false),
        transaction("card1", || false, commit, || false),
    ];
    let r = DrmMultiDeviceCommitCoordinator::run(&mut devices, 1, Some(&mut || 1));
    assert!(!r.succeeded);
    assert!(!r.rolled_back);
    assert_eq!(r.failed_device, "card1");
    assert_eq!(commits.get(), 0);
}
#[test]
fn rollback_failure_still_attempts_all_prior_devices_reverse_order() {
    let log = RefCell::new(Vec::new());
    let mut devices = [
        transaction(
            "card0",
            || true,
            || true,
            || {
                log.borrow_mut().push("card0");
                true
            },
        ),
        transaction(
            "card1",
            || true,
            || true,
            || {
                log.borrow_mut().push("card1");
                false
            },
        ),
        transaction("card2", || true, || false, || false),
    ];
    let r = DrmMultiDeviceCommitCoordinator::run(&mut devices, 1, Some(&mut || 1));
    assert!(!r.succeeded);
    assert!(!r.rolled_back);
    assert_eq!(&*log.borrow(), &["card1", "card0"]);
    assert!(r.message.contains("incomplete"));
}
#[test]
fn invalidation_during_last_commit_neither_reverses_the_applied_commit_nor_reports_success() {
    let generation = Cell::new(2);
    let rollback = Cell::new(0);
    let mut devices = [transaction(
        "card0",
        || true,
        || {
            generation.set(3);
            true
        },
        || {
            rollback.set(1);
            false
        },
    )];
    let r = DrmMultiDeviceCommitCoordinator::run(&mut devices, 2, Some(&mut || generation.get()));
    assert!(!r.succeeded);
    assert!(!r.rolled_back);
    assert_eq!(rollback.get(), 0);
    assert_eq!(r.failed_device, "card0");
}
#[test]
fn losing_authority_between_compensations_leaves_earlier_device_applied() {
    let generation = Cell::new(4);
    let restored = RefCell::new(Vec::new());
    let mut devices = [
        transaction(
            "card0",
            || true,
            || true,
            || {
                restored.borrow_mut().push("card0");
                true
            },
        ),
        transaction(
            "card1",
            || true,
            || true,
            || {
                restored.borrow_mut().push("card1");
                generation.set(5);
                true
            },
        ),
        transaction("card2", || true, || false, || false),
    ];
    let result =
        DrmMultiDeviceCommitCoordinator::run(&mut devices, 4, Some(&mut || generation.get()));
    assert_eq!(&*restored.borrow(), &["card1"]);
    assert!(!result.rolled_back && !result.succeeded);
    assert_eq!(result.failed_device, "card2");
}

#[test]
fn no_devices_missing_callbacks_and_success() {
    let empty = DrmMultiDeviceCommitCoordinator::run(&mut [], 2, Some(&mut || 2));
    assert_eq!(empty.message, "No DRM devices were supplied");
    let mut devices = [transaction("card0", || true, || true, || true)];
    assert!(!DrmMultiDeviceCommitCoordinator::run(&mut devices, 2, None).succeeded);
    assert!(DrmMultiDeviceCommitCoordinator::run(&mut devices, 2, Some(&mut || 2)).succeeded);
    devices[0].test = None;
    assert_eq!(
        DrmMultiDeviceCommitCoordinator::run(&mut devices, 2, Some(&mut || 2)).message,
        "A device test commit failed"
    );
    devices[0].test = Some(Box::new(|| true));
    devices[0].commit = None;
    assert_eq!(
        DrmMultiDeviceCommitCoordinator::run(&mut devices, 2, Some(&mut || 2)).message,
        "A device commit was rejected before any changes"
    );
}
