// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/display/manager/configure_displays_task.h/.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    display_layout::{self, MAXIMUM_DISPLAY_COUNT, PREFERRED_MINIMUM_SHARED_EDGE},
    display_types::*,
};
use crate::compositor::output_scale::OutputScale;
use lawn_toolkit::base::geometry::{Rect, Size};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone, Debug, Default)]
pub struct ValidationResult {
    pub succeeded: bool,
    pub error: DisplayError,
    pub normalized: DisplayConfiguration,
    pub logical_bounds: BTreeMap<DisplayId, Rect>,
}
fn failure(code: DisplayErrorCode, message: &str, displays: Vec<DisplayId>) -> ValidationResult {
    ValidationResult {
        error: DisplayError {
            code,
            message: message.into(),
            affected_displays: displays,
        },
        ..Default::default()
    }
}
fn find_display<'a>(hardware: &'a HardwareSnapshot, id: &DisplayId) -> Option<&'a DisplaySnapshot> {
    hardware
        .displays
        .iter()
        .find(|display| &display.session_id == id)
}
pub fn validate_extended(
    hardware: &HardwareSnapshot,
    applied_revision: u64,
    requested: &DisplayConfiguration,
) -> ValidationResult {
    use DisplayErrorCode::*;
    if !hardware.is_valid() {
        return failure(Unavailable, "The hardware snapshot is unavailable", vec![]);
    }
    if requested.base.compositor_instance_id != hardware.compositor_instance_id
        || requested.base.topology_generation != hardware.topology_generation
        || requested.base.applied_revision != applied_revision
    {
        return failure(
            StaleConfiguration,
            "The configuration base is stale",
            vec![],
        );
    }
    if requested.displays.len() > MAXIMUM_DISPLAY_COUNT {
        return failure(
            InvalidLayout,
            "The configuration contains too many displays",
            vec![],
        );
    }
    let mut seen = BTreeSet::new();
    let mut enabled = BTreeSet::new();
    let mut logical_sizes: BTreeMap<DisplayId, Size> = BTreeMap::new();
    for request in &requested.displays {
        let Some(display) =
            find_display(hardware, &request.display).filter(|_| !seen.contains(&request.display))
        else {
            return failure(
                UnknownOutput,
                "The configuration contains an unknown or duplicate display",
                vec![request.display.clone()],
            );
        };
        if request.color.is_some_and(|color| !color.is_valid()) {
            return failure(
                UnsupportedProperty,
                "SDR reference white must be in the range 80..400 cd/m2",
                vec![request.display.clone()],
            );
        }
        seen.insert(request.display.clone());
        if !request.enabled {
            continue;
        }
        enabled.insert(request.display.clone());
        if !request.mode.is_valid()
            || !display
                .modes
                .iter()
                .any(|mode| mode.stable_key() == request.mode.stable_key())
        {
            return failure(
                UnsupportedMode,
                "The requested mode is unavailable",
                vec![request.display.clone()],
            );
        }
        if request.scale.numerator() != OutputScale::DENOMINATOR
            && !display.capabilities.test_flag(DisplayCapability::Scale)
        {
            return failure(
                UnsupportedProperty,
                "The display does not support the requested scale",
                vec![request.display.clone()],
            );
        }
        if !request.rotation.is_valid() {
            return failure(
                UnsupportedProperty,
                "The requested rotation is unknown",
                vec![request.display.clone()],
            );
        }
        if request.rotation != DisplayRotation::Normal
            && !display.capabilities.test_flag(DisplayCapability::Rotation)
        {
            return failure(
                UnsupportedProperty,
                "The display does not support rotation",
                vec![request.display.clone()],
            );
        }
        let mut rotated = request.mode.pixel_size;
        if matches!(
            request.rotation,
            DisplayRotation::Rotate90 | DisplayRotation::Rotate270
        ) {
            rotated = rotated.transposed();
        }
        logical_sizes.insert(request.display.clone(), request.scale.logical_size(rotated));
    }
    if enabled.is_empty() {
        return failure(
            NoEnabledOutput,
            "At least one display must be enabled",
            vec![],
        );
    }
    if !enabled.contains(&requested.primary) {
        return failure(
            InvalidLayout,
            "The primary display must be enabled",
            vec![requested.primary.clone()],
        );
    }
    let mut mirror_destinations = BTreeSet::new();
    let mut mirror_members = BTreeSet::new();
    for group in &requested.mirror_groups {
        if group.len() < 2 || !enabled.contains(&group[0]) {
            return failure(
                InvalidLayout,
                "A mirror group needs an enabled source and destination",
                group.clone(),
            );
        }
        for (index, id) in group.iter().enumerate() {
            if find_display(hardware, id).is_none_or(|display| {
                !display
                    .capabilities
                    .test_flag(DisplayCapability::SoftwareMirror)
            }) || !enabled.contains(id)
                || mirror_members.contains(id)
            {
                return failure(
                    UnsupportedProperty,
                    "A mirror destination is unavailable or unsupported",
                    vec![id.clone()],
                );
            }
            mirror_members.insert(id.clone());
            if index > 0 {
                mirror_destinations.insert(id.clone());
                logical_sizes.remove(id);
            }
        }
    }
    if mirror_destinations.contains(&requested.primary) {
        return failure(
            InvalidLayout,
            "The primary display must be a mirror source",
            vec![requested.primary.clone()],
        );
    }
    for placement in &requested.placements {
        if !placement.edge.is_valid() {
            return failure(
                InvalidLayout,
                "A placement names an unknown edge",
                vec![placement.display.clone()],
            );
        }
    }
    let layout = display_layout::resolve(
        &requested.primary,
        &logical_sizes,
        &requested.placements,
        PREFERRED_MINIMUM_SHARED_EDGE,
    );
    if !layout.succeeded {
        return ValidationResult {
            error: layout.error,
            ..Default::default()
        };
    }
    let mut normalized = requested.clone();
    normalized.placements = layout.placements;
    ValidationResult {
        succeeded: true,
        error: DisplayError::default(),
        normalized,
        logical_bounds: layout.bounds,
    }
}
