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
