// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use drm_ffi::{
    DRM_MODE_FLAG_DBLSCAN, DRM_MODE_FLAG_INTERLACE, DRM_MODE_TYPE_PREFERRED, drm_mode_modeinfo,
};
use lawn_compositor::backend::drm::drm_selection::*;
use smithay::reexports::drm::control::{
    Mode,
    connector::{Interface, State},
};

fn connector(state: State, count: usize, non_desktop: bool) -> ConnectorInfo {
    ConnectorInfo {
        id: 1,
        interface: Interface::DisplayPort,
        type_id: 1,
        connection: state,
        mode_count: count,
        non_desktop,
    }
}
fn mode(w: u16, h: u16, clock: u32, flags: u32, preferred: bool) -> Mode {
    drm_mode_modeinfo {
        hdisplay: w,
        vdisplay: h,
        htotal: w + 280,
        vtotal: h + 45,
        clock,
        flags,
        type_: if preferred {
            DRM_MODE_TYPE_PREFERRED
        } else {
            0
        },
        ..Default::default()
    }
    .into()
}
#[test]
fn first_desktop_connector_skips_disconnected_empty_and_vr() {
    let connectors = [
        connector(State::Disconnected, 5, false),
        connector(State::Connected, 0, false),
        connector(State::Connected, 1, true),
        connector(State::Connected, 2, false),
        connector(State::Connected, 3, false),
    ];
    assert_eq!(select_connector(&connectors), Some(3));
    assert!(!is_desktop_output(&connectors[2]));
    assert!(select_connector(&connectors[..3]).is_none());
}
#[test]
fn boot_device_then_original_driver_priority_stable() {
    let device = |path: &str, driver: &str, boot_vga| DrmDeviceCandidate {
        path: path.into(),
        driver: driver.into(),
        boot_vga,
    };
    let candidates = [
        device("other1", "nouveau", false),
        device("virtual", "virtio_gpu", false),
        device("amd", "amdgpu", false),
        device("boot", "nouveau", true),
        device("intel", "i915", false),
        device("other2", "foo", false),
    ];
    assert_eq!(
        order_display_devices(&candidates),
        vec!["boot", "intel", "amd", "virtual", "other1", "other2"]
    );
}
#[test]
fn preferred_largest_progressive_and_highest_refresh_with_stable_ties() {
    let small = mode(1280, 720, 74250, 0, false);
    let big = mode(1920, 1080, 148500, 0, false);
    let fast = mode(1920, 1080, 297000, 0, false);
    let preferred = mode(1024, 768, 65000, 0, true);
    let interlaced = mode(3840, 2160, 297000, DRM_MODE_FLAG_INTERLACE, false);
    assert_eq!(
        select_mode(&[big, preferred, fast]).unwrap().size(),
        (1024, 768)
    );
    assert_eq!(select_mode(&[small, big]).unwrap().size(), (1920, 1080));
    assert_eq!(
        select_mode(&[interlaced, small]).unwrap().size(),
        (1280, 720)
    );
    assert_eq!(
        select_mode(&[small, interlaced]).unwrap().size(),
        (1280, 720)
    );
    assert_eq!(select_mode(&[interlaced]).unwrap().size(), (3840, 2160));
    assert_eq!(select_mode(&[big, fast]).unwrap().clock(), 297000);
    assert!(select_mode(&[]).is_none());
}
#[test]
fn distinct_modes_ignore_sync_positions_but_preferred_duplicate_replaces() {
    let a = mode(1920, 1080, 148500, 0, false);
    let mut raw: drm_mode_modeinfo = a.into();
    raw.hsync_start = 2000;
    raw.vsync_start = 1100;
    let b: Mode = raw.into();
    raw.type_ = DRM_MODE_TYPE_PREFERRED;
    let preferred: Mode = raw.into();
    let fast = mode(1920, 1080, 297000, 0, false);
    let interlaced = mode(1920, 1080, 148500, DRM_MODE_FLAG_INTERLACE, false);
    let result = distinct_modes(&[a, b, preferred, fast, interlaced]);
    assert_eq!(result.len(), 3);
    assert_eq!(drm_mode_modeinfo::from(result[0]), raw);
}
#[test]
fn crtc_mask_current_crtc_and_used_resources() {
    let ids = [100, 200, 300];
    assert_eq!(select_crtc(0b110, &ids, 0, 0), 200);
    assert_eq!(select_crtc(0b111, &ids, 0, 300), 300);
    assert_eq!(select_crtc(0b111, &ids, 0b100, 300), 100);
    assert_eq!(select_crtc(0b110, &ids, 0b010, 0), 300);
    assert_eq!(select_crtc(0b011, &ids, 0b011, 300), 0);
    assert_eq!(select_crtc(0, &ids, 0, 0), 0);
    let long = (1..40).collect::<Vec<_>>();
    assert_eq!(select_crtc(1u32 << 31, &long, 0, 0), 32);
}
#[test]
fn refresh_rate_uses_exact_total_interlace_double_scan_vscan_and_degenerate() {
    let raw = drm_mode_modeinfo {
        htotal: 2200,
        vtotal: 1125,
        clock: 148500,
        ..Default::default()
    };
    assert_eq!(refresh_rate(raw.into()), 60.);
    assert_eq!(
        refresh_rate(
            drm_mode_modeinfo {
                flags: DRM_MODE_FLAG_INTERLACE,
                ..raw
            }
            .into()
        ),
        120.
    );
    assert_eq!(
        refresh_rate(
            drm_mode_modeinfo {
                flags: DRM_MODE_FLAG_DBLSCAN,
                ..raw
            }
            .into()
        ),
        30.
    );
    assert_eq!(
        refresh_rate(drm_mode_modeinfo { vscan: 3, ..raw }.into()),
        20.
    );
    assert_eq!(
        refresh_rate(drm_mode_modeinfo { htotal: 0, ..raw }.into()),
        0.
    );
    assert_eq!(
        refresh_rate(drm_mode_modeinfo { vtotal: 0, ..raw }.into()),
        0.
    );
}
#[test]
fn native_drm_interface_names_match_libdrm() {
    let names = [
        "Unknown",
        "VGA",
        "DVI-I",
        "DVI-D",
        "DVI-A",
        "Composite",
        "SVIDEO",
        "LVDS",
        "Component",
        "DIN",
        "DP",
        "HDMI-A",
        "HDMI-B",
        "TV",
        "eDP",
        "Virtual",
        "DSI",
        "DPI",
        "Writeback",
        "SPI",
        "USB",
    ];
    for (i, name) in names.iter().enumerate() {
        assert_eq!(
            connector_name(Interface::from(i as u32), 2),
            format!("{name}-2")
        );
    }
    assert_eq!(connector_name(Interface::from(999u32), 1), "Unknown-1");
}
