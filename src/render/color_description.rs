// SPDX-License-Identifier: BSD-3-Clause

//! Original src/render/color_description.h (metadata, not colour conversion).

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ColorPrimaries {
    #[default]
    Srgb,
    Bt2020,
    DisplayP3,
    DciP3,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ColorTransfer {
    #[default]
    Srgb,
    Pq,
    Linear,
    Hlg,
    Gamma22,
    Gamma24,
    Gamma26,
    Bt1886,
    /// Absolute linear, 1.0 = 80 cd/m².
    Scrgb,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ColorDescription {
    pub primaries: ColorPrimaries,
    pub transfer: ColorTransfer,
    /// Absolute cd/m²; zero means not supplied.
    pub max_cll: u32,
    pub max_fall: u32,
    pub mastering_max: u32,
    /// Zero uses the transfer-function default.
    pub reference_white: u32,
}

/// Common recommendation for a logical desktop shown on several real sinks.
pub fn common_output_encoding(a: ColorDescription, b: ColorDescription) -> ColorDescription {
    if a == b {
        return a;
    }
    if a.transfer != b.transfer || a.primaries != b.primaries {
        return ColorDescription::default();
    }
    let peak = |c: ColorDescription| {
        if c.mastering_max != 0 {
            c.mastering_max
        } else if c.transfer == ColorTransfer::Pq {
            10_000
        } else {
            80
        }
    };
    let mut common = if peak(a) <= peak(b) { a } else { b };
    if a.reference_white != b.reference_white {
        let white = |c: ColorDescription| {
            if c.reference_white != 0 {
                c.reference_white
            } else if c.transfer == ColorTransfer::Pq {
                203
            } else {
                80
            }
        };
        common.reference_white = white(a).min(white(b));
    }
    common
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OutputColorMode {
    #[default]
    Sdr,
    HdrPq,
}
