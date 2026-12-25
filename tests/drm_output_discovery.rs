// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! QueryOutputs source branch coverage, using real drm-rs native mode types
//! and recording resource snapshots. Native hardware is not exposed.
use drm_ffi::{DRM_PLANE_TYPE_OVERLAY, DRM_PLANE_TYPE_PRIMARY, drm_mode_modeinfo};
use lawn_compositor::backend::drm::{
    drm_output_discovery::*,
    drm_plane::DrmPlane,
    drm_properties::{DrmPropertyMap, Property},
    drm_selection::ConnectorInfo,
};
use lawn_toolkit::base::geometry::Size;
use smithay::{
    backend::allocator::Fourcc,
    reexports::drm::{
        self,
        control::{
            Mode,
            connector::{Interface, State, SubPixel},
        },
    },
};
use std::{
    collections::BTreeMap,
    os::fd::{AsFd, BorrowedFd},
    os::unix::net::UnixStream,
};
const XRGB: u32 = Fourcc::Xrgb8888 as u32;
const ARGB: u32 = Fourcc::Argb8888 as u32;

fn mode(clock: u32, preferred: bool) -> Mode {
    drm_mode_modeinfo {
        hdisplay: 1920,
        vdisplay: 1080,
        htotal: 2200,
        vtotal: 1125,
        clock,
        type_: if preferred {
            drm_ffi::DRM_MODE_TYPE_PREFERRED
        } else {
            0
        },
        ..Default::default()
    }
    .into()
}
fn props(names: &[&str]) -> DrmPropertyMap {
    let mut props = DrmPropertyMap::default();
    for (i, name) in names.iter().enumerate() {
        props.insert(*name, i as u32 + 1, 0);
    }
    props
}
fn connector(id: u32, type_id: u32, mask: u32, current: u32) -> ConnectorSnapshot {
    ConnectorSnapshot {
        info: ConnectorInfo {
            id,
            interface: Interface::DisplayPort,
            type_id,
            connection: State::Connected,
            mode_count: 2,
            non_desktop: false,
        },
        modes: vec![mode(148500, false), mode(297000, true)],
        possible_crtcs: mask,
        current_crtc: current,
        physical_size_mm: Size::new(600, 340),
        subpixel: SubPixel::HorizontalRgb,
        properties: props(&["CRTC_ID"]),
        edid: vec![0xff, 0, 0xff],
        path: Vec::new(),
    }
}
fn plane(id: u32, kind: u32, mask: u32, formats: &[u32]) -> DrmPlane {
    DrmPlane {
        id,
        plane_type: kind,
        possible_crtcs: mask,
        properties: props(DrmPlane::REQUIRED_PROPERTIES),
        formats: formats
            .iter()
            .map(|&f| (f, vec![0]))
            .collect::<BTreeMap<_, _>>(),
    }
}
fn snapshot() -> DrmProbeSnapshot {
    DrmProbeSnapshot {
        connectors: vec![connector(20, 2, 0b11, 200), connector(10, 1, 0b01, 100)],
        crtcs: vec![
            CrtcSnapshot {
                id: 100,
                index: 0,
                properties: props(&["MODE_ID", "ACTIVE"]),
            },
            CrtcSnapshot {
                id: 200,
                index: 1,
                properties: props(&["MODE_ID", "ACTIVE"]),
            },
        ],
        planes: vec![
            plane(50, DRM_PLANE_TYPE_OVERLAY, 0b11, &[XRGB]),
            plane(1000, DRM_PLANE_TYPE_PRIMARY, 0b01, &[XRGB, ARGB]),
            plane(2000, DRM_PLANE_TYPE_PRIMARY, 0b10, &[XRGB, ARGB]),
        ],
    }
}
#[test]
fn discovery_preserves_connected_enumeration_modes_and_claims_shared_plane_once() {
    let s = snapshot();
    let result = discover_outputs(&s, &[], XRGB, 0, true);
    assert!(result.succeeded);
    assert_eq!(result.outputs.len(), 2);
    assert_eq!(result.outputs[0].scanout.connector_id, 20);
    assert_eq!(result.outputs[0].scanout.crtc_id, 200);
    assert_eq!(result.outputs[0].primary_plane_id, 2000);
    assert_eq!(
        result.outputs[0]
            .scanout
            .planes
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        vec![2000, 50]
    );
    assert_eq!(
        result.outputs[1]
            .scanout
            .planes
            .iter()
            .map(|p| p.id)
            .collect::<Vec<_>>(),
        vec![1000]
    );
    assert_eq!(result.outputs[0].mode.clock(), 297000);
    assert_eq!(result.outputs[0].modes.len(), 2);
    assert_eq!(result.outputs[0].scanout.mode_size, Size::new(1920, 1080));
    assert_eq!(result.outputs[0].physical_size_mm, Size::new(600, 340));
    assert_eq!(result.outputs[0].subpixel, SubPixel::HorizontalRgb);
    assert!(result.outputs[0].allow_hdr);
}
#[test]
fn primary_format_fallback_only_when_every_primary_supports_argb() {
    let mut s = snapshot();
    s.planes[1].formats.remove(&XRGB);
    assert_eq!(discover_outputs(&s, &[], XRGB, 0, false).format, ARGB);
    s.planes[2].formats.remove(&ARGB);
    assert_eq!(discover_outputs(&s, &[], XRGB, 0, false).format, XRGB);
    assert_eq!(discover_outputs(&s, &[], ARGB, 0, false).format, ARGB);
}
#[test]
fn mst_path_uses_base_connector_name_latin1_and_preserves_original_hdr_cap() {
    let mut s = snapshot();
    let mut base = connector(99, 7, 0, 0);
    base.info.connection = State::Disconnected;
    s.connectors.push(base);
    s.connectors[0].path = b"mst:99-2-\xe9\0ignored".to_vec();
    s.connectors[0].properties.insert_property(
        "max bpc",
        Property {
            id: 99,
            value: 12,
            flags: drm_ffi::DRM_MODE_PROP_RANGE,
            range: Some((8, 12)),
            ..Default::default()
        },
    );
    let previous = [PreviousOutput {
        connector_id: 20,
        crtc_id: 200,
        primary_plane_id: 2000,
        enabled: true,
        hdr_original_max_bpc: Some(8),
    }];
    let result = discover_outputs(&s, &previous, ARGB, 0, false);
    assert!(result.succeeded);
    let first = &result.outputs[0];
    assert_eq!(first.name, "DP-2");
    assert_eq!(first.port_path, "DP-7-2-é");
    assert_eq!(first.edid, vec![0xff, 0, 0xff]);
    assert_eq!(first.scanout.connector_properties.value("max bpc"), 8);
    assert!(!first.allow_hdr);
    s.connectors[0].path = b"mst:invalid-2".to_vec();
    assert_eq!(
        discover_outputs(&s, &[], ARGB, 0, false).outputs[0].port_path,
        "DP-2"
    );
}
#[test]
fn discovery_retains_enabled_route_and_omits_unroutable_and_vr_heads() {
    let mut s = snapshot();
    s.connectors.insert(0, connector(30, 3, 0b11, 0));
    let mut vr = connector(40, 4, 0b11, 0);
    vr.info.non_desktop = true;
    s.connectors.push(vr);
    let previous = [
        PreviousOutput {
            connector_id: 20,
            crtc_id: 200,
            primary_plane_id: 2000,
            enabled: true,
            ..Default::default()
        },
        PreviousOutput {
            connector_id: 10,
            crtc_id: 100,
            primary_plane_id: 1000,
            enabled: true,
            ..Default::default()
        },
    ];
    let result = discover_outputs(&s, &previous, XRGB, 0, false);
    assert!(result.succeeded);
    assert_eq!(
        result
            .outputs
            .iter()
            .map(|o| o.scanout.connector_id)
            .collect::<Vec<_>>(),
        vec![20, 10]
    );
    assert_eq!(
        result.rejected,
        vec![("DP-3".into(), OutputRejection::NoFreeRoute)]
    );
}
#[test]
fn discovery_rejects_missing_properties_and_invalid_refresh() {
    let mut s = snapshot();
    s.connectors[0].properties = DrmPropertyMap::default();
    s.crtcs[1].properties = DrmPropertyMap::default();
    let result = discover_outputs(&s, &[], XRGB, 0, false);
    assert!(!result.succeeded);
    assert_eq!(result.outputs.len(), 1);
    assert_eq!(
        result.rejected,
        vec![(
            "DP-2".into(),
            OutputRejection::MissingAtomicProperties(vec![
                "CRTC_ID".into(),
                "MODE_ID".into(),
                "ACTIVE".into()
            ])
        )]
    );
    s.connectors[0].modes = vec![
        drm_mode_modeinfo {
            hdisplay: 1920,
            vdisplay: 1080,
            ..Default::default()
        }
        .into(),
    ];
    let result = discover_outputs(&s, &[], XRGB, 0, false);
    assert!(!result.succeeded);
    assert_eq!(
        result.rejected,
        vec![("DP-2".into(), OutputRejection::InvalidRefresh)]
    );
}
#[test]
fn empty_topology_and_no_compatible_route_distinguished() {
    let mut s = snapshot();
    s.planes.clear();
    assert!(!discover_outputs(&s, &[], XRGB, 0, false).succeeded);
    s.connectors.clear();
    assert!(discover_outputs(&s, &[], XRGB, 0, false).succeeded);
    assert!(!discover_outputs(&s, &[], XRGB, 1, false).succeeded);
}
#[test]
fn native_resource_read_failure_is_not_a_successful_empty_topology() {
    struct TestDevice(UnixStream);
    impl AsFd for TestDevice {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.0.as_fd()
        }
    }
    impl drm::Device for TestDevice {}
    impl drm::control::Device for TestDevice {}
    let (fd, _peer) = UnixStream::pair().unwrap();
    assert!(read_drm_snapshot(&TestDevice(fd)).is_err());
}

#[test]
fn source_native_display_runtime_discovers_drm_modes_edid_and_device_identity() {
    use lawn_compositor::{
        compositor::{
            fence_watch::SurfaceDispatcher,
            output::{Output, Subpixel},
        },
        core::main_loop::MainLoop,
        display::{
            display_identity::DisplayIdentity,
            display_manager::DisplayManager,
            display_types::{DisplayCapability, DisplayConnectionType},
            native_discovery::{
                NativeOutputDescription, discover_native, initialize_native, populate_output_model,
            },
        },
        input::{input_manager::InputManager, seat::Seat},
    };
    use lawn_toolkit::base::geometry::{Point, Rect};
    let mut s = snapshot();
    // Reuse native discovery's MST route and actual drm-rs selected mode.
    let mut base = connector(99, 7, 0, 0);
    base.info.connection = State::Disconnected;
    s.connectors.push(base);
    s.connectors[0].path = b"mst:99-2-\xe9\0".to_vec();
    s.connectors[1].info.interface = Interface::EmbeddedDisplayPort;
    let mut raw: drm_mode_modeinfo = s.connectors[0].modes[1].into();
    raw.name[0] = b'C' as _;
    raw.name[1] = b'a' as _;
    raw.name[2] = b'f' as _;
    raw.name[3] = 0xe9u8 as _;
    s.connectors[0].modes[1] = raw.into();
    let mut edid = vec![0u8; 128];
    edid[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
    edid[8..16].copy_from_slice(&[0x10, 0xac, 0x7e, 0xa0, 0x4c, 0x4d, 0x5a, 0x30]);
    edid[54..59].copy_from_slice(&[0, 0, 0, 0xfc, 0]);
    edid[59..72].copy_from_slice(b"Panel HDR\n   ");
    edid[126] = 1;
    edid[127] = 0u8.wrapping_sub(edid[..127].iter().copied().fold(0u8, u8::wrapping_add));
    let mut cta = vec![0u8; 128];
    cta[..4].copy_from_slice(&[2, 3, 14, 0]);
    cta[4..14].copy_from_slice(&[0xe3, 0x05, 0x80, 0, 0xe5, 0x06, 0x04, 0x01, 0xa0, 0x80]);
    cta[127] = 0u8.wrapping_sub(cta[..127].iter().copied().fold(0u8, u8::wrapping_add));
    edid.extend(cta);
    s.connectors[0].edid = edid;
    let found = discover_outputs(&s, &[], XRGB, 0, true);
    assert!(found.succeeded);
    assert_eq!(found.outputs.len(), 2);
    let a = NativeOutputDescription {
        config: &found.outputs[0],
        device_key: "/sys/devices/gpu-a",
        device_path: "/dev/dri/card7",
        driver_name: "amdgpu",
        foreign_renderer: false,
        supports_hdr: true,
        hdr_active: true,
        requested_reference_white: 250,
    };
    let b = NativeOutputDescription {
        config: &found.outputs[1],
        device_key: "/sys/devices/gpu-b",
        device_path: "/dev/dri/card0",
        driver_name: "i915",
        foreign_renderer: true,
        supports_hdr: false,
        hdr_active: false,
        requested_reference_white: 203,
    };
    let outputs = [a, b];
    let mut models = [
        Output::default(),
        Output::default(),
        Output {
            pixel_size: Size::new(1920, 1080),
            refresh_milli_hz: 60000,
            name: "Virtual-extra".into(),
            physical_size_mm: Size::new(509, 286),
            preferred: true,
            ..Default::default()
        },
    ];
    for (index, output) in outputs.iter().enumerate() {
        populate_output_model(output, &mut models[index]);
    }
    for (index, model) in models.iter_mut().enumerate() {
        model.position = Point::new(index as i32 * 1920, 0);
    }
    assert_eq!(models[0].name, "DP-2");
    assert_eq!(models[0].model, "DP-2");
    assert_eq!(models[0].refresh_milli_hz, 120000);
    assert_eq!(models[0].subpixel, Subpixel::HorizontalRgb);
    assert_eq!(models[1].name, "card0-eDP-1");
    let mut identity = DisplayIdentity::default();
    let hardware = discover_native(&mut models, &outputs, "native-runtime", 1, &mut identity);
    assert!(hardware.is_valid());
    let external = hardware
        .displays
        .iter()
        .find(|d| d.connector_name == "DP-2")
        .unwrap();
    assert_eq!(external.base_connector_key, "DP-7");
    assert_eq!(external.path_topology, ["DP", "7", "2", "é"]);
    assert_eq!(external.port_key, "/sys/devices/gpu-a/DP-7-2-é");
    assert_eq!(external.device_path, "/dev/dri/card7");
    assert_eq!(external.make, "DEL");
    assert_eq!(external.model, "Panel HDR");
    assert!(external.persistent_key.starts_with("edid:"));
    assert_eq!(external.connection_type, DisplayConnectionType::External);
    assert!(
        external
            .capabilities
            .test_flag(DisplayCapability::ColorTransform)
    );
    assert!(
        external
            .capabilities
            .test_flag(DisplayCapability::HighDynamicRange)
    );
    assert!(external.color.hdr);
    assert_eq!(external.color.reference_white, 250);
    let mode = external.current_mode.as_ref().unwrap();
    assert_eq!(mode.name, "Café");
    assert_eq!(mode.pixel_clock_khz, 297000);
    assert_eq!(mode.horizontal_total, 2200);
    assert_eq!(mode.vertical_total, 1125);
    assert_eq!(mode.refresh_millihz, 120000);
    assert!(mode.preferred);
    assert_eq!(external.native_mode.as_ref(), Some(mode));
    let internal = hardware
        .displays
        .iter()
        .find(|d| d.connector_name == "card0-eDP-1")
        .unwrap();
    assert_eq!(internal.connection_type, DisplayConnectionType::Internal);
    assert!(
        !internal
            .capabilities
            .test_flag(DisplayCapability::HighDynamicRange)
    );
    assert!(internal.persistent_key.starts_with("port:"));
    let fallback = hardware
        .displays
        .iter()
        .find(|d| d.connector_name == "Virtual-extra")
        .unwrap();
    assert_eq!(fallback.connection_type, DisplayConnectionType::Virtual);
    assert!(
        !fallback
            .capabilities
            .test_flag(DisplayCapability::ColorTransform)
    );
    assert_eq!(fallback.modes.len(), 3);
    assert_eq!(models[0].display_id, external.session_id.value());
    let again = discover_native(&mut models, &outputs, "native-runtime", 2, &mut identity);
    assert_eq!(again.displays, hardware.displays);

    let main = MainLoop::new().unwrap();
    let compositor = SurfaceDispatcher::new(main.event_loop().clone());
    let input = InputManager::new(Seat::new(), compositor.clone(), main.event_loop().clone());
    let manager = DisplayManager::default();
    assert!(
        compositor
            .mutate(|tree| initialize_native(
                &manager,
                &mut models,
                &outputs,
                "native-runtime",
                &[],
                tree,
                &input,
            ))
            .unwrap()
    );
    let applied = manager.applied().unwrap();
    assert_eq!(applied.logical_displays.len(), 3);
    assert_eq!(applied.logical_displays[0].wayland_name, "DP-2");
    assert!(applied.logical_displays[0].primary);
    assert_eq!(
        input.topology(),
        [
            Rect::new(0, 0, 1920, 1080),
            Rect::new(1920, 0, 1920, 1080),
            Rect::new(3840, 0, 1920, 1080)
        ]
    );
}

#[test]
fn source_drm_device_key_canonical_sysfs_or_native_path() {
    use lawn_compositor::display::native_discovery::device_key_in;
    let base = std::env::temp_dir().join(format!(
        "lawn-drm-key-{}",
        lawn_toolkit::base::uuid::Uuid::generate()
    ));
    let class = base.join("class");
    let device = base.join("pci-device");
    std::fs::create_dir_all(class.join("card4")).unwrap();
    std::fs::create_dir(&device).unwrap();
    std::os::unix::fs::symlink(&device, class.join("card4/device")).unwrap();
    assert_eq!(
        device_key_in(&class, "/dev/dri/card4"),
        std::fs::canonicalize(device).unwrap().to_str().unwrap()
    );
    assert_eq!(device_key_in(&class, "/dev/dri/card5"), "/dev/dri/card5");
    std::fs::remove_dir_all(base).unwrap();
}

#[test]
fn source_hdr_output_capability_uses_sink_properties_primary_formats_and_actual_egl_gate() {
    use lawn_compositor::backend::drm::output_hdr_capability::NativeHdrCapability;
    let mut s = snapshot();
    let mut edid = vec![0u8; 128];
    edid[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
    edid[126] = 1;
    edid[127] = 0u8.wrapping_sub(edid[..127].iter().copied().fold(0u8, u8::wrapping_add));
    let mut cta = vec![0u8; 128];
    cta[..4].copy_from_slice(&[2, 3, 14, 0]);
    cta[4..14].copy_from_slice(&[0xe3, 0x05, 0x80, 0, 0xe5, 0x06, 0x04, 0x01, 0xa0, 0x80]);
    cta[127] = 0u8.wrapping_sub(cta[..127].iter().copied().fold(0u8, u8::wrapping_add));
    edid.extend(cta);
    s.connectors[0].edid = edid;
    let props = &mut s.connectors[0].properties;
    props.insert_property(
        "HDR_OUTPUT_METADATA",
        Property {
            id: 70,
            flags: drm_ffi::DRM_MODE_PROP_BLOB,
            ..Default::default()
        },
    );
    props.insert_property(
        "Colorspace",
        Property {
            id: 71,
            flags: drm_ffi::DRM_MODE_PROP_ENUM,
            value: 0,
            enums: BTreeMap::from([("Default".into(), 0), ("BT2020_RGB".into(), 9)]),
            ..Default::default()
        },
    );
    props.insert_property(
        "max bpc",
        Property {
            id: 72,
            flags: drm_ffi::DRM_MODE_PROP_RANGE,
            value: 8,
            range: Some((8, 12)),
            ..Default::default()
        },
    );
    let xrgb = Fourcc::Xrgb2101010 as u32;
    let argb = Fourcc::Argb2101010 as u32;
    let xbgr = Fourcc::Xbgr2101010 as u32;
    let abgr = Fourcc::Abgr2101010 as u32;
    let primary = s.planes.iter_mut().find(|p| p.id == 2000).unwrap();
    for format in [xrgb, argb, xbgr, abgr] {
        primary.formats.insert(format, vec![0]);
    }
    let mut result = discover_outputs(&s, &[], XRGB, 0, true);
    let config = &mut result.outputs[0];
    let cap = NativeHdrCapability::probe_with(config, false, |f| f == xrgb || f == xbgr)
        .with_managed_color(|| true);
    assert_eq!(cap.formats, [xrgb, xbgr]);
    assert!(cap.supported);
    assert_eq!(cap.peak_luminance, 1600.);
    assert!(
        !NativeHdrCapability::probe_with(config, false, |_| true)
            .with_managed_color(|| false)
            .supported
    );
    assert!(
        NativeHdrCapability::probe_with(config, true, |_| panic!("foreign renderer"))
            .formats
            .is_empty()
    );
    config.allow_hdr = false;
    assert_eq!(
        NativeHdrCapability::probe_with(config, false, |_| panic!("probing disabled")),
        NativeHdrCapability::default()
    );
}
