// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Original DockWindow::glass / cornerRadius and local material helpers.
use super::dock_settings::Style;
use crate::{
    core::look::{GlassColor, TintRamp},
    render::{glass::GlassParams, renderer::opaque_backdrop},
    shell::{
        shell_data::{fishui_glass, glass_fixed},
        shell_style::{glass_rim, shell_style},
    },
};
use lawn_toolkit::ui::theme::Theme;

const PACE: [f64; 21] = [
    0.000, 0.048, 0.116, 0.174, 0.249, 0.314, 0.361, 0.398, 0.435, 0.469, 0.500, 0.587, 0.630,
    0.666, 0.701, 0.739, 0.781, 0.827, 0.879, 0.931, 1.000,
];
pub fn glass_amount(tint: f64) -> f64 {
    let last = PACE.len() - 1;
    let x = tint.clamp(0., 1.) * last as f64;
    let index = (x.floor() as usize).min(last - 1);
    PACE[index] + (x - index as f64) * (PACE[index + 1] - PACE[index])
}
pub fn glass_blend(amount: f64, clear_value: f64, default_value: f64, tinted_value: f64) -> f64 {
    let d0 = 2. * (default_value - clear_value);
    let d1 = 2. * (tinted_value - default_value);
    let middle = if d0 * d1 > 0. {
        2. * d0 * d1 / (d0 + d1)
    } else {
        0.
    };
    let upper = amount > 0.5;
    let t = if upper { 2. * amount - 1. } else { 2. * amount };
    let y0 = if upper { default_value } else { clear_value };
    let y1 = if upper { tinted_value } else { default_value };
    let m0 = 0.5 * if upper { middle } else { d0 };
    let m1 = 0.5 * if upper { d1 } else { middle };
    let t2 = t * t;
    let t3 = t2 * t;
    (2. * t3 - 3. * t2 + 1.) * y0
        + (t3 - 2. * t2 + t) * m0
        + (3. * t2 - 2. * t3) * y1
        + (t3 - t2) * m1
}
fn component(value: f64) -> f32 {
    glass_fixed((value.clamp(0., 1.) * 65535.).round() / 65535.)
}
pub fn dock_glass(theme: &Theme, tint: f64) -> GlassParams {
    let dark = theme.dark_mode;
    let mut glass = fishui_glass();
    if opaque_backdrop().is_some() {
        let background = theme.background;
        let shade = if dark { 1.0 } else { 1.06 };
        glass.ignores_opaque_backdrop = true;
        glass.blur_sigma = glass_fixed(30.);
        glass.displacement = 0.;
        glass.chroma = 0.;
        glass.saturation = 1.;
        glass.rim = glass_fixed(1.);
        glass.tint_red = component(f64::from(background.r) / 255. / shade);
        glass.tint_green = component(f64::from(background.g) / 255. / shade);
        glass.tint_blue = component(f64::from(background.b) / 255. / shade);
        glass.tint_alpha = component(0.7);
        return glass;
    }
    let amount = glass_amount(tint);
    let blend = |clear, middle, tinted| glass_blend(amount, clear, middle, tinted);
    let ramp = |look: Option<TintRamp>, built_in: TintRamp| {
        let values = look.unwrap_or(built_in);
        blend(values.clear, values.middle, values.tinted)
    };
    let style = shell_style();
    let material = style.dock.material;
    glass.blur_sigma = glass_fixed(ramp(
        material.blur,
        TintRamp {
            clear: 0.6,
            middle: 1.,
            tinted: 8.,
        },
    ));
    glass.displacement = glass_fixed(ramp(
        material.refraction,
        TintRamp {
            clear: 36.,
            middle: 36.,
            tinted: 0.,
        },
    ));
    glass.chroma = glass_fixed(material.chroma.unwrap_or(0.));
    glass.saturation = glass_fixed(ramp(
        material.saturation,
        TintRamp {
            clear: 1.4,
            middle: 1.3,
            tinted: 1.,
        },
    ));
    glass.rim = glass_fixed(material.rim.unwrap_or(1.));
    if let Some(rim) = material.rim_style {
        glass.rim_style = glass_rim(rim);
    }
    if let Some(bevel) = material.bevel {
        glass.bevel = glass_fixed(bevel);
        glass.depth = glass_fixed(bevel * 16. / 14.);
    }
    if let Some(depth) = material.depth {
        glass.depth = glass_fixed(depth);
    }
    if let Some(profile) = material.profile {
        glass.profile = glass_fixed(profile);
    }
    if let Some([clear, middle, tinted]) = if dark {
        material.tint_dark
    } else {
        material.tint_light
    } {
        let alpha = blend(clear.alpha, middle.alpha, tinted.alpha);
        let channel = |value: fn(GlassColor) -> f64| {
            if alpha <= 0. {
                0.
            } else {
                blend(
                    value(clear) * clear.alpha,
                    value(middle) * middle.alpha,
                    value(tinted) * tinted.alpha,
                ) / alpha
            }
        };
        glass.tint_red = component(channel(|c| c.red));
        glass.tint_green = component(channel(|c| c.green));
        glass.tint_blue = component(channel(|c| c.blue));
        glass.tint_alpha = component(alpha);
        return glass;
    }
    let alpha = if dark {
        blend(0.12, 0.29, 0.50)
    } else {
        blend(0.16, 0.25, 0.53)
    };
    let value = (if dark {
        blend(0.046, 0.110, 0.190)
    } else {
        blend(0.060, 0.150, 0.530)
    }) / alpha;
    glass.tint_red = component(value);
    glass.tint_green = component(value);
    glass.tint_blue = component(value);
    glass.tint_alpha = component(alpha);
    glass
}
pub fn corner_radius(style: Style, panel_thickness: f64, metrics_thickness: i32) -> f64 {
    let across = if panel_thickness > 0. {
        panel_thickness
    } else {
        f64::from(metrics_thickness)
    };
    let docked = style == Style::Docked;
    if let Some(radius) = shell_style().dock.radius {
        across * radius * if docked { 20. / 28. } else { 1. }
    } else {
        across * if docked { 20. } else { 28. } / 86.
    }
}
pub fn device_step(scale: f64) -> i32 {
    (1..=8)
        .find(|step| {
            let v = f64::from(*step) * scale;
            (v - v.round()).abs() < 1e-6
        })
        .unwrap_or(1)
}
