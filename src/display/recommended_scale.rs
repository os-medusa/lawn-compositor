// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/display/manager/display_change_observer.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::display_types::{DisplayConnectionType, DisplaySnapshot};
use crate::compositor::output_scale::OutputScale;
use lawn_toolkit::base::geometry::Size;
const INTERNAL: [(f64, u32); 5] = [
    (270., 300),
    (230., 240),
    (180., 210),
    (150., 150),
    (0., 120),
];
const EXTERNAL: [(f64, u32); 5] = [
    (200., 240),
    (175., 210),
    (150., 180),
    (125., 150),
    (0., 120),
];
fn physical_size_valid(mm: Size) -> bool {
    mm.width > 40
        && mm.height > 30
        && mm != Size::new(50, 40)
        && mm != Size::new(160, 90)
        && mm != Size::new(160, 100)
}
pub fn recommended_scale(display: &DisplaySnapshot) -> OutputScale {
    let Some(mode) = display
        .native_mode
        .as_ref()
        .or(display.current_mode.as_ref())
    else {
        return OutputScale::default();
    };
    if display.connection_type == DisplayConnectionType::Virtual
        || !physical_size_valid(display.physical_size_mm)
    {
        return OutputScale::default();
    }
    let dpi = 25.4 * f64::from(mode.pixel_size.width) / f64::from(display.physical_size_mm.width);
    let table = if display.connection_type == DisplayConnectionType::Internal {
        &INTERNAL
    } else {
        &EXTERNAL
    };
    table
        .iter()
        .find(|(threshold, _)| dpi >= *threshold)
        .and_then(|(_, scale)| OutputScale::from_numerator(*scale))
        .unwrap_or_default()
}
