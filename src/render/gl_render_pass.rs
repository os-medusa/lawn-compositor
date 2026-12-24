// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Source render-pass geometry and blend contract. Native nested capture,
//! framebuffer/state guards, backdrop sources and readback are added here.
use lawn_toolkit::base::geometry::{PointF, Size};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlendMode {
    #[default]
    SourceOver,
    Copy,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GlRenderPass {
    viewport: Size,
    offset: PointF,
    blend_mode: BlendMode,
}
impl GlRenderPass {
    pub fn viewport(&self) -> Size {
        self.viewport
    }
    pub fn offset(&self) -> PointF {
        self.offset
    }
    pub fn blend_mode(&self) -> BlendMode {
        self.blend_mode
    }
    pub fn set_geometry(&mut self, viewport: Size, offset: PointF) {
        self.viewport = viewport;
        self.offset = offset;
    }
    pub fn set_blend_mode(&mut self, mode: BlendMode) {
        self.blend_mode = mode;
    }
}
