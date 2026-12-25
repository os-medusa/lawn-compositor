// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::{
    core::look::{ControlCenterStyle, ModulesStyle, PanelAppearance},
    scene::motion::cubic_bezier,
};
pub const POPUP_MARGIN: i32 = 6;
pub const PANEL_RADIUS: f64 = 16.;
pub const TILE_RADIUS: f64 = 12.;
pub const CARD_HEIGHT: f64 = 56.;
pub const MODULE_CELL: f64 = 64.;
pub const MODULE_GAP: f64 = 12.;
pub const MODULES_MARGIN: i32 = 16;
pub const MODULE_TITLE_WEIGHT: i32 = 700;
pub const MODULE_DETAIL_WEIGHT: i32 = 500;
pub const HEIGHT_DURATION_MS: u64 = 380;
pub fn panel_dark(theme_dark: bool, in_center: bool, style: &ControlCenterStyle) -> bool {
    theme_dark || (in_center && style.appearance == PanelAppearance::Dark)
}
pub fn separate_modules(style: &ControlCenterStyle) -> bool {
    style.modules == ModulesStyle::Separate
}
pub fn glide(t: f64) -> f64 {
    if t <= 0. {
        0.
    } else if t >= 1. {
        1.
    } else {
        cubic_bezier(0.25, 1., 0.5, 1., t)
    }
}
pub fn snap_to_device(value: f64, scale: f64) -> f64 {
    let scale = if scale.is_finite() && scale > 0. {
        scale
    } else {
        1.
    };
    (value * scale).round() / scale
}
use super::control_center_layout::{CenterLayout, Module};
use crate::{
    render::{
        glass::{BackdropItem, GlassParams},
        renderer::opaque_backdrop,
    },
    shell::{
        glass_presence::{GlassPresence, present_item},
        shell_data::{glass_fixed, popup_glass},
        shell_style::{self, ShellComponent},
    },
};
pub fn panel_glass(dark: bool) -> GlassParams {
    if dark {
        popup_glass(0.17, 0.17, 0.19, 0.6)
    } else {
        popup_glass(1., 1., 1., 0.6)
    }
}
pub fn control_center_glass(theme_dark: bool) -> GlassParams {
    let dark = panel_dark(theme_dark, true, &shell_style::shell_style().control_center);
    shell_style::component_glass(ShellComponent::ControlCenter, panel_glass(dark), dark)
}
pub fn module_glass(theme_dark: bool) -> GlassParams {
    let dark = panel_dark(theme_dark, true, &shell_style::shell_style().control_center);
    shell_style::module_glass(panel_glass(dark), dark)
}
pub fn media_glass(theme_dark: bool) -> GlassParams {
    let dark = panel_dark(theme_dark, true, &shell_style::shell_style().control_center);
    shell_style::media_glass(panel_glass(dark), dark)
}
pub fn fitted_glass(mut glass: GlassParams, side: f64) -> GlassParams {
    if side <= 0. {
        return glass;
    }
    let bevel = glass_fixed(side / 2.);
    if bevel < glass.bevel {
        glass.depth = glass_fixed(f64::from(glass.depth * bevel / glass.bevel));
        glass.bevel = bevel;
    }
    glass.displacement = glass.displacement.min(glass_fixed(0.9 * side));
    glass
}
pub fn module_radius() -> f64 {
    shell_style::shell_style()
        .control_center
        .module_radius
        .map_or_else(
            || shell_style::component_radius(ShellComponent::ControlCenter, PANEL_RADIUS),
            f64::round,
        )
}
pub fn media_radius() -> f64 {
    shell_style::shell_style()
        .control_center
        .media_radius
        .map_or_else(module_radius, f64::round)
}
pub fn module_backdrop(theme_dark: bool) -> GlassParams {
    let mut glass = module_glass(theme_dark);
    let frost = shell_style::shell_style().control_center.frost;
    if let Some(spread) = frost.spread
        && spread > 0.
        && opaque_backdrop().is_none()
    {
        glass.aura_spread = spread as f32;
        glass.aura_sigma = frost.blur.map_or(0., glass_fixed);
        glass.aura_joined = true;
        glass.items_read_aura = false;
        glass.aura_tint[3] = frost.shade.unwrap_or(0.) as f32;
    }
    glass
}
pub fn append_glass(
    layout: &CenterLayout,
    theme_dark: bool,
    opacity: f32,
    presence: GlassPresence,
    skip: Option<Module>,
) -> Vec<BackdropItem> {
    if opacity <= 0. {
        return vec![];
    }
    let style = shell_style::shell_style()
        .control_center
        .presence
        .unwrap_or_default();
    layout
        .placements
        .iter()
        .filter(|p| Some(p.module) != skip && !p.bounds.is_empty())
        .map(|p| {
            let (circular, radius) = match p.module {
                Module::Privacy => (true, p.bounds.height() / 2.),
                Module::Card(_) => (true, MODULE_CELL / 2.),
                Module::Media => (false, media_radius().min(p.bounds.height() / 2.)),
                _ => (false, module_radius().min(p.bounds.height() / 2.)),
            };
            let material = if p.module == Module::Media {
                media_glass(theme_dark)
            } else {
                module_glass(theme_dark)
            };
            let fitted = fitted_glass(material, p.bounds.width().min(p.bounds.height()));
            present_item(
                BackdropItem {
                    rect: p.bounds,
                    radius,
                    circular,
                    opacity,
                    ..Default::default()
                },
                fitted,
                &style,
                presence,
            )
        })
        .collect()
}
