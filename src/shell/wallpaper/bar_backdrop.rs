// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::{
    base::geometry::Rect,
    ui::{
        bitmap::{Bitmap, Format},
        geometry::Color,
    },
};
pub const BAR_HEIGHT: i32 = 32;
pub const GRADIENT_HEIGHT: i32 = BAR_HEIGHT * 3;
const SAMPLE_WIDTH: i32 = 256;
const BUSY_DETAIL: f64 = 8.;
const BUSY_LIGHT_FOREGROUND_LUMINANCE: f64 = 0.45;
const PALE_LUMINANCE: f64 = 0.6;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    pub valid: bool,
    pub red: f64,
    pub green: f64,
    pub blue: f64,
    pub detail: f64,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub use_light_foreground: bool,
    pub gradient_visible: bool,
    pub gradient_color: Color,
    pub mean_color: Color,
}

pub fn relative_luminance(red: f64, green: f64, blue: f64) -> f64 {
    let linear = |value: f64| {
        let value = value / 255.;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(red) + 0.7152 * linear(green) + 0.0722 * linear(blue)
}
pub fn prefers_white(luminance: f64) -> bool {
    1.05 / (luminance + 0.05) >= 3.
}
fn grey(pixel: u32) -> i64 {
    i64::from((((pixel >> 16) & 0xff) * 11 + ((pixel >> 8) & 0xff) * 16 + (pixel & 0xff) * 5) / 32)
}
pub fn strip<'a>(screen_image: &Bitmap<'a>, bar_height: i32) -> Bitmap<'a> {
    if screen_image.is_null() {
        return Bitmap::default();
    }
    let rows = bar_height.clamp(1, screen_image.height());
    let band = screen_image.copy(Rect::new(0, 0, screen_image.width(), rows));
    let width = SAMPLE_WIDTH.min(band.width());
    let height = ((f64::from(width) * f64::from(band.height()) / f64::from(band.width())).round()
        as i32)
        .clamp(1, band.height());
    band.scaled(width, height, true)
        .converted(Format::Argb32Premultiplied)
}
pub fn sample_image(screen_image: &Bitmap<'_>, bar_height: i32) -> Sample {
    sample_strip(&strip(screen_image, bar_height))
}
pub fn sample_strip(image: &Bitmap<'_>) -> Sample {
    if image.is_null() {
        return Sample::default();
    }
    let (mut red, mut green, mut blue, mut detail, mut detail_count) =
        (0i64, 0i64, 0i64, 0i64, 0i64);
    for y in 0..image.height() {
        for x in 0..image.width() {
            let pixel = image.pixel(x, y) | 0xff000000;
            red += i64::from((pixel >> 16) & 0xff);
            green += i64::from((pixel >> 8) & 0xff);
            blue += i64::from(pixel & 0xff);
            if x > 0 {
                detail += (grey(pixel) - grey(image.pixel(x - 1, y))).abs();
                detail_count += 1;
            }
            if y > 0 {
                detail += (grey(pixel) - grey(image.pixel(x, y - 1))).abs();
                detail_count += 1;
            }
        }
    }
    let pixels = i64::from(image.width()) * i64::from(image.height());
    if pixels == 0 {
        return Sample::default();
    }
    Sample {
        valid: true,
        red: red as f64 / pixels as f64,
        green: green as f64 / pixels as f64,
        blue: blue as f64 / pixels as f64,
        detail: if detail_count > 0 {
            detail as f64 / detail_count as f64
        } else {
            0.
        },
    }
}
pub fn sample_color(color: Color) -> Sample {
    Sample {
        valid: true,
        red: f64::from(color.r),
        green: f64::from(color.g),
        blue: f64::from(color.b),
        detail: 0.,
    }
}
pub fn style_for_sample(sample: Sample) -> Style {
    if !sample.valid {
        return Style::default();
    }
    let mean_color = Color {
        r: sample.red.round() as u8,
        g: sample.green.round() as u8,
        b: sample.blue.round() as u8,
        a: 255,
    };
    let luminance = relative_luminance(sample.red, sample.green, sample.blue);
    let (use_light_foreground, gradient_visible) = if sample.detail >= BUSY_DETAIL {
        (luminance < BUSY_LIGHT_FOREGROUND_LUMINANCE, true)
    } else {
        let light = prefers_white(luminance);
        (light, !light && luminance < PALE_LUMINANCE)
    };
    let gradient_color = if gradient_visible {
        if use_light_foreground {
            Color {
                r: 0,
                g: 0,
                b: 0,
                a: 77,
            }
        } else {
            Color {
                r: 255,
                g: 255,
                b: 255,
                a: 115,
            }
        }
    } else {
        Color::default()
    };
    Style {
        use_light_foreground,
        gradient_visible,
        gradient_color,
        mean_color,
    }
}
