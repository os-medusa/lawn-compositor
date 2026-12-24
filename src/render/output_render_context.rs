// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/display/root_window_transformers.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original src/render/output_render_context.h.
use super::color_description::OutputColorMode;
use lawn_toolkit::base::geometry::{Rect, Size};

#[derive(Clone, Debug, PartialEq)]
pub struct OutputRenderContext {
    pub output_id: String,
    pub logical_viewport: Rect,
    pub native_target_size: Size,
    pub scale: f64,
    pub transform: u32,
    pub frame: u64,
    pub native_content_rect: Rect,
    pub color_mode: OutputColorMode,
    pub peak_luminance: f32,
    pub reference_white: f32,
    pub has_hdr_content: bool,
}

impl Default for OutputRenderContext {
    fn default() -> Self {
        Self {
            output_id: String::new(),
            logical_viewport: Rect::default(),
            native_target_size: Size::default(),
            scale: 1.0,
            transform: 0,
            frame: 0,
            native_content_rect: Rect::default(),
            color_mode: OutputColorMode::Sdr,
            peak_luminance: 1000.0,
            reference_white: 203.0,
            has_hdr_content: false,
        }
    }
}
