// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::display::{
    display_types::{DisplayConnectionType, DisplayMode, DisplaySnapshot},
    recommended_scale::recommended_scale,
};
use lawn_toolkit::base::geometry::Size;
fn display(kind: DisplayConnectionType, pixels: (i32, i32), mm: (i32, i32)) -> DisplaySnapshot {
    let mode = DisplayMode {
        pixel_size: Size::new(pixels.0, pixels.1),
        refresh_millihz: 60000,
        preferred: true,
        ..Default::default()
    };
    DisplaySnapshot {
        connection_type: kind,
        physical_size_mm: Size::new(mm.0, mm.1),
        modes: vec![mode.clone()],
        native_mode: Some(mode.clone()),
        current_mode: Some(mode),
        ..Default::default()
    }
}
fn scale(kind: DisplayConnectionType, pixels: (i32, i32), mm: (i32, i32)) -> f64 {
    recommended_scale(&display(kind, pixels, mm)).value()
}
#[test]
fn source_internal_panels_follow_chromium_densities() {
    use DisplayConnectionType::Internal;
    for (pixels, mm, expected) in [
        ((1920, 1080), (344, 194), 1.),
        ((1920, 1080), (294, 165), 1.25),
        ((2160, 1440), (275, 183), 1.75),
        ((2256, 1504), (285, 190), 1.75),
        ((2560, 1600), (286, 179), 1.75),
        ((2880, 1800), (302, 189), 2.),
        ((3840, 2400), (290, 181), 2.5),
    ] {
        assert_eq!(scale(Internal, pixels, mm), expected);
    }
}
#[test]
fn source_external_monitors_allow_for_viewing_distance() {
    use DisplayConnectionType::External;
    for (pixels, mm, expected) in [
        ((2560, 1440), (597, 336), 1.),
        ((3840, 2160), (708, 398), 1.25),
        ((3840, 2160), (597, 336), 1.5),
        ((3840, 2160), (527, 296), 1.75),
        ((5120, 2880), (597, 336), 2.),
    ] {
        assert_eq!(scale(External, pixels, mm), expected);
    }
}
#[test]
fn source_recommended_scale_reads_native_mode_not_current() {
    let mut monitor = display(DisplayConnectionType::External, (3840, 2160), (597, 336));
    monitor.current_mode = Some(DisplayMode {
        pixel_size: Size::new(1920, 1080),
        ..Default::default()
    });
    assert_eq!(recommended_scale(&monitor).value(), 1.5);
}
#[test]
fn source_unknown_sizes_and_virtual_outputs_stay_at_one() {
    use DisplayConnectionType::{External, Virtual};
    assert_eq!(scale(External, (3840, 2160), (160, 90)), 1.);
    assert_eq!(scale(External, (3840, 2160), (0, 0)), 1.);
    assert_eq!(scale(Virtual, (3840, 2160), (300, 170)), 1.);
}
