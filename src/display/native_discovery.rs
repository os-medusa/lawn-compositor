// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Native branch of DisplayRuntime::discover/initialize, using existing
//! drm-rs mode and connector discovery rather than a second KMS probe.
use super::{
    display_identity::DisplayIdentity,
    display_manager::DisplayManager,
    display_runtime::{connector_topology, finish_discovery, install_initial, virtual_snapshot},
    display_types::{
        DisplayCapability, DisplayConnectionType, DisplayMode, DisplaySnapshot, HardwareSnapshot,
        OutputColorSettings,
    },
    edid::parse_edid,
};
use crate::{
    backend::drm::{drm_output_discovery::NativeOutputConfig, drm_selection::refresh_rate},
    compositor::{
        output::{Output, Subpixel},
        sub_surface::SurfaceHierarchy,
    },
    input::input_manager::InputManager,
};
use drm_ffi::{DRM_MODE_TYPE_PREFERRED, drm_mode_modeinfo};
use lawn_toolkit::base::geometry::Size;
use smithay::reexports::drm::control::{Mode, connector::SubPixel};
use std::{fs, path::Path};

/// Source backend native device and selected output metadata. HDR capability
/// and active state come from the initialized renderer/output, not EDID alone.
pub struct NativeOutputDescription<'a> {
    pub config: &'a NativeOutputConfig,
    pub device_key: &'a str,
    pub device_path: &'a str,
    pub driver_name: &'a str,
    pub foreign_renderer: bool,
    pub supports_hdr: bool,
    pub hdr_active: bool,
    pub requested_reference_white: i32,
}

/// Original DrmBackend::deviceKey, with a caller-provided sysfs root for the
/// deterministic tests. Production uses /sys/class/drm.
pub fn device_key_in(sysfs_class_drm: &Path, device_path: &str) -> String {
    let Some(name) = Path::new(device_path).file_name() else {
        return device_path.to_owned();
    };
    fs::canonicalize(sysfs_class_drm.join(name).join("device"))
        .ok()
        .and_then(|path| path.to_str().map(str::to_owned))
        .filter(|key| !key.is_empty())
        .unwrap_or_else(|| device_path.to_owned())
}
pub fn device_key(device_path: &str) -> String {
    device_key_in(Path::new("/sys/class/drm"), device_path)
}

fn native_mode(mode: Mode) -> DisplayMode {
    let raw: drm_mode_modeinfo = mode.into();
    DisplayMode {
        pixel_size: Size::new(i32::from(raw.hdisplay), i32::from(raw.vdisplay)),
        refresh_millihz: (refresh_rate(mode) * 1000.).round() as i32,
        pixel_clock_khz: raw.clock as i32,
        horizontal_total: i32::from(raw.htotal),
        vertical_total: i32::from(raw.vtotal),
        flags: raw.flags,
        name: raw
            .name
            .iter()
            .take_while(|&&byte| byte != 0)
            .map(|&byte| char::from(byte as u8))
            .collect(),
        preferred: raw.type_ & DRM_MODE_TYPE_PREFERRED != 0,
    }
}

pub fn populate_output_model(output: &NativeOutputDescription<'_>, model: &mut Output) {
    let config = output.config;
    let mode = native_mode(config.mode);
    model.pixel_size = mode.pixel_size;
    model.physical_size_mm = config.physical_size_mm;
    model.subpixel = match config.subpixel {
        SubPixel::HorizontalRgb => Subpixel::HorizontalRgb,
        SubPixel::HorizontalBgr => Subpixel::HorizontalBgr,
        SubPixel::VerticalRgb => Subpixel::VerticalRgb,
        SubPixel::VerticalBgr => Subpixel::VerticalBgr,
        SubPixel::None => Subpixel::None,
        _ => Subpixel::Unknown,
    };
    model.name = if output.foreign_renderer {
        let basename = Path::new(output.device_path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        format!("{basename}-{}", config.name)
    } else {
        config.name.clone()
    };
    model.model = config.name.clone();
    model.refresh_milli_hz = mode.refresh_millihz;
}

fn is_internal(connector: &str) -> bool {
    let connector = connector.to_ascii_lowercase();
    ["edp", "lvds", "dsi"]
        .iter()
        .any(|prefix| connector.starts_with(prefix))
}
fn native_snapshot(model: &Output, output: &NativeOutputDescription<'_>) -> DisplaySnapshot {
    let config = output.config;
    let mode = native_mode(config.mode);
    let modes: Vec<_> = config.modes.iter().copied().map(native_mode).collect();
    let native = modes
        .iter()
        .find(|candidate| candidate.preferred)
        .cloned()
        .unwrap_or_else(|| mode.clone());
    let edid = parse_edid(&config.edid);
    let (base_connector_key, path_topology) = connector_topology(&config.port_path);
    let mut capabilities = DisplayCapability::Scale
        | DisplayCapability::Rotation
        | DisplayCapability::SoftwareMirror
        | DisplayCapability::Power
        | DisplayCapability::ColorTransform;
    if output.supports_hdr {
        capabilities = capabilities | DisplayCapability::HighDynamicRange;
    }
    DisplaySnapshot {
        persistent_key: format!("session:{}", model.model),
        port_key: format!("{}/{}", output.device_key, config.port_path),
        edid_key: edid.key,
        connector_name: model.name.clone(),
        device_path: output.device_path.into(),
        base_connector_key,
        path_topology,
        make: if edid.make.is_empty() {
            model.make.clone()
        } else {
            edid.make
        },
        model: if edid.model.is_empty() {
            model.model.clone()
        } else {
            edid.model
        },
        physical_size_mm: model.physical_size_mm,
        connection_type: if matches!(output.driver_name, "virtio_gpu" | "vmwgfx" | "qxl" | "vkms") {
            DisplayConnectionType::Virtual
        } else if is_internal(&config.name) {
            DisplayConnectionType::Internal
        } else {
            DisplayConnectionType::External
        },
        capabilities,
        modes,
        current_mode: Some(mode),
        native_mode: Some(native),
        color: OutputColorSettings {
            hdr: output.hdr_active,
            reference_white: output.requested_reference_white,
        },
        ..DisplaySnapshot::default()
    }
}

pub fn discover_native(
    models: &mut [Output],
    outputs: &[NativeOutputDescription<'_>],
    instance: &str,
    generation: u64,
    identity: &mut DisplayIdentity,
) -> HardwareSnapshot {
    let physical = models
        .iter()
        .enumerate()
        .map(|(index, model)| {
            outputs.get(index).map_or_else(
                || virtual_snapshot(model),
                |output| native_snapshot(model, output),
            )
        })
        .collect();
    finish_discovery(models, instance, generation, identity, physical)
}

pub fn initialize_native(
    manager: &DisplayManager,
    models: &mut [Output],
    outputs: &[NativeOutputDescription<'_>],
    instance: &str,
    persistent_keys: &[String],
    compositor: &mut SurfaceHierarchy,
    input: &InputManager,
) -> bool {
    let mut identity = DisplayIdentity::default();
    identity.remember_persistent_keys(persistent_keys);
    let snapshot = discover_native(models, outputs, instance, 1, &mut identity);
    install_initial(manager, models, snapshot, instance, compositor, input)
}
