// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/drm_gpu_display_manager.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original multi-device test/commit/rollback, transfer choice and tiled
//! monitor grouping. The coordinator is invoked by output configuration;
//! it does not silently choose a different hardware topology.
use lawn_toolkit::base::geometry::Size;
use std::collections::{BTreeMap, BTreeSet};

pub struct DrmDeviceTransaction<'a> {
    pub device_key: String,
    pub test: Option<Box<dyn FnMut() -> bool + 'a>>,
    pub commit: Option<Box<dyn FnMut() -> bool + 'a>>,
    pub rollback: Option<Box<dyn FnMut() -> bool + 'a>>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrmMultiDeviceResult {
    pub succeeded: bool,
    pub rolled_back: bool,
    pub failed_device: String,
    pub message: String,
}

pub struct DrmMultiDeviceCommitCoordinator;
impl DrmMultiDeviceCommitCoordinator {
    pub fn run(
        devices: &mut [DrmDeviceTransaction<'_>],
        expected_generation: u64,
        current_generation: Option<&mut dyn FnMut() -> u64>,
    ) -> DrmMultiDeviceResult {
        let Some(current_generation) = current_generation.filter(|_| !devices.is_empty()) else {
            return DrmMultiDeviceResult {
                message: "No DRM devices were supplied".into(),
                ..Default::default()
            };
        };
        for device in devices.iter_mut() {
            let message = if current_generation() != expected_generation {
                "DRM topology changed during testing"
            } else if !device.test.as_mut().is_some_and(|test| test()) {
                "A device test commit failed"
            } else {
                continue;
            };
            return DrmMultiDeviceResult {
                failed_device: device.device_key.clone(),
                message: message.into(),
                ..Default::default()
            };
        }
        let invalidated = |device: &DrmDeviceTransaction<'_>| DrmMultiDeviceResult {
            failed_device: device.device_key.clone(),
            message: "DRM configuration authority changed; stale compensation not permitted".into(),
            ..Default::default()
        };
        for i in 0..devices.len() {
            if current_generation() != expected_generation {
                return invalidated(&devices[i]);
            }
            let applied = devices[i].commit.as_mut().is_some_and(|commit| commit());
            // Neither a positive native receipt nor a rejection grants
            // permission for another modeset after a reentrant transition.
            if current_generation() != expected_generation {
                return invalidated(&devices[i]);
            }
            if applied {
                continue;
            }
            let mut restored = i != 0;
            for previous in devices[..i].iter_mut().rev() {
                if current_generation() != expected_generation {
                    return invalidated(&devices[i]);
                }
                // Rejection on one device does not prevent compensation on
                // another *while* the issuing generation remains current.
                restored &= previous
                    .rollback
                    .as_mut()
                    .is_some_and(|rollback| rollback());
            }
            if current_generation() != expected_generation {
                return invalidated(&devices[i]);
            }
            let message = if i == 0 {
                "A device commit was rejected before any changes"
            } else if restored {
                "A device commit failed and prior devices were restored"
            } else {
                "A device commit failed and rollback was incomplete"
            };
            return DrmMultiDeviceResult {
                succeeded: false,
                rolled_back: restored,
                failed_device: devices[i].device_key.clone(),
                message: message.into(),
            };
        }
        DrmMultiDeviceResult {
            succeeded: true,
            ..Default::default()
        }
    }
}

pub const MAXIMUM_CPU_COPY_PIXELS: i64 = 3840 * 2160;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CrossGpuTransfer {
    Direct,
    DmaBufImport,
    GpuCopy,
    CpuCopy,
    Unavailable,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CrossGpuCapabilities {
    pub same_device: bool,
    pub dma_buf_import: bool,
    pub gpu_copy: bool,
    pub cpu_mappable: bool,
    pub frame_pixels: i64,
}
pub fn choose_cross_gpu_transfer(capabilities: &CrossGpuCapabilities) -> CrossGpuTransfer {
    if capabilities.same_device {
        CrossGpuTransfer::Direct
    } else if capabilities.dma_buf_import {
        CrossGpuTransfer::DmaBufImport
    } else if capabilities.gpu_copy {
        CrossGpuTransfer::GpuCopy
    } else if capabilities.cpu_mappable
        && capabilities.frame_pixels > 0
        && capabilities.frame_pixels <= MAXIMUM_CPU_COPY_PIXELS
    {
        CrossGpuTransfer::CpuCopy
    } else {
        CrossGpuTransfer::Unavailable
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DrmTileSnapshot {
    pub connector_id: u32,
    pub group_id: String,
    pub column: i32,
    pub row: i32,
    pub columns: i32,
    pub rows: i32,
    pub tile_size: Size,
}
impl Default for DrmTileSnapshot {
    fn default() -> Self {
        Self {
            connector_id: 0,
            group_id: String::new(),
            column: 0,
            row: 0,
            columns: 1,
            rows: 1,
            tile_size: Size::default(),
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct DrmTiledMonitor {
    pub group_id: String,
    pub combined_size: Size,
    pub connectors: Vec<u32>,
}
pub fn group_drm_tiles(tiles: &[DrmTileSnapshot]) -> Option<Vec<DrmTiledMonitor>> {
    let mut groups: BTreeMap<&str, Vec<&DrmTileSnapshot>> = BTreeMap::new();
    for tile in tiles {
        if !tile.group_id.is_empty() {
            groups.entry(&tile.group_id).or_default().push(tile);
        }
    }
    let mut result = Vec::new();
    for (key, mut group) in groups {
        let first = group[0];
        if first.columns < 1
            || first.rows < 1
            || first.tile_size.is_empty()
            || i64::try_from(group.len()).ok()? != i64::from(first.columns) * i64::from(first.rows)
        {
            return None;
        }
        let mut positions = BTreeSet::new();
        for tile in &group {
            if tile.columns != first.columns
                || tile.rows != first.rows
                || tile.tile_size != first.tile_size
                || tile.column < 0
                || tile.column >= tile.columns
                || tile.row < 0
                || tile.row >= tile.rows
            {
                return None;
            }
            positions.insert((tile.row, tile.column));
        }
        if positions.len() != group.len() {
            return None;
        }
        group.sort_by_key(|tile| (tile.row, tile.column));
        result.push(DrmTiledMonitor {
            group_id: key.into(),
            combined_size: Size::new(
                first.tile_size.width.checked_mul(first.columns)?,
                first.tile_size.height.checked_mul(first.rows)?,
            ),
            connectors: group.into_iter().map(|tile| tile.connector_id).collect(),
        });
    }
    Some(result)
}

pub fn hardware_clone_eligible(
    first_device: &str,
    second_device: &str,
    first_mode: &str,
    second_mode: &str,
    first_possible_crtcs: u32,
    second_possible_crtcs: u32,
) -> bool {
    !first_device.is_empty()
        && first_device == second_device
        && !first_mode.is_empty()
        && first_mode == second_mode
        && first_possible_crtcs & second_possible_crtcs != 0
}
