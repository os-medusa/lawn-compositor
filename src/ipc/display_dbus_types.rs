// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/display/cros_display_config.h/.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
//! The source structs are D-Bus tuples. Native zvariant tuple support is used
//! rather than custom signature/marshalling code. Keep legacy field order.
use crate::{
    compositor::output_scale::OutputScale,
    display::{
        display_configuration_controller::DisplayConfigurationController,
        display_manager::DisplayManager,
        display_types as native,
        hdr_state::{HdrOutputState, HdrStatus},
        recommended_scale::recommended_scale,
    },
};
use lawn_toolkit::base::geometry::Size;
pub type Mode = (i32, i32, i32, i32, i32, i32, u32, bool, bool, String);
pub type RequestedMode = (i32, i32, i32, i32, i32, i32, u32, bool, String);
pub type PhysicalDisplay = (
    String,
    String,
    String,
    String,
    String,
    String,
    String,
    Vec<String>,
    String,
    String,
    i32,
    i32,
    u32,
    u32,
    u32,
    Vec<Mode>,
);
pub type LogicalDisplay = (
    String,
    String,
    Vec<String>,
    i32,
    i32,
    i32,
    i32,
    i32,
    i32,
    i32,
    i32,
    u32,
    u32,
    bool,
);
/// Existing logical wire row, qualified as resting work area, plus the
/// actual live output object's opaque compositor-scoped incarnation.
pub type UsableOutput = (u64, LogicalDisplay);
/// Instance, seat, geometry revision, topology generation, applied revision,
/// availability, rows. Unavailable uses empty correlation/rows; true empty
/// is available with no outputs. Never a configuration request or authority.
pub type UsableGeometry = (String, String, u64, u64, u64, bool, Vec<UsableOutput>);
pub type DisplayRequest = (String, bool, RequestedMode, u32, u32);
pub type Placement = (String, String, u32, i32);
pub type HdrState = (String, bool, bool, bool, String, String);
pub type MirrorGroups = Vec<Vec<String>>;
pub type Configuration = (
    String,
    u64,
    u64,
    Vec<DisplayRequest>,
    String,
    Vec<Placement>,
    MirrorGroups,
);
pub type State = (
    String,
    String,
    u64,
    u64,
    Vec<PhysicalDisplay>,
    Vec<LogicalDisplay>,
    Vec<Placement>,
    String,
    u64,
);
pub type OperationFinished = (String, bool, bool, u32, String, Vec<String>, u64, u64);
pub type PreviewChanged = (String, u64, u64, u64);
pub fn from_wire(configuration: Configuration) -> native::DisplayConfiguration {
    let (
        instance_id,
        topology_generation,
        applied_revision,
        displays,
        primary,
        placements,
        mirror_groups,
    ) = configuration;
    native::DisplayConfiguration {
        base: native::DisplayConfigurationBase {
            compositor_instance_id: instance_id,
            topology_generation,
            applied_revision,
        },
        primary: native::DisplayId::new(primary),
        displays: displays
            .into_iter()
            .map(
                |(
                    id,
                    enabled,
                    (
                        width,
                        height,
                        refresh_millihz,
                        pixel_clock_khz,
                        horizontal_total,
                        vertical_total,
                        flags,
                        preferred,
                        name,
                    ),
                    scale120,
                    rotation,
                )| native::DisplayRequest {
                    display: native::DisplayId::new(id),
                    enabled,
                    mode: native::DisplayMode {
                        pixel_size: Size::new(width, height),
                        refresh_millihz,
                        pixel_clock_khz,
                        horizontal_total,
                        vertical_total,
                        flags,
                        preferred,
                        name,
                    },
                    scale: OutputScale::from_numerator(scale120).unwrap_or_default(),
                    rotation: native::DisplayRotation::from_wire(rotation),
                    color: None,
                },
            )
            .collect(),
        placements: placements
            .into_iter()
            .map(|(display, parent, edge, offset)| native::DisplayPlacement {
                display: native::DisplayId::new(display),
                parent: native::DisplayId::new(parent),
                edge: native::LayoutEdge::from_wire(edge),
                offset,
            })
            .collect(),
        mirror_groups: mirror_groups
            .into_iter()
            .map(|group| group.into_iter().map(native::DisplayId::new).collect())
            .collect(),
        ..Default::default()
    }
}
pub fn physical_to_wire(displays: &[native::DisplaySnapshot]) -> Vec<PhysicalDisplay> {
    displays
        .iter()
        .map(|value| {
            let modes = value
                .modes
                .iter()
                .map(|mode| {
                    let current = value
                        .current_mode
                        .as_ref()
                        .is_some_and(|current| current.stable_key() == mode.stable_key());
                    (
                        mode.pixel_size.width,
                        mode.pixel_size.height,
                        mode.refresh_millihz,
                        mode.pixel_clock_khz,
                        mode.horizontal_total,
                        mode.vertical_total,
                        mode.flags,
                        mode.preferred,
                        current,
                        mode.name.clone(),
                    )
                })
                .collect();
            (
                value.session_id.value().into(),
                value.persistent_key.clone(),
                value.port_key.clone(),
                value.edid_key.clone(),
                value.connector_name.clone(),
                value.device_path.clone(),
                value.base_connector_key.clone(),
                value.path_topology.clone(),
                value.make.clone(),
                value.model.clone(),
                value.physical_size_mm.width,
                value.physical_size_mm.height,
                value.connection_type as u32,
                value.capabilities.to_int(),
                recommended_scale(value).numerator(),
                modes,
            )
        })
        .collect()
}
fn logical_row(value: &native::LogicalDisplay) -> LogicalDisplay {
    (
        value.id.value().into(),
        value.wayland_name.clone(),
        value
            .destinations
            .iter()
            .map(|id| id.value().to_string())
            .collect(),
        value.bounds.x(),
        value.bounds.y(),
        value.bounds.width(),
        value.bounds.height(),
        value.work_area.x(),
        value.work_area.y(),
        value.work_area.width(),
        value.work_area.height(),
        value.scale.numerator(),
        value.rotation.raw(),
        value.primary,
    )
}
pub fn logical_to_wire(displays: &[native::LogicalDisplay]) -> Vec<LogicalDisplay> {
    displays.iter().map(logical_row).collect()
}
pub(crate) fn usable_geometry_to_wire(
    snapshot: super::display_config_service::GeometrySnapshot,
) -> UsableGeometry {
    let Some(ready) = snapshot.ready else {
        return (
            String::new(),
            String::new(),
            snapshot.revision,
            0,
            0,
            false,
            vec![],
        );
    };
    let outputs = ready
        .outputs
        .iter()
        .map(|row| (row.output.incarnation(), logical_row(&row.logical)))
        .collect();
    (
        ready.instance,
        ready.seat,
        snapshot.revision,
        ready.topology_generation,
        ready.applied_revision,
        true,
        outputs,
    )
}
pub fn placements_to_wire(placements: &[native::DisplayPlacement]) -> Vec<Placement> {
    placements
        .iter()
        .map(|value| {
            (
                value.display.value().to_string(),
                value.parent.value().to_string(),
                value.edge.raw(),
                value.offset,
            )
        })
        .collect()
}
pub fn hdr_to_wire(id: &native::DisplayId, state: &HdrOutputState) -> HdrState {
    let status = match state.status {
        HdrStatus::Unsupported => "unsupported",
        HdrStatus::Off => "off",
        HdrStatus::Requested => "requested",
        HdrStatus::Active => "active",
        HdrStatus::Reverted => "reverted",
        HdrStatus::Failed => "failed",
    };
    (
        id.value().into(),
        state.supported,
        state.requested,
        state.active,
        status.into(),
        state.detail.clone(),
    )
}
pub fn get_state(manager: &DisplayManager, controller: &DisplayConfigurationController) -> State {
    let hardware = manager.hardware();
    let applied = manager.applied();
    let physical = applied
        .as_ref()
        .map(|applied| applied.physical_displays.as_slice())
        .or_else(|| {
            hardware
                .as_ref()
                .map(|hardware| hardware.displays.as_slice())
        })
        .unwrap_or(&[]);
    (
        hardware.as_ref().map_or(String::new(), |hardware| {
            hardware.compositor_instance_id.clone()
        }),
        hardware
            .as_ref()
            .map_or(String::new(), |hardware| hardware.seat_id.clone()),
        hardware
            .as_ref()
            .map_or(0, |hardware| hardware.topology_generation),
        applied.as_ref().map_or(0, |applied| applied.revision),
        physical_to_wire(physical),
        logical_to_wire(
            applied
                .as_ref()
                .map_or(&[] as &[_], |applied| applied.logical_displays.as_slice()),
        ),
        placements_to_wire(
            applied
                .as_ref()
                .map_or(&[] as &[_], |applied| applied.placements.as_slice()),
        ),
        controller.preview_token(),
        controller.preview_deadline_ms() as u64,
    )
}
pub fn operation_finished(
    manager: &DisplayManager,
    token: String,
    result: native::ConfigurationResult,
) -> OperationFinished {
    (
        token,
        result.succeeded,
        result.degraded,
        result.error.code as u32,
        result.error.message,
        result
            .error
            .affected_displays
            .into_iter()
            .map(|id| id.value().to_string())
            .collect(),
        manager
            .hardware()
            .map_or(0, |hardware| hardware.topology_generation),
        manager.applied().map_or(0, |applied| applied.revision),
    )
}
pub fn preview_changed(manager: &DisplayManager, token: String, deadline: i64) -> PreviewChanged {
    (
        token,
        deadline as u64,
        manager
            .hardware()
            .map_or(0, |hardware| hardware.topology_generation),
        manager.applied().map_or(0, |applied| applied.revision),
    )
}
