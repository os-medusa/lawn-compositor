// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original tests/drm_properties_test.cpp, HDR subset.
use drm_ffi::{
    DRM_MODE_PROP_BLOB as BLOB, DRM_MODE_PROP_ENUM as ENUM, DRM_MODE_PROP_IMMUTABLE as IMMUTABLE,
    DRM_MODE_PROP_RANGE as RANGE,
};
use lawn_compositor::backend::drm::{
    drm_device_api::{AtomicProperty, AtomicRequest},
    drm_properties::{DrmHdrProperties, DrmPropertyMap, Property, make_hdr10_metadata},
};
use smithay::reexports::drm::{
    self,
    control::{AtomicCommitFlags, Device},
};
use std::collections::BTreeMap;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::net::UnixStream;

fn p(id: u32, value: u64, flags: u32) -> Property {
    Property {
        id,
        value,
        flags,
        ..Default::default()
    }
}
fn partial() -> DrmPropertyMap {
    let mut map = DrmPropertyMap::default();
    map.insert_property("HDR_OUTPUT_METADATA", p(40, 0, BLOB));
    map.insert_property(
        "Colorspace",
        Property {
            enums: BTreeMap::from([("Default".into(), 3), ("BT2020_RGB".into(), 17)]),
            ..p(41, 3, ENUM)
        },
    );
    map
}
fn add_bpc(map: &mut DrmPropertyMap, value: u64, min: u64, max: u64, flags: u32) {
    map.insert_property(
        "max bpc",
        Property {
            range: Some((min, max)),
            ..p(42, value, flags)
        },
    );
}
fn req_values(req: AtomicRequest, connector: u32) -> Vec<(u32, u64)> {
    req.properties
        .into_iter()
        .map(|p| {
            assert_eq!(p.object_id, connector);
            (p.property_id, p.value)
        })
        .collect()
}

#[test]
fn hdr_uses_enumerated_colorspace_and_restores_sdr() {
    let mut map = partial();
    add_bpc(&mut map, 8, 6, 12, RANGE);
    let properties = DrmHdrProperties::from_connector(&map).unwrap();
    let mut hdr = AtomicRequest::default();
    properties.add_to(&mut hdr, 6, 100);
    assert_eq!(req_values(hdr, 6), vec![(40, 100), (41, 17), (42, 10)]);
    let mut sdr = AtomicRequest::default();
    properties.add_to(&mut sdr, 6, 0);
    assert_eq!(req_values(sdr, 6), vec![(40, 0), (41, 3), (42, 8)]);
    add_bpc(&mut map, 8, 6, 8, RANGE);
    assert!(DrmHdrProperties::from_connector(&map).is_none());
    add_bpc(&mut map, 8, 6, 12, RANGE | IMMUTABLE);
    assert!(DrmHdrProperties::from_connector(&map).is_none());
}
#[test]
fn hdr_metadata_pq_bt2020_mastering_and_zero_measured_luminance() {
    let blob = make_hdr10_metadata(800);
    assert_eq!(blob.len(), 32);
    assert_eq!(u32::from_ne_bytes(blob[..4].try_into().unwrap()), 0);
    assert_eq!(blob[4], 2);
    assert_eq!(blob[5], 0);
    let fields: Vec<_> = blob[6..30]
        .chunks_exact(2)
        .map(|pair| u16::from_ne_bytes(pair.try_into().unwrap()))
        .collect();
    assert_eq!(
        fields,
        vec![
            35400, 14600, 8500, 39850, 6550, 2300, 15635, 16450, 800, 0, 0, 0
        ]
    );
    assert_eq!(blob[30..], [0, 0]);
}
#[test]
fn hdr_preserves_higher_transport_cap_and_partial_inherited_signaling() {
    let mut map = partial();
    map.insert_property("HDR_OUTPUT_METADATA", p(40, 77, BLOB));
    assert!(DrmHdrProperties::from_connector(&map).is_none());
    assert!(DrmHdrProperties::needs_sdr_reset(&map));
    let mut reset = AtomicRequest::default();
    DrmHdrProperties::clear_for_sdr(&mut reset, 9, &map);
    assert_eq!(req_values(reset, 9), vec![(40, 0), (41, 3)]);
    add_bpc(&mut map, 12, 12, 12, RANGE);
    let properties = DrmHdrProperties::from_connector(&map).unwrap();
    let mut hdr = AtomicRequest::default();
    properties.add_to(&mut hdr, 9, 99);
    assert_eq!(req_values(hdr, 9), vec![(40, 99), (41, 17), (42, 12)]);
    let mut sdr = AtomicRequest::default();
    properties.add_to(&mut sdr, 9, 0);
    assert_eq!(req_values(sdr, 9), vec![(40, 0), (41, 3), (42, 12)]);
    map.insert_property("HDR_OUTPUT_METADATA", p(40, 77, BLOB | IMMUTABLE));
    map.insert_property(
        "Colorspace",
        Property {
            enums: BTreeMap::from([("Default".into(), 3)]),
            ..p(41, 17, ENUM | IMMUTABLE)
        },
    );
    assert!(!DrmHdrProperties::needs_sdr_reset(&map));
    let mut immutable = AtomicRequest::default();
    DrmHdrProperties::clear_for_sdr(&mut immutable, 9, &map);
    assert!(immutable.properties.is_empty());
}
#[test]
fn hdr_rejects_wrong_type_missing_enum_out_of_range_and_zero_ids() {
    for (value, min, max, flags) in [(5, 6, 12, RANGE), (13, 6, 12, RANGE), (8, 6, 12, ENUM)] {
        let mut map = partial();
        add_bpc(&mut map, value, min, max, flags);
        assert!(DrmHdrProperties::from_connector(&map).is_none());
    }
    let mut map = partial();
    add_bpc(&mut map, 8, 6, 12, RANGE);
    map.insert_property("Colorspace", p(41, 3, ENUM));
    assert!(DrmHdrProperties::from_connector(&map).is_none());
    map.insert_property(
        "Colorspace",
        Property {
            enums: BTreeMap::from([("Default".into(), 3), ("BT2020_RGB".into(), 17)]),
            ..p(41, 3, BLOB)
        },
    );
    assert!(DrmHdrProperties::from_connector(&map).is_none());
    map.insert_property(
        "Colorspace",
        Property {
            enums: BTreeMap::from([("Default".into(), 3), ("BT2020_RGB".into(), 17)]),
            ..p(41, 3, ENUM)
        },
    );
    map.insert_property("HDR_OUTPUT_METADATA", p(0, 0, BLOB));
    assert!(DrmHdrProperties::from_connector(&map).is_none());
}
#[test]
fn inherited_bt2020_modes_need_reset_even_without_metadata() {
    for name in ["BT2020_RGB", "BT2020_YCC", "BT2020_CYCC"] {
        let mut map = DrmPropertyMap::default();
        map.insert_property(
            "Colorspace",
            Property {
                enums: BTreeMap::from([("Default".into(), 3), (name.into(), 17)]),
                ..p(41, 17, ENUM)
            },
        );
        assert!(DrmHdrProperties::needs_sdr_reset(&map));
        let mut reset = AtomicRequest::default();
        DrmHdrProperties::clear_for_sdr(&mut reset, 9, &map);
        assert_eq!(req_values(reset, 9), vec![(41, 3)]);
    }
}
#[test]
fn atomic_request_skips_absent_properties_and_native_builder_rejects_zero_object() {
    let mut req = AtomicRequest::default();
    req.add(9, 0, 99);
    req.add(9, 40, 100);
    req.add(6, 31, 5);
    req.add(9, 40, 101);
    assert_eq!(
        req.properties,
        vec![
            AtomicProperty {
                object_id: 9,
                property_id: 40,
                value: 100
            },
            AtomicProperty {
                object_id: 6,
                property_id: 31,
                value: 5
            },
            AtomicProperty {
                object_id: 9,
                property_id: 40,
                value: 101
            },
        ]
    );
    // The actual drm-rs builder is used for a native TEST_ONLY request.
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
    assert!(
        device
            .atomic_commit(AtomicCommitFlags::TEST_ONLY, req.to_native().unwrap())
            .is_err()
    );
    req.add(0, 40, 1);
    assert!(req.to_native().is_err());
}
