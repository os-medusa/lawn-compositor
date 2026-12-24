// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/hardware_display_plane_manager.cc
//           (IsCompatible, AssignOverlayPlanes)
//           chromium/src/ui/ozone/platform/drm/gpu/hardware_display_plane_manager_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use drm_ffi::{
    DRM_PLANE_TYPE_CURSOR as CURSOR, DRM_PLANE_TYPE_OVERLAY as OVERLAY,
    DRM_PLANE_TYPE_PRIMARY as PRIMARY,
};
use lawn_compositor::backend::drm::{
    drm_plane::{DrmPlane, enumerate_planes, read_plane_formats},
    drm_properties::{DrmPropertyMap, Property},
    plane_assignment::{PlaneAssignment, PlaneRequest, assign_planes},
};
use smithay::{
    backend::allocator::{Fourcc, Modifier},
    reexports::drm,
};
use std::{
    collections::BTreeMap,
    os::fd::{AsFd, BorrowedFd},
    os::unix::net::UnixStream,
};

const XRGB: u32 = Fourcc::Xrgb8888 as u32;
const NV12: u32 = Fourcc::Nv12 as u32;
const ARGB: u32 = Fourcc::Argb8888 as u32;
const TILED: u64 = 0x0100_0000_0000_0001;
const LINEAR: u64 = 0;

fn make(id: u32, plane_type: u32, possible_crtcs: u32, formats: &[(u32, &[u64])]) -> DrmPlane {
    DrmPlane {
        id,
        plane_type,
        possible_crtcs,
        properties: Default::default(),
        formats: formats
            .iter()
            .map(|(code, modifiers)| (*code, modifiers.to_vec()))
            .collect(),
    }
}

fn typical() -> Vec<DrmPlane> {
    vec![
        make(10, PRIMARY, 1, &[(XRGB, &[LINEAR, TILED])]),
        make(20, OVERLAY, 1, &[(XRGB, &[LINEAR])]),
        make(30, OVERLAY, 1, &[(XRGB, &[LINEAR]), (NV12, &[LINEAR])]),
        make(40, CURSOR, 1, &[(ARGB, &[])]),
    ]
}
fn primary(format: u32, modifier: u64) -> PlaneRequest {
    PlaneRequest {
        format,
        modifier,
        is_primary: true,
    }
}
fn overlay(format: u32, modifier: u64) -> PlaneRequest {
    PlaneRequest {
        format,
        modifier,
        is_primary: false,
    }
}
fn ids(assignments: Vec<PlaneAssignment>) -> Vec<u32> {
    assignments
        .into_iter()
        .enumerate()
        .map(|(i, a)| {
            assert_eq!(a.request_index, i);
            a.plane_id
        })
        .collect()
}

#[test]
fn plane_format_not_listed_is_unsupported() {
    let plane = make(10, PRIMARY, 1, &[(XRGB, &[LINEAR])]);
    assert!(plane.supports_format(XRGB, LINEAR));
    assert!(!plane.supports_format(NV12, LINEAR));
}
#[test]
fn unsupported_modifier_and_implicit_driver_layout() {
    let plane = make(10, PRIMARY, 1, &[(XRGB, &[LINEAR])]);
    assert!(!plane.supports_format(XRGB, TILED));
    let plane = make(10, PRIMARY, 1, &[(XRGB, &[TILED])]);
    assert!(plane.supports_format(XRGB, u64::from(Modifier::Invalid)));
}
#[test]
fn legacy_only_accepts_linear_and_implicit() {
    let plane = make(10, PRIMARY, 1, &[(XRGB, &[])]);
    assert!(plane.supports_format(XRGB, u64::from(Modifier::Invalid)));
    assert!(plane.supports_format(XRGB, LINEAR));
    assert!(!plane.supports_format(XRGB, TILED));
}
#[test]
fn crtc_index_mask_and_invalid_indices() {
    let plane = make(10, PRIMARY, 0b10, &[(XRGB, &[])]);
    assert!(!plane.can_use_for_crtc(0));
    assert!(plane.can_use_for_crtc(1));
    for invalid in [-1, 32, i32::MAX] {
        assert!(!plane.can_use_for_crtc(invalid));
    }
    assert!(make(10, PRIMARY, 1 << 31, &[]).can_use_for_crtc(31));
}
#[test]
fn primary_and_ordered_overlays() {
    let planes = typical();
    assert_eq!(
        ids(assign_planes(&planes, 0, &[primary(XRGB, LINEAR)])),
        vec![10]
    );
    assert_eq!(
        ids(assign_planes(
            &planes,
            0,
            &[
                primary(XRGB, LINEAR),
                overlay(XRGB, LINEAR),
                overlay(XRGB, LINEAR)
            ]
        )),
        vec![10, 20, 30]
    );
    assert!(
        assign_planes(
            &planes,
            0,
            &[
                primary(XRGB, LINEAR),
                overlay(XRGB, LINEAR),
                overlay(XRGB, LINEAR),
                overlay(XRGB, LINEAR)
            ]
        )
        .is_empty()
    );
}
#[test]
fn unsupported_format_or_modifier_rejects_entire_assignment() {
    let planes = typical();
    assert!(assign_planes(&planes, 0, &[primary(NV12, LINEAR)]).is_empty());
    assert_eq!(
        ids(assign_planes(
            &planes,
            0,
            &[primary(XRGB, LINEAR), overlay(NV12, LINEAR)]
        )),
        vec![10, 30]
    );
    assert_eq!(
        ids(assign_planes(&planes, 0, &[primary(XRGB, TILED)])),
        vec![10]
    );
    assert!(assign_planes(&planes, 0, &[primary(XRGB, LINEAR), overlay(XRGB, TILED)]).is_empty());
}
#[test]
fn cursor_and_other_crtc_not_used() {
    let planes = vec![
        make(10, PRIMARY, 1, &[(XRGB, &[LINEAR])]),
        make(40, CURSOR, 1, &[(XRGB, &[LINEAR])]),
    ];
    assert!(assign_planes(&planes, 0, &[primary(XRGB, LINEAR), overlay(XRGB, LINEAR)]).is_empty());
    assert!(assign_planes(&typical(), 1, &[primary(XRGB, LINEAR)]).is_empty());
}
#[test]
fn primary_after_overlays_and_no_requests() {
    let planes = vec![
        make(10, OVERLAY, 1, &[(XRGB, &[LINEAR])]),
        make(20, PRIMARY, 1, &[(XRGB, &[LINEAR])]),
    ];
    assert_eq!(
        ids(assign_planes(
            &planes,
            0,
            &[primary(XRGB, LINEAR), overlay(XRGB, LINEAR)]
        )),
        vec![20, 10]
    );
    assert_eq!(
        ids(assign_planes(
            &planes,
            0,
            &[overlay(XRGB, LINEAR), primary(XRGB, LINEAR)]
        )),
        vec![10, 20]
    );
    assert!(assign_planes(&typical(), 0, &[]).is_empty());
}
#[test]
fn no_backtracking_after_an_overlay_takes_higher_plane() {
    let planes = typical();
    assert!(
        assign_planes(
            &planes,
            0,
            &[
                primary(XRGB, LINEAR),
                overlay(NV12, LINEAR),
                overlay(XRGB, LINEAR)
            ]
        )
        .is_empty()
    );
}

fn blob(formats: &[u32], modifiers: &[(u64, u32, u64)]) -> Vec<u8> {
    let mut data = Vec::new();
    let fo = 24u32;
    let mo = fo + formats.len() as u32 * 4;
    for n in [
        1u32,
        0,
        formats.len() as u32,
        fo,
        modifiers.len() as u32,
        mo,
    ] {
        data.extend(n.to_ne_bytes());
    }
    for code in formats {
        data.extend(code.to_ne_bytes());
    }
    for (bits, offset, modifier) in modifiers {
        data.extend(bits.to_ne_bytes());
        data.extend(offset.to_ne_bytes());
        data.extend(0u32.to_ne_bytes());
        data.extend(modifier.to_ne_bytes());
    }
    data
}
#[test]
fn in_formats_preserves_raw_fourcc_and_legacy_only_entries() {
    let unknown = u32::from_le_bytes(*b"XR48");
    let data = blob(
        &[XRGB, NV12, unknown],
        &[(0b101, 0, TILED), (0b1, 0, LINEAR)],
    );
    let result = read_plane_formats(&[XRGB, NV12, ARGB], Some(&data));
    assert_eq!(
        result,
        BTreeMap::from([
            (XRGB, vec![TILED, LINEAR]),
            (NV12, vec![]),
            (ARGB, vec![]),
            (unknown, vec![TILED])
        ])
    );
    assert!(
        !DrmPlane {
            formats: result,
            ..Default::default()
        }
        .supports_format(NV12, TILED)
    );
}
#[test]
fn in_formats_bitmask_offset_and_out_of_range_bits() {
    let mut formats = (0..69u32).map(|v| v + 100).collect::<Vec<_>>();
    formats[64] = XRGB;
    formats[68] = NV12;
    let data = blob(&formats, &[(1 | (1 << 4) | (1 << 63), 64, TILED)]);
    let result = read_plane_formats(&[], Some(&data));
    assert_eq!(
        result,
        BTreeMap::from([(XRGB, vec![TILED]), (NV12, vec![TILED])])
    );
}
#[test]
fn missing_and_truncated_blob_never_access_outside_storage() {
    let data = blob(&[XRGB], &[(1, 0, TILED)]);
    let legacy = BTreeMap::from([(XRGB, vec![])]);
    assert_eq!(read_plane_formats(&[XRGB], None), legacy);
    for bytes in 0..data.len() {
        assert_eq!(read_plane_formats(&[XRGB], Some(&data[..bytes])), legacy);
    }
    let mut invalid = data.clone();
    invalid[20..24].copy_from_slice(&u32::MAX.to_ne_bytes());
    assert_eq!(read_plane_formats(&[XRGB], Some(&invalid)), legacy);
}

// Original tests/drm_properties_test.cpp (map subset).
#[test]
fn property_map_case_sensitive_and_default_lookup() {
    let mut map = DrmPropertyMap::default();
    assert!(map.is_empty());
    map.insert("MODE_ID", 31, 7);
    map.insert("ACTIVE", 32, 1);
    assert_eq!(map.len(), 2);
    assert_eq!(map.id("MODE_ID"), 31);
    assert_eq!(map.value("MODE_ID"), 7);
    assert_eq!(map.find("ACTIVE").unwrap().id, 32);
    assert_eq!(map.id("active"), 0);
    assert_eq!(map.id("VRR_ENABLED"), 0);
    assert_eq!(map.value("VRR_ENABLED"), 0);
    assert_eq!(map.value_or("VRR_ENABLED", 42), 42);
    assert!(!map.contains("active"));
    map.insert("ACTIVE", 32, 0);
    assert_eq!(map.len(), 2);
    assert_eq!(map.value("ACTIVE"), 0);
}
#[test]
fn property_map_required_properties_and_raw_metadata() {
    let mut map = DrmPropertyMap::default();
    assert_eq!(
        map.missing(DrmPlane::REQUIRED_PROPERTIES),
        DrmPlane::REQUIRED_PROPERTIES
    );
    for (i, name) in DrmPlane::REQUIRED_PROPERTIES.iter().enumerate() {
        map.insert(*name, 100 + i as u32, 0);
    }
    assert!(map.missing(DrmPlane::REQUIRED_PROPERTIES).is_empty());
    assert_eq!(
        map.missing(&["MODE_ID", "type", "ACTIVE"]),
        vec!["MODE_ID", "ACTIVE"]
    );
    let property = Property {
        id: 89,
        value: 3,
        flags: drm_ffi::DRM_MODE_PROP_ENUM,
        range: None,
        enums: BTreeMap::from([("Default".into(), 3), ("BT2020_RGB".into(), 17)]),
    };
    map.insert_property("Colorspace", property.clone());
    assert_eq!(map.find("Colorspace"), Some(&property));
}
#[test]
fn native_drm_queries_fail_cleanly_on_non_drm_descriptor() {
    struct TestDevice(UnixStream);
    impl AsFd for TestDevice {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.0.as_fd()
        }
    }
    impl drm::Device for TestDevice {}
    impl drm::control::Device for TestDevice {}
    let (socket, _peer) = UnixStream::pair().unwrap();
    let device = TestDevice(socket);
    assert!(enumerate_planes(&device).is_empty());
    assert!(
        DrmPropertyMap::from_object(device.as_fd(), 1, drm_ffi::DRM_MODE_OBJECT_PLANE).is_empty()
    );
}
