// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Pixel formats from the pinned render/texture.h. Texture implementations
//! will be connected to the original GLES renderer in a separate slice.

/// Increasing byte address order; wl_shm ARGB8888 is Bgra8888.
/// Alpha is premultiplied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PixelFormat {
    Rgba8888,
    Rgbx8888,
    Bgra8888,
    Bgrx8888,
    /// Little-endian 32-bit word, bits 29:20 R, 19:10 G, 9:0 B.
    Xrgb2101010,
}

impl PixelFormat {
    pub const fn has_alpha(self) -> bool {
        matches!(self, Self::Rgba8888 | Self::Bgra8888)
    }

    pub const fn is_bgr(self) -> bool {
        matches!(self, Self::Bgra8888 | Self::Bgrx8888 | Self::Xrgb2101010)
    }
}

/// Original Texture virtual metadata used by importers. Native rendering and
/// the opacity/debug label state are connected with the actual renderer.
pub trait Texture {
    fn size(&self) -> lawn_toolkit::base::geometry::Size;
    fn format(&self) -> PixelFormat {
        PixelFormat::Rgba8888
    }
}
