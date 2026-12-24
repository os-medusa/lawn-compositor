// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Portions Copyright (c) 1999-2009 Apple Inc.  All Rights Reserved.
//
// This file contains Original Code and/or Modifications of Original Code as
// defined in and that are subject to the Apple Public Source License Version
// 2.0 (the 'License').  You may not use this file except in compliance with
// the License.  Please obtain a copy of the License at
// http://www.opensource.apple.com/apsl/ and read it before using this file.
//
// The Original Code and all software distributed under the License are
// distributed on an 'AS IS' basis, WITHOUT WARRANTY OF ANY KIND, EITHER
// EXPRESS OR IMPLIED, AND APPLE HEREBY DISCLAIMS ALL SUCH WARRANTIES,
// INCLUDING WITHOUT LIMITATION, ANY WARRANTIES OF MERCHANTABILITY, FITNESS
// FOR A PARTICULAR PURPOSE, QUIET ENJOYMENT OR NON-INFRINGEMENT.  Please see
// the License for the specific language governing rights and limitations
// under the License.
//
// Changed by Reion Wong on 2026-09-28: IOHIDFamily's
// IOHIDParametricAcceleration curve rewritten in C++, with the
// HIDAccelCurves table of its generic HID pointer converted from 16.16
// fixed point.
// Rust port of that revision; the APSL 2.0 text is in LICENSE.apsl.

#[derive(Clone, Copy)]
struct Curve {
    index: f64,
    gain_linear: f64,
    gain_parabolic: f64,
    gain_cubic: f64,
    tangent_linear: f64,
    tangent_parabolic_root: f64,
}
impl Curve {
    const fn new(
        index: f64,
        gain_linear: f64,
        gain_parabolic: f64,
        gain_cubic: f64,
        tangent_linear: f64,
        tangent_parabolic_root: f64,
    ) -> Self {
        Self {
            index,
            gain_linear,
            gain_parabolic,
            gain_cubic,
            tangent_linear,
            tangent_parabolic_root,
        }
    }
}
const CURVES: [Curve; 10] = [
    Curve::new(0., 1., 0., 0., 8., 0.),
    Curve::new(0.125, 0.92, 0.4, 0.08, 8.2, 19.),
    Curve::new(0.5, 0.93, 0.55, 0.1, 8.3, 18.),
    Curve::new(0.6875, 0.94, 0.71, 0.12, 8.4, 17.),
    Curve::new(0.875, 0.95, 0.88, 0.15, 8.5, 16.),
    Curve::new(1., 0.96, 1.06, 0.18, 8.6, 15.),
    Curve::new(1.5, 0.97, 1.25, 0.22, 8.7, 14.),
    Curve::new(2., 0.98, 1.45, 0.27, 8.8, 13.),
    Curve::new(2.5, 0.99, 1.66, 0.33, 8.9, 12.),
    Curve::new(3., 1., 1.88, 0.4, 9., 12.),
];
const DEFAULT_STEP: f64 = 3.;
const FRAME_RATE: f64 = 67.;
const SCREEN_RESOLUTION: f64 = 96.;
const TABLE_RESOLUTION: f64 = 400.;
const REFERENCE_RESOLUTION: f64 = 1000.;
const REFERENCE_RATE: f64 = 125.;
const STANDARD_PER_INCH_PER_SECOND: f64 =
    REFERENCE_RESOLUTION / REFERENCE_RATE * FRAME_RATE / TABLE_RESOLUTION;
const PIXELS_PER_SECOND_PER_OUTPUT: f64 = REFERENCE_RATE * SCREEN_RESOLUTION / FRAME_RATE;
const MAX_SPEED: f64 = 16.;
const POINTS: usize = 64;
const DEFAULT_DPI: i32 = 1000;
fn table_index(speed: f64) -> f64 {
    // Nonfinite NaN cannot select a C++ table index; use the default slider.
    let speed = if speed.is_nan() {
        0.
    } else {
        speed.clamp(-1., 1.)
    };
    let last = (CURVES.len() - 1) as f64;
    let step = if speed < 0. {
        DEFAULT_STEP * (1. + speed)
    } else {
        DEFAULT_STEP + speed * (last - DEFAULT_STEP)
    };
    let low = (step as usize).min(CURVES.len() - 2);
    let t = step - low as f64;
    CURVES[low].index + (CURVES[low + 1].index - CURVES[low].index) * t
}
fn curve_at(index: f64) -> Curve {
    let mut current = 0;
    for (i, c) in CURVES.iter().enumerate() {
        if index >= c.index {
            current = i;
        }
    }
    if current + 1 >= CURVES.len() || CURVES[current].index >= index {
        return CURVES[current];
    }
    let low = CURVES[current];
    let high = CURVES[current + 1];
    let t = (index - low.index) / (high.index - low.index);
    let mix = |a, b| a + (b - a) * t;
    Curve::new(
        index,
        mix(low.gain_linear, high.gain_linear),
        mix(low.gain_parabolic, high.gain_parabolic),
        mix(low.gain_cubic, high.gain_cubic),
        mix(low.tangent_linear, high.tangent_linear),
        mix(low.tangent_parabolic_root, high.tangent_parabolic_root),
    )
}
fn accelerated(c: Curve, x: f64) -> f64 {
    let polynomial =
        |v: f64| c.gain_linear * v + (c.gain_parabolic * v).powi(2) + (c.gain_cubic * v).powi(3);
    if x <= c.tangent_linear {
        return polynomial(x);
    }
    let slope = c.gain_linear
        + 2. * c.tangent_linear * c.gain_parabolic.powi(2)
        + 3. * c.tangent_linear.powi(2) * c.gain_cubic.powi(3);
    let intercept = polynomial(c.tangent_linear) - slope * c.tangent_linear;
    if c.tangent_parabolic_root <= 0. || x <= c.tangent_parabolic_root {
        return slope * x + intercept;
    }
    let meeting = slope * c.tangent_parabolic_root + intercept;
    let root_slope = 2. * meeting * slope;
    let root_intercept = meeting * meeting - root_slope * c.tangent_parabolic_root;
    (root_slope * x + root_intercept).sqrt()
}
fn pointer_speed(curve: Curve, inches_per_second: f64) -> f64 {
    PIXELS_PER_SECOND_PER_OUTPUT
        * accelerated(curve, inches_per_second * STANDARD_PER_INCH_PER_SECOND)
}
/// Logical pixels per inch of hand travel at the given speed.
pub fn pointer_gain(inches_per_second: f64, speed: f64) -> f64 {
    let curve = curve_at(table_index(speed));
    let v = if inches_per_second < 1e-6 {
        1e-6
    } else {
        inches_per_second
    };
    pointer_speed(curve, v) / v
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AccelerationPoints {
    /// Counts per millisecond.
    pub step: f64,
    /// Pixels per millisecond.
    pub points: Vec<f64>,
}
/// Original custom libinput profile. The DPI folds into the X axis, not
/// the physical hand-speed curve itself.
pub fn acceleration_points(dots_per_inch: i32, speed: f64) -> AccelerationPoints {
    let dpi = if dots_per_inch > 0 {
        dots_per_inch
    } else {
        DEFAULT_DPI
    };
    let curve = curve_at(table_index(speed));
    let step = MAX_SPEED * f64::from(dpi) / 1000. / (POINTS - 1) as f64;
    let points = (0..POINTS)
        .map(|i| pointer_speed(curve, MAX_SPEED * i as f64 / (POINTS - 1) as f64) / 1000.)
        .collect();
    AccelerationPoints { step, points }
}
/// The default resolution in udev's MOUSE_DPI, or libinput's 1000.
pub fn mouse_dpi(property: Option<&str>) -> i32 {
    let mut chosen = "";
    for entry in property.unwrap_or_default().split(' ') {
        if let Some(default) = entry.strip_prefix('*') {
            chosen = default;
            break;
        }
        if !entry.is_empty() && chosen.is_empty() {
            chosen = entry;
        }
    }
    // Match atoi's positive decimal prefix, without its undefined overflow.
    let digits = chosen.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b');
    let digits = digits.strip_prefix('+').unwrap_or(digits);
    let end = digits.bytes().take_while(u8::is_ascii_digit).count();
    digits[..end]
        .parse::<i32>()
        .ok()
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_DPI)
}
