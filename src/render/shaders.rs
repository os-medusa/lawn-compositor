// SPDX-License-Identifier: BSD-3-Clause
//! Original shader text embedded at compile time; no GLSL is rewritten.
pub const BLUR_FRAGMENT_SHADER: &str = include_str!("shaders/blur_fragment_shader.glsl");
pub const BLUR_MASK_FRAGMENT_SHADER: &str = include_str!("shaders/blur_mask_fragment_shader.glsl");
pub const CLIPPED_MAIN: &str = include_str!("shaders/clipped_main.glsl");
pub const CLIPPED_PRECISION: &str = include_str!("shaders/clipped_precision.glsl");
pub const COLOR_FRAGMENT_SHADER: &str = include_str!("shaders/color_fragment_shader.glsl");
pub const COLOR_VERTEX_SHADER: &str = include_str!("shaders/color_vertex_shader.glsl");
pub const CROSSFADE_FRAGMENT_SHADER: &str = include_str!("shaders/crossfade_fragment_shader.glsl");
pub const EXTERNAL_EXTENSION: &str = include_str!("shaders/external_extension.glsl");
pub const EXTERNAL_FRAGMENT_SHADER: &str = include_str!("shaders/external_fragment_shader.glsl");
pub const GLASS_FRAGMENT_SHADER: &str = include_str!("shaders/glass_fragment_shader.glsl");
pub const HDR_COLOR: &str = include_str!("shaders/hdr_color.glsl");
pub const HDR_RESOLVE_FRAGMENT_SHADER: &str =
    include_str!("shaders/hdr_resolve_fragment_shader.glsl");
pub const ROUNDED_CLIP: &str = include_str!("shaders/rounded_clip.glsl");
pub const TEXTURE_FRAGMENT_SHADER: &str = include_str!("shaders/texture_fragment_shader.glsl");
pub const TEXTURE_VERTEX_SHADER: &str = include_str!("shaders/texture_vertex_shader.glsl");
