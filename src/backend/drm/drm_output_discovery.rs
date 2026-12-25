// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original DrmBackend::queryOutputs connector discovery and route preparation.
//! Use drm-rs resources, modes and encoder/connector queries, retaining the
//! original policy instead of selecting a different Smithay display model.
use super::{
    drm_configuration_planner::{DrmConfigurationPlanner, DrmCrtcCandidate, DrmRouteCandidate},
    drm_plane::{DrmPlane, enumerate_planes},
    drm_properties::DrmPropertyMap,
    drm_selection::{
        ConnectorInfo, connector_name, distinct_modes, is_desktop_output, refresh_rate, select_mode,
    },
    scanout_controller::ScanoutConfig,
};
use drm_ffi::{DRM_MODE_OBJECT_CONNECTOR, DRM_MODE_OBJECT_CRTC, DRM_PLANE_TYPE_PRIMARY};
use lawn_toolkit::base::geometry::Size;
use smithay::{
    backend::allocator::Fourcc,
    reexports::drm::control::{
        Device, Mode,
        connector::{State, SubPixel},
    },
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

#[derive(Clone, Debug)]
pub struct ConnectorSnapshot {
    pub info: ConnectorInfo,
    pub modes: Vec<Mode>,
    pub possible_crtcs: u32,
    pub current_crtc: u32,
    pub physical_size_mm: Size,
    pub subpixel: SubPixel,
    pub properties: DrmPropertyMap,
    pub edid: Vec<u8>,
    pub path: Vec<u8>,
}
#[derive(Clone, Debug)]
pub struct CrtcSnapshot {
    pub id: u32,
    /// Index in native drmModeRes, never the CRTC object ID.
    pub index: i32,
    pub properties: DrmPropertyMap,
}
#[derive(Clone, Debug, Default)]
pub struct DrmProbeSnapshot {
    pub connectors: Vec<ConnectorSnapshot>,
    pub crtcs: Vec<CrtcSnapshot>,
    pub planes: Vec<DrmPlane>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreviousOutput {
    pub connector_id: u32,
    pub crtc_id: u32,
    pub primary_plane_id: u32,
    pub enabled: bool,
    pub hdr_original_max_bpc: Option<u64>,
}

/// Read a single native DRM file. A non-readable resource list is a probe
/// failure, not an empty topology. As in the source, invalid individual
/// connector/encoder queries are skipped.
pub fn read_drm_snapshot(device: &impl Device) -> io::Result<DrmProbeSnapshot> {
    let resources = device.resource_handles()?;
    let mut connectors = Vec::new();
    for &handle in resources.connectors() {
        let Ok(connector) = device.get_connector(handle, true) else {
            continue;
        };
        let id = u32::from(handle);
        let properties = if connector.state() == State::Connected {
            DrmPropertyMap::from_object(device.as_fd(), id, DRM_MODE_OBJECT_CONNECTOR)
        } else {
            DrmPropertyMap::default()
        };
        let info = ConnectorInfo {
            id,
            interface: connector.interface(),
            type_id: connector.interface_id(),
            connection: connector.state(),
            mode_count: connector.modes().len(),
            non_desktop: properties.value("non-desktop") != 0,
        };
        let mut possible_crtcs = 0;
        let mut current_crtc = 0;
        let mut edid = Vec::new();
        let mut path = Vec::new();
        if is_desktop_output(&info) {
            for &handle in connector.encoders() {
                let Ok(encoder) = device.get_encoder(handle) else {
                    continue;
                };
                for crtc in resources.filter_crtcs(encoder.possible_crtcs()) {
                    if let Some(index) = resources.crtcs().iter().take(32).position(|c| *c == crtc)
                    {
                        possible_crtcs |= 1u32 << index;
                    }
                }
                if Some(handle) == connector.current_encoder() {
                    current_crtc = encoder.crtc().map_or(0, u32::from);
                }
            }
            let get_blob = |name| {
                let id = properties.value(name);
                if id != 0 {
                    device.get_property_blob(id).unwrap_or_default()
                } else {
                    Vec::new()
                }
            };
            edid = get_blob("EDID");
            path = get_blob("PATH");
        }
        let (width, height) = connector.size().unwrap_or((0, 0));
        connectors.push(ConnectorSnapshot {
            info,
            modes: connector.modes().to_vec(),
            possible_crtcs,
            current_crtc,
            physical_size_mm: Size::new(width as i32, height as i32),
            subpixel: connector.subpixel(),
            properties,
            edid,
            path,
        });
    }
    let crtcs = resources
        .crtcs()
        .iter()
        .enumerate()
        .map(|(index, &handle)| CrtcSnapshot {
            id: u32::from(handle),
            index: index as i32,
            properties: DrmPropertyMap::from_object(
                device.as_fd(),
                u32::from(handle),
                DRM_MODE_OBJECT_CRTC,
            ),
        })
        .collect();
    let planes = if connectors.iter().any(|c| is_desktop_output(&c.info)) {
        enumerate_planes(device)
    } else {
        Vec::new()
    };
    Ok(DrmProbeSnapshot {
        connectors,
        crtcs,
        planes,
    })
}

#[derive(Clone)]
pub struct NativeOutputConfig {
    pub scanout: ScanoutConfig,
    pub primary_plane_id: u32,
    pub mode: Mode,
    pub modes: Vec<Mode>,
    pub name: String,
    pub edid: Vec<u8>,
    pub port_path: String,
    pub physical_size_mm: Size,
    pub subpixel: SubPixel,
    pub plane_properties: DrmPropertyMap,
    pub allow_hdr: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputRejection {
    NoFreeRoute,
    InvalidRefresh,
    MissingAtomicProperties(Vec<String>),
}
pub struct DrmDiscoveryResult {
    /// True for an empty connected topology on alternative zero, or when
    /// every assigned route became a valid output config. Unroutable heads
    /// are diagnostics, never published as unusable display models.
    pub succeeded: bool,
    pub format: u32,
    pub outputs: Vec<NativeOutputConfig>,
    pub rejected: Vec<(String, OutputRejection)>,
}
const CONNECTOR_REQUIRED: &[&str] = &["CRTC_ID"];
const CRTC_REQUIRED: &[&str] = &["MODE_ID", "ACTIVE"];
const PLANE_REQUIRED: &[&str] = &[
    "FB_ID", "CRTC_ID", "SRC_X", "SRC_Y", "SRC_W", "SRC_H", "CRTC_X", "CRTC_Y", "CRTC_W", "CRTC_H",
];

fn name(connector: &ConnectorSnapshot) -> String {
    connector_name(connector.info.interface, connector.info.type_id)
}
fn port_path(connector: &ConnectorSnapshot, connectors: &[ConnectorSnapshot]) -> String {
    // PATH is a kernel byte string, not assumed UTF-8. Original converts
    // latin1 through the first NUL, then resolves mst:<base-id>-<suffix>.
    let path: String = connector
        .path
        .iter()
        .take_while(|&&b| b != 0)
        .map(|&b| char::from(b))
        .collect();
    if let Some(mst) = path.strip_prefix("mst:") {
        if let Some((base, suffix)) = mst.split_once('-') {
            if !base.is_empty() {
                if let Ok(id) = base.parse::<u32>() {
                    if let Some(base) = connectors.iter().find(|c| c.info.id == id) {
                        return format!("{}-{suffix}", name(base));
                    }
                }
            }
        }
    }
    name(connector)
}

pub fn discover_outputs(
    snapshot: &DrmProbeSnapshot,
    previous: &[PreviousOutput],
    mut format: u32,
    alternative: i32,
    allow_hdr: bool,
) -> DrmDiscoveryResult {
    let mut outputs = Vec::new();
    let mut rejected = Vec::new();
    let connected = snapshot
        .connectors
        .iter()
        .filter_map(|c| {
            if !is_desktop_output(&c.info) {
                return None;
            }
            let modes = distinct_modes(&c.modes);
            let mode = select_mode(&modes)?;
            Some((c, mode, modes))
        })
        .collect::<Vec<_>>();
    if connected.is_empty() {
        return DrmDiscoveryResult {
            succeeded: alternative == 0,
            format,
            outputs,
            rejected,
        };
    }

    let primary = snapshot
        .planes
        .iter()
        .filter(|p| p.plane_type == DRM_PLANE_TYPE_PRIMARY)
        .collect::<Vec<_>>();
    if !primary.is_empty()
        && !primary
            .iter()
            .all(|p| p.formats.contains_key(&(Fourcc::Xrgb8888 as u32)))
        && primary
            .iter()
            .all(|p| p.formats.contains_key(&(Fourcc::Argb8888 as u32)))
        && format == Fourcc::Xrgb8888 as u32
    {
        format = Fourcc::Argb8888 as u32;
    }
    let crtcs = snapshot
        .crtcs
        .iter()
        .map(|crtc| DrmCrtcCandidate {
            crtc_id: crtc.id,
            index: crtc.index,
            primary_planes: primary
                .iter()
                .filter(|plane| plane.can_use_for_crtc(crtc.index))
                .map(|plane| plane.id)
                .collect(),
        })
        .collect::<Vec<_>>();
    let previous: BTreeMap<_, _> = previous.iter().map(|p| (p.connector_id, p)).collect();
    let routes = connected
        .iter()
        .map(|(c, _, _)| {
            let mut r = DrmRouteCandidate {
                connector_id: c.info.id,
                possible_crtcs: c.possible_crtcs,
                current_crtc_id: c.current_crtc,
                ..Default::default()
            };
            if let Some(prev) = previous.get(&r.connector_id) {
                r.was_enabled = prev.enabled;
                if prev.crtc_id == c.current_crtc {
                    r.current_primary_plane_id = prev.primary_plane_id;
                }
            }
            r
        })
        .collect::<Vec<_>>();
    let Some(assignments) = DrmConfigurationPlanner::assign_available(&routes, &crtcs, alternative)
    else {
        return DrmDiscoveryResult {
            succeeded: false,
            format,
            outputs,
            rejected,
        };
    };
    if assignments.is_empty() {
        return DrmDiscoveryResult {
            succeeded: false,
            format,
            outputs,
            rejected,
        };
    }
    let mut claimed_planes = BTreeSet::new();
    for (connector, mode, modes) in connected {
        let Some(route) = assignments
            .iter()
            .find(|r| r.connector_id == connector.info.id)
        else {
            rejected.push((name(connector), OutputRejection::NoFreeRoute));
            continue;
        };
        let mut connector_props = connector.properties.clone();
        // An old HDR route's live cap may be temporary; retain its original
        // SDR cap for the later reset, as in the source.
        if let Some(value) = previous
            .get(&connector.info.id)
            .and_then(|p| p.hdr_original_max_bpc)
        {
            if let Some(mut bpc) = connector_props.find("max bpc").cloned() {
                bpc.value = value;
                connector_props.insert_property("max bpc", bpc);
            }
        }
        let crtc_props = snapshot
            .crtcs
            .iter()
            .find(|c| c.id == route.crtc_id)
            .map(|c| c.properties.clone())
            .unwrap_or_default();
        let mut plane_props = DrmPropertyMap::default();
        let mut planes = Vec::new();
        for plane in &snapshot.planes {
            if plane.id == route.primary_plane_id {
                plane_props = plane.properties.clone();
                planes.push(plane.clone());
                claimed_planes.insert(plane.id);
            }
        }
        for plane in &snapshot.planes {
            if plane.plane_type != DRM_PLANE_TYPE_PRIMARY
                && !claimed_planes.contains(&plane.id)
                && plane.can_use_for_crtc(route.crtc_index)
            {
                planes.push(plane.clone());
                claimed_planes.insert(plane.id);
            }
        }
        let missing = connector_props
            .missing(CONNECTOR_REQUIRED)
            .into_iter()
            .chain(crtc_props.missing(CRTC_REQUIRED))
            .chain(plane_props.missing(PLANE_REQUIRED))
            .map(str::to_string)
            .collect::<Vec<_>>();
        let output_name = name(connector);
        if refresh_rate(mode) <= 0. {
            rejected.push((output_name, OutputRejection::InvalidRefresh));
        } else if !missing.is_empty() {
            rejected.push((
                output_name,
                OutputRejection::MissingAtomicProperties(missing),
            ));
        } else {
            let (width, height) = mode.size();
            outputs.push(NativeOutputConfig {
                scanout: ScanoutConfig {
                    crtc_id: route.crtc_id,
                    crtc_index: route.crtc_index,
                    connector_id: connector.info.id,
                    crtc_properties: crtc_props,
                    connector_properties: connector_props,
                    planes,
                    mode_size: Size::new(i32::from(width), i32::from(height)),
                },
                primary_plane_id: route.primary_plane_id,
                mode,
                modes,
                name: output_name,
                edid: connector.edid.clone(),
                port_path: port_path(connector, &snapshot.connectors),
                physical_size_mm: connector.physical_size_mm,
                subpixel: connector.subpixel,
                plane_properties: plane_props,
                allow_hdr,
            });
        }
    }
    DrmDiscoveryResult {
        succeeded: outputs.len() == assignments.len(),
        format,
        outputs,
        rejected,
    }
}
