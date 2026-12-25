// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::shell_data::glass_fixed;
use crate::{
    core::look::{ComponentStyle, GlassMaterial, RimStyle, ShellStyle},
    render::{
        glass::{GlassParams, GlassRim},
        renderer::opaque_backdrop,
    },
};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellComponent {
    DockTooltip,
    MenubarPanel,
    ControlCenter,
    Osd,
}
fn style_state() -> &'static Mutex<(ShellStyle, u64)> {
    static STATE: OnceLock<Mutex<(ShellStyle, u64)>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new((ShellStyle::default(), 0)))
}
pub fn shell_style() -> ShellStyle {
    style_state().lock().unwrap().0.clone()
}
pub fn set_shell_style(style: &ShellStyle) {
    let mut state = style_state().lock().unwrap();
    state.0 = style.clone();
    state.1 = state.1.wrapping_add(1);
}
pub fn shell_style_generation() -> u64 {
    style_state().lock().unwrap().1
}
fn component_style(style: &ShellStyle, component: ShellComponent) -> &ComponentStyle {
    match component {
        ShellComponent::DockTooltip => &style.dock_tooltip,
        ShellComponent::MenubarPanel => &style.menubar_panel,
        ShellComponent::ControlCenter => &style.control_center.component,
        ShellComponent::Osd => &style.osd.component,
    }
}
fn color_component(value: f64) -> f32 {
    glass_fixed((value.clamp(0., 1.) * 65535.).round() / 65535.)
}
fn with_material(material: &GlassMaterial, built_in: GlassParams, dark: bool) -> GlassParams {
    if *material == GlassMaterial::default() || opaque_backdrop().is_some() {
        return built_in;
    }
    let mut glass = built_in;
    if let Some(v) = material.blur {
        glass.blur_sigma = glass_fixed(v);
    }
    if let Some(v) = material.refraction {
        glass.displacement = glass_fixed(v);
    }
    if let Some(v) = material.chroma {
        glass.chroma = glass_fixed(v);
    }
    if let Some(v) = material.saturation {
        glass.saturation = glass_fixed(v);
    }
    if let Some(v) = material.rim {
        glass.rim = glass_fixed(v);
    }
    if let Some(v) = material.rim_style {
        glass.rim_style = glass_rim(v);
    }
    if let Some(v) = material.bevel {
        glass.bevel = glass_fixed(v);
        glass.depth = glass_fixed(v * 16. / 14.);
    }
    if let Some(v) = material.depth {
        glass.depth = glass_fixed(v);
    }
    if let Some(v) = material.profile {
        glass.profile = glass_fixed(v);
    }
    if let Some(tint) = if dark {
        material.tint_dark
    } else {
        material.tint_light
    } {
        glass.tint_red = color_component(tint.red);
        glass.tint_green = color_component(tint.green);
        glass.tint_blue = color_component(tint.blue);
        glass.tint_alpha = color_component(tint.alpha);
    }
    glass
}
pub fn component_glass(
    component: ShellComponent,
    built_in: GlassParams,
    dark: bool,
) -> GlassParams {
    let style = style_state().lock().unwrap();
    with_material(
        &component_style(&style.0, component).material,
        built_in,
        dark,
    )
}
pub fn module_glass(built_in: GlassParams, dark: bool) -> GlassParams {
    let style = style_state().lock().unwrap();
    let center = &style.0.control_center;
    with_material(
        &center.module,
        with_material(&center.material, built_in, dark),
        dark,
    )
}
pub fn media_glass(built_in: GlassParams, dark: bool) -> GlassParams {
    let style = style_state().lock().unwrap();
    let center = &style.0.control_center;
    with_material(
        &center.media,
        with_material(
            &center.module,
            with_material(&center.material, built_in, dark),
            dark,
        ),
        dark,
    )
}
pub fn glass_rim(style: RimStyle) -> GlassRim {
    match style {
        RimStyle::Line => GlassRim::Line,
        RimStyle::Reflection => GlassRim::Reflection,
    }
}
pub fn component_radius(component: ShellComponent, built_in: f64) -> f64 {
    component_style(&style_state().lock().unwrap().0, component)
        .radius
        .map(f64::round)
        .unwrap_or(built_in)
}
