// SPDX-License-Identifier: BSD-3-Clause
//! Offline compiled Vulkan SDR shaders derived from the canonical GLES sources.
//!
//! The interface is fixed by ci/compile-vulkan-shaders.py and reflected from
//! actual Vulkan SPIR-V. No runtime GLSL compiler is required.

pub const COLOR_VERTEX: &[u32] = &include!("vulkan_shaders/color_vert.rs");
pub const COLOR_FRAGMENT: &[u32] = &include!("vulkan_shaders/color_frag.rs");
pub const TEXTURE_VERTEX: &[u32] = &include!("vulkan_shaders/texture_vert.rs");
pub const TEXTURE_FRAGMENT: &[u32] = &include!("vulkan_shaders/texture_frag.rs");

/// Standard-layout fragment draw block (descriptor set 0, binding 0).
pub const DRAW_UNIFORM_SIZE: usize = 608;
pub const CLIP_COUNT: usize = 0;
pub const OUTPUT_TRANSFORM: usize = 4;
pub const CONTINUOUS_CORNERS: usize = 8;
pub const OUTLINE_WIDTH: usize = 12;
pub const VIEWPORT_RECT: usize = 16;
pub const OUTLINE_BOUNDS: usize = 32;
pub const OUTLINE_RADIUS: usize = 48;
pub const CLIPS: usize = 64;
pub const CLIP_RADII: usize = 320;
pub const CLIP_ARRAY_STRIDE: usize = 16;
pub const COLOR: usize = 576;
pub const ALPHA: usize = 592;
pub const SWIZZLE: usize = 596;
pub const HAS_ALPHA: usize = 600;

// The texture vertex module is shared by both effect fragments. These modules
// alone do not enable effects; the renderer must own sampled image lifetimes,
// attachment transitions and existing effect resource/geometry semantics.
pub const CROSSFADE_FRAGMENT: &[u32] = &include!("vulkan_shaders/crossfade_frag.rs");
pub const BLUR_FRAGMENT: &[u32] = &include!("vulkan_shaders/blur_frag.rs");

/// Crossfade block uses the same clip fields and array strides through 575.
pub const CROSSFADE_UNIFORM_SIZE: usize = 672;
pub const FROM_TRANSFORM: usize = 576;
pub const TO_TRANSFORM: usize = 592;
pub const FROM_BOUNDS: usize = 608;
pub const TO_BOUNDS: usize = 624;
pub const CROSSFADE_FLAGS: usize = 640;
pub const CROSSFADE_BLEND: usize = 656;
pub const CROSSFADE_ALPHA: usize = 660;
/// Separable blur block (set 0, binding 0; single sampler binding 1).
pub const BLUR_UNIFORM_SIZE: usize = 272;
pub const BLUR_STEP: usize = 0;
pub const BLUR_CENTER_WEIGHT: usize = 8;
pub const BLUR_TAP_COUNT: usize = 12;
pub const BLUR_CLAMP: usize = 16;
pub const BLUR_TAPS: usize = 32;
pub const BLUR_TAP_STRIDE: usize = 16;

/// Backdrop capture and shape inputs are separate from the color attachment.
/// Their native image views and all intermediate pass lifetimes are owned by
/// the renderer. Shared top-left sampling contract is in the shader README.
pub const MASK_FRAGMENT: &[u32] = &include!("vulkan_shaders/mask_frag.rs");
pub const GLASS_FRAGMENT: &[u32] = &include!("vulkan_shaders/glass_frag.rs");
pub const MASK_UNIFORM_SIZE: usize = 1456;
pub const MASK_SAMPLE_RECT: usize = 576;
pub const MASK_SIZE: usize = 592;
pub const MASK_RADIUS: usize = 600;
pub const MASK_OPACITY: usize = 604;
pub const MASK_CLAMP: usize = 608;
pub const MASK_HAS_SHAPE: usize = 624;
pub const MASK_FILL_MODE: usize = 628;
pub const MASK_FILL_TINT: usize = 640;
pub const MASK_FILL_COLOR: usize = 656;
pub const MASK_AURA_COUNT: usize = 672;
pub const MASK_AURA_SPREAD: usize = 676;
pub const MASK_AURA_RECTS: usize = 688;
pub const MASK_AURA_PARAMS: usize = 1072;
pub const MASK_AURA_STRIDE: usize = 16;

pub const GLASS_UNIFORM_SIZE: usize = 768;
pub const GLASS_SAMPLE_RECT: usize = 576;
pub const GLASS_SAMPLE_LIMIT: usize = 592;
pub const GLASS_SIZE: usize = 600;
pub const GLASS_COVERAGE: usize = 608;
pub const GLASS_BACKDROP_SIZE: usize = 616;
pub const GLASS_RADIUS: usize = 624;
pub const GLASS_BEVEL: usize = 628;
pub const GLASS_DEPTH: usize = 632;
pub const GLASS_ETA: usize = 636;
pub const GLASS_PROFILE: usize = 640;
pub const GLASS_DISPLACEMENT: usize = 644;
pub const GLASS_CHROMA: usize = 648;
pub const GLASS_LIGHT: usize = 656;
pub const GLASS_SPECULAR: usize = 672;
pub const GLASS_AMBIENT: usize = 688;
pub const GLASS_SATURATION: usize = 696;
pub const GLASS_RIM: usize = 704;
pub const GLASS_RIM_REFLECTS: usize = 712;
pub const GLASS_OPACITY: usize = 716;
pub const GLASS_TINT: usize = 720;
pub const GLASS_LENS: usize = 736;
pub const GLASS_HAS_SHAPE: usize = 752;
