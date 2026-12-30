// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Material and capture contracts from src/render/glass.h.
use lawn_toolkit::base::geometry::RectF;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GlassRim {
    #[default]
    Line,
    Reflection,
}

/// Lengths are logical pixels and angles are degrees; defaults are the shell material.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlassParams {
    pub enabled: bool,
    pub blur_sigma: f32,
    pub bevel: f32,
    pub depth: f32,
    pub ior: f32,
    pub profile: f32,
    pub displacement: f32,
    pub chroma: f32,
    pub light_angle: f32,
    pub specular_intensity: f32,
    pub shininess: f32,
    pub sheen: f32,
    pub ambient_occlusion: f32,
    pub ambient_occlusion_radius: f32,
    pub saturation: f32,
    pub rim: f32,
    pub rim_style: GlassRim,
    pub tint_red: f32,
    pub tint_green: f32,
    pub tint_blue: f32,
    pub tint_alpha: f32,
    pub opacity: f32,
    pub plain_sigma: f32,
    /// Premultiplied; fill_mode blends a straight colour over it.
    pub fill_tint: [f32; 4],
    pub fill_mode: i32,
    pub fill_color: [f32; 4],
    /// Shell-only, never set by the wire protocol.
    pub ignores_opaque_backdrop: bool,
    pub aura_spread: f32,
    /// Straight RGBA tint blended over the blurred aura.
    pub aura_tint: [f32; 4],
    pub aura_sigma: f32,
    pub aura_joined: bool,
    pub aura_opacity: f32,
    pub items_read_aura: bool,
    /// Zero selects the original full capture support.
    pub sample_reach: f32,
}

impl Default for GlassParams {
    fn default() -> Self {
        Self {
            enabled: false,
            blur_sigma: 1.2,
            bevel: 14.0,
            depth: 16.0,
            ior: 1.7,
            profile: 2.5,
            displacement: 36.0,
            chroma: 0.05,
            light_angle: 50.0,
            specular_intensity: 0.0,
            shininess: 42.0,
            sheen: 0.0,
            ambient_occlusion: 0.0,
            ambient_occlusion_radius: 4.0,
            saturation: 1.0,
            rim: 0.0,
            rim_style: GlassRim::Line,
            tint_red: 1.0,
            tint_green: 1.0,
            tint_blue: 1.0,
            tint_alpha: 0.12,
            opacity: 1.0,
            plain_sigma: 30.0,
            fill_tint: [0.0; 4],
            fill_mode: 0,
            fill_color: [0.0; 4],
            ignores_opaque_backdrop: false,
            aura_spread: 0.0,
            aura_tint: [0.0; 4],
            aura_sigma: 0.0,
            aura_joined: false,
            aura_opacity: 1.0,
            items_read_aura: true,
            sample_reach: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackdropBlend {
    #[default]
    None,
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

/// A backdrop captured and blurred for a serves b unchanged.
pub fn samples_alike(a: &GlassParams, b: &GlassParams) -> bool {
    a.enabled == b.enabled
        && a.blur_sigma == b.blur_sigma
        && a.plain_sigma == b.plain_sigma
        && a.ignores_opaque_backdrop == b.ignores_opaque_backdrop
        && a.aura_spread == b.aura_spread
        && a.aura_sigma == b.aura_sigma
        && a.sample_reach == b.sample_reach
}

/// One rounded glass region within the surface's multi-region backdrop.
#[derive(Clone, Debug, PartialEq)]
pub struct BackdropItem {
    pub rect: RectF,
    pub radius: f64,
    pub opacity: f32,
    pub circular: bool,
    /// Empty uses the surface clip.
    pub clip: RectF,
    /// Item-specific material; blur and aura remain the surface's.
    pub glass: Option<GlassParams>,
}

impl BackdropItem {
    pub(crate) fn material_override(&self) -> Option<&GlassParams> {
        self.glass.as_ref().filter(|g| g.enabled)
    }
}

impl Default for BackdropItem {
    fn default() -> Self {
        Self {
            rect: RectF::default(),
            radius: 0.0,
            opacity: 1.0,
            circular: false,
            clip: RectF::default(),
            glass: None,
        }
    }
}
