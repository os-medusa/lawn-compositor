// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! The virtual-output branch of DisplayRuntime::discover and initialize.
//! Native DRM discovery and reconfiguration remain separate source slices.
use super::{
    display_identity::DisplayIdentity,
    display_manager::DisplayManager,
    display_types::{
        AppliedConfiguration, DisplayCapability, DisplayConnectionType, DisplayId, DisplayMode,
        DisplayPlacement, DisplaySnapshot, HardwareSnapshot, LayoutEdge, LogicalDisplay,
    },
};
use crate::{
    compositor::{
        output::{Output, OutputView},
        sub_surface::SurfaceHierarchy,
    },
    input::input_manager::InputManager,
};
use lawn_toolkit::base::geometry::{Rect, Size};

fn virtual_mode(size: Size, refresh: i32, preferred: bool) -> DisplayMode {
    DisplayMode {
        pixel_size: size,
        refresh_millihz: refresh,
        pixel_clock_khz: size.width * size.height * 60 / 1000,
        horizontal_total: size.width,
        vertical_total: size.height,
        name: format!("{}x{}@{}", size.width, size.height, refresh),
        preferred,
        ..DisplayMode::default()
    }
}

pub(super) fn connector_topology(route: &str) -> (String, Vec<String>) {
    let path: Vec<_> = route.split('-').map(str::to_owned).collect();
    let base = if path.len() > 2 && path[0].eq_ignore_ascii_case("DP") {
        format!("{}-{}", path[0], path[1])
    } else {
        route.to_owned()
    };
    (base, path)
}
pub(super) fn virtual_snapshot(model: &Output) -> DisplaySnapshot {
    let mode = virtual_mode(model.pixel_size, model.refresh_milli_hz, model.preferred);
    let mut modes = vec![mode.clone()];
    for size in [Size::new(1600, 900), Size::new(1280, 720)] {
        // Source copies the current mode including its refresh, but the
        // name for alternatives is always @60000.
        let mut alternative = virtual_mode(size, mode.refresh_millihz, false);
        alternative.name = format!("{}x{}@60000", size.width, size.height);
        if alternative.stable_key() != mode.stable_key() {
            modes.push(alternative);
        }
    }
    let (base_connector_key, connector_path) = connector_topology(&model.name);
    DisplaySnapshot {
        persistent_key: format!("session:{}", model.model),
        port_key: format!("virtual/{}", model.name),
        connector_name: model.name.clone(),
        device_path: "virtual".into(),
        base_connector_key,
        path_topology: connector_path,
        make: model.make.clone(),
        model: model.model.clone(),
        physical_size_mm: model.physical_size_mm,
        connection_type: DisplayConnectionType::Virtual,
        capabilities: DisplayCapability::Scale
            | DisplayCapability::Rotation
            | DisplayCapability::SoftwareMirror
            | DisplayCapability::Power,
        modes,
        current_mode: Some(mode.clone()),
        native_mode: Some(mode),
        ..DisplaySnapshot::default()
    }
}
pub fn discover_virtual(
    models: &mut [Output],
    instance: &str,
    generation: u64,
    identity: &mut DisplayIdentity,
) -> HardwareSnapshot {
    let physical_displays = models.iter().map(virtual_snapshot).collect();
    finish_discovery(models, instance, generation, identity, physical_displays)
}
pub(super) fn finish_discovery(
    models: &mut [Output],
    instance: &str,
    generation: u64,
    identity: &mut DisplayIdentity,
    mut physical_displays: Vec<DisplaySnapshot>,
) -> HardwareSnapshot {
    identity.assign(&mut physical_displays);
    for model in models {
        if let Some(physical) = physical_displays
            .iter()
            .find(|physical| physical.connector_name == model.name)
        {
            model.display_id = physical.session_id.value().to_owned();
        }
    }
    HardwareSnapshot {
        compositor_instance_id: instance.into(),
        seat_id: "seat0".into(),
        topology_generation: generation,
        displays: physical_displays,
    }
}

/// Source initialize, for the no-DRM branch. Preferences are provided by
/// the caller so tests need not read the user's desktop configuration.
pub fn initialize_virtual(
    manager: &DisplayManager,
    models: &mut [Output],
    instance: &str,
    persistent_keys: &[String],
    compositor: &mut SurfaceHierarchy,
    input: &InputManager,
) -> bool {
    let mut identity = DisplayIdentity::default();
    identity.remember_persistent_keys(persistent_keys);
    let snapshot = discover_virtual(models, instance, 1, &mut identity);
    install_initial(manager, models, snapshot, instance, compositor, input)
}
pub(super) fn install_initial(
    manager: &DisplayManager,
    models: &[Output],
    snapshot: HardwareSnapshot,
    instance: &str,
    compositor: &mut SurfaceHierarchy,
    input: &InputManager,
) -> bool {
    if !manager.install_hardware(snapshot, None) {
        return false;
    }
    let mut views = Vec::with_capacity(models.len());
    let mut logical_displays = Vec::with_capacity(models.len());
    let mut topology = Vec::with_capacity(models.len());
    for (index, model) in models.iter().enumerate() {
        let id = DisplayId::new(&model.display_id);
        let bounds = model.logical_bounds();
        logical_displays.push(LogicalDisplay {
            destinations: vec![id.clone()],
            id,
            wayland_name: model.name.clone(),
            bounds,
            work_area: bounds,
            scale: model.scale,
            primary: index == 0,
            ..LogicalDisplay::default()
        });
        views.push(OutputView {
            id: model.display_id.clone(),
            bounds,
            scale: model.scale,
            wayland_name: model.name.clone(),
        });
        topology.push(bounds);
    }
    let placements = logical_displays
        .windows(2)
        .map(|pair| DisplayPlacement {
            display: pair[1].id.clone(),
            parent: pair[0].id.clone(),
            edge: LayoutEdge::Right,
            offset: 0,
        })
        .collect();
    let applied = AppliedConfiguration {
        compositor_instance_id: instance.into(),
        topology_generation: 1,
        revision: manager.applied().map_or(1, |applied| applied.revision + 1),
        physical_displays: manager.hardware().expect("installed hardware").displays,
        logical_displays,
        placements,
    };
    // Preserve source order: publish the snapshot before informing the
    // compositor and input manager of the same logical display topology.
    manager.install_applied(applied, None);
    compositor.set_output_views(views);
    input.set_topology(
        compositor,
        &topology,
        topology.first().copied().unwrap_or(Rect::default()),
    );
    true
}
