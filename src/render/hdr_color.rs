// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original hdr_color.h absolute BT.2020 linear working light. One unit is
//! 100 cd/m², not SDR signal white. Keep CPU reference color equations
//! identical to the original native GLSL.
use super::color_description::{ColorDescription, ColorPrimaries, ColorTransfer, OutputColorMode};

pub type Rgb = [f64; 3];
pub type Rgba = [f64; 4];
pub type Matrix = [Rgb; 3];
pub const NITS_PER_UNIT: f64 = 100.;
pub const SDR_PEAK: f64 = 100.;
pub const BT2020_LUMA: Rgb = [0.2627002120, 0.6779980715, 0.0593017165];
pub const SRGB_LUMA: Rgb = [0.2126390059, 0.7151686788, 0.0721923154];
pub const SRGB_TO_BT2020: Matrix = [
    [0.6274038959, 0.3292830384, 0.0433130657],
    [0.0690972894, 0.9195403951, 0.0113623156],
    [0.0163914389, 0.0880133079, 0.8955952532],
];
pub const BT2020_TO_SRGB: Matrix = [
    [1.6604910021, -0.5876411388, -0.0728498633],
    [-0.1245504745, 1.1328998971, -0.0083494226],
    [-0.0181507634, -0.1005788980, 1.1187296614],
];
pub const DISPLAY_P3_TO_BT2020: Matrix = [
    [0.7538330344, 0.1985973691, 0.0475695965],
    [0.0457438489, 0.9417772198, 0.0124789313],
    [-0.0012103404, 0.0176017173, 0.9836086231],
];
pub const DCI_P3_TO_BT2020: Matrix = [
    [0.7117832306, 0.2436603170, 0.0445564524],
    [0.0416151636, 0.9498416297, 0.0085432067],
    [-0.0008447284, 0.0191095072, 0.9817352212],
];
pub fn dot(a: Rgb, b: Rgb) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn transform(matrix: Matrix, rgb: Rgb) -> Rgb {
    matrix.map(|row| dot(row, rgb))
}
pub fn srgb_to_linear(x: f64) -> f64 {
    let x = x.clamp(0., 1.);
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}
pub fn linear_to_srgb(x: f64) -> f64 {
    let x = x.clamp(0., 1.);
    if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.powf(1. / 2.4) - 0.055
    }
}
const M1: f64 = 2610. / 16384.;
const M2: f64 = 2523. / 32.;
const C1: f64 = 3424. / 4096.;
const C2: f64 = 2413. / 128.;
const C3: f64 = 2392. / 128.;
pub fn pq_to_nits(pq: f64) -> f64 {
    let p = pq.clamp(0., 1.).powf(1. / M2);
    10000. * ((p - C1).max(0.) / (C2 - C3 * p)).powf(1. / M1)
}
pub fn nits_to_pq(nits: f64) -> f64 {
    let x = (nits / 10000.).clamp(0., 1.);
    if x == 0. {
        return 0.;
    }
    let p = x.powf(M1);
    ((C1 + C2 * p) / (1. + C3 * p)).powf(M2)
}
pub fn roll_highlights(mut rgb: Rgb, peak_nits: f64, knee_nits: f64) -> Rgb {
    let y = dot(rgb, BT2020_LUMA);
    let peak = peak_nits / NITS_PER_UNIT;
    let knee = knee_nits / NITS_PER_UNIT;
    if y > knee {
        let excess = y - knee;
        let headroom = peak - knee;
        let factor = (knee + headroom * excess / (excess + headroom)) / y;
        for x in &mut rgb {
            *x *= factor;
        }
    }
    rgb
}
pub fn fit_gamut(mut rgb: Rgb, weights: Rgb, maximum: f64) -> Rgb {
    let neutral = dot(rgb, weights).clamp(0., maximum);
    let mut saturation = 1f64;
    for x in rgb {
        if x < 0. {
            saturation = saturation.min(neutral / (neutral - x));
        } else if x > maximum {
            saturation = saturation.min((maximum - neutral) / (x - neutral));
        }
    }
    for x in &mut rgb {
        *x = (neutral + saturation * (*x - neutral)).clamp(0., maximum);
    }
    rgb
}
pub fn hlg_inverse(v: f64) -> f64 {
    let (a, b, c, beta) = (0.17883277, 0.28466892, 0.55991073, 0.010710213523);
    let e = (1. - beta) * v.clamp(0., 1.) + beta;
    if e <= 0.5 {
        e * e / 3.
    } else {
        (((e - c) / a).exp() + b) / 12.
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shoulder {
    pub knee: f64,
    pub inverse_span: f64,
}
impl Default for Shoulder {
    fn default() -> Self {
        Self {
            knee: -1.,
            inverse_span: 0.,
        }
    }
}
pub fn source_shoulder(c: ColorDescription, dest_nits: f64, white_nits: f64) -> Shoulder {
    if !matches!(
        c.transfer,
        ColorTransfer::Pq | ColorTransfer::Hlg | ColorTransfer::Scrgb
    ) {
        return Shoulder::default();
    }
    let valid = |n: u32| n > 0 && n <= 10000;
    let source = if valid(c.max_cll) {
        c.max_cll as f64
    } else if valid(c.mastering_max) {
        c.mastering_max as f64
    } else if c.transfer == ColorTransfer::Hlg {
        1000.
    } else {
        0.
    };
    if source > 0. && source <= dest_nits {
        return Shoulder::default();
    }
    let mut ratio = 0.75;
    if valid(c.max_fall) && (source == 0. || c.max_fall as f64 <= source) {
        ratio = (c.max_fall as f64 / dest_nits).clamp(0.65, 0.85);
    }
    let peak = dest_nits / NITS_PER_UNIT;
    let knee = peak.min((ratio * peak).max(white_nits / NITS_PER_UNIT));
    if knee >= peak {
        return Shoulder {
            knee: peak,
            inverse_span: 0.,
        };
    }
    let coeff = 1. / (peak - knee)
        - if source > 0. {
            1. / (source / NITS_PER_UNIT - knee)
        } else {
            0.
        };
    Shoulder {
        knee,
        inverse_span: coeff.max(0.),
    }
}
pub fn map_source(mut rgb: Rgb, curve: Shoulder, peak: f64) -> Rgb {
    let y = dot(rgb, BT2020_LUMA);
    if curve.knee >= 0. && y > curve.knee {
        let x = y - curve.knee;
        let mapped = peak.min(curve.knee + x / (1. + x * curve.inverse_span));
        for v in &mut rgb {
            *v *= mapped / y;
        }
    }
    rgb
}
pub fn to_working(
    encoded: Rgba,
    description: ColorDescription,
    mode: OutputColorMode,
    reference_white_nits: f64,
    peak_nits: f64,
) -> Rgba {
    let alpha = encoded[3].clamp(0., 1.);
    if alpha == 0. {
        return [0.; 4];
    }
    let hdr = mode == OutputColorMode::HdrPq;
    let white = if hdr { reference_white_nits } else { SDR_PEAK } / NITS_PER_UNIT;
    let mut rgb = [0.; 3];
    for i in 0..3 {
        let component = encoded[i] / alpha;
        let x = component.clamp(0., 1.);
        rgb[i] = match description.transfer {
            ColorTransfer::Srgb => srgb_to_linear(x) * white,
            ColorTransfer::Pq => pq_to_nits(x) / NITS_PER_UNIT,
            ColorTransfer::Linear => component * white,
            ColorTransfer::Scrgb => component * 0.8,
            ColorTransfer::Hlg => hlg_inverse(x),
            ColorTransfer::Gamma22 => x.powf(2.2) * white,
            ColorTransfer::Gamma24 => x.powf(2.4) * white,
            ColorTransfer::Gamma26 => x.powf(2.6) * white,
            ColorTransfer::Bt1886 => {
                let b = 0.0001f64.powf(1. / 2.4);
                (b + (1. - b) * x).powf(2.4) * white
            }
        };
    }
    rgb = match description.primaries {
        ColorPrimaries::Srgb => transform(SRGB_TO_BT2020, rgb),
        ColorPrimaries::DisplayP3 => transform(DISPLAY_P3_TO_BT2020, rgb),
        ColorPrimaries::DciP3 => transform(DCI_P3_TO_BT2020, rgb),
        ColorPrimaries::Bt2020 => rgb,
    };
    if description.transfer == ColorTransfer::Hlg {
        let gain = 10. * dot(rgb, BT2020_LUMA).max(0.).powf(0.2);
        for v in &mut rgb {
            *v *= gain;
        }
    }
    let peak = if hdr { peak_nits } else { SDR_PEAK };
    rgb = map_source(
        rgb,
        source_shoulder(
            description,
            peak,
            if hdr { reference_white_nits } else { 0. },
        ),
        peak / NITS_PER_UNIT,
    );
    [rgb[0] * alpha, rgb[1] * alpha, rgb[2] * alpha, alpha]
}
pub fn source_over(source: Rgba, destination: Rgba) -> Rgba {
    std::array::from_fn(|i| source[i] + destination[i] * (1. - source[3]))
}
pub fn resolve(
    working: Rgba,
    mode: OutputColorMode,
    peak_nits: f64,
    _reference_white_nits: f64,
) -> Rgba {
    let alpha = working[3].clamp(0., 1.);
    if alpha == 0. {
        return [0.; 4];
    }
    let mut rgb = [working[0] / alpha, working[1] / alpha, working[2] / alpha];
    if mode == OutputColorMode::HdrPq {
        rgb = fit_gamut(rgb, BT2020_LUMA, peak_nits / NITS_PER_UNIT);
        rgb = rgb.map(|x| nits_to_pq(x * NITS_PER_UNIT));
    } else {
        rgb = fit_gamut(transform(BT2020_TO_SRGB, rgb), SRGB_LUMA, 1.);
        rgb = rgb.map(linear_to_srgb);
    }
    [rgb[0] * alpha, rgb[1] * alpha, rgb[2] * alpha, alpha]
}
