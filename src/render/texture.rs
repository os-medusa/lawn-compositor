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

/// Original texture opacity and debug label, shared with the scene node.
#[derive(Default, Debug)]
pub struct TextureMetadata {
    pub content_opaque: std::cell::Cell<bool>,
    pub label: std::cell::Cell<Option<&'static str>>,
}

pub trait Texture: downcast_rs::Downcast {
    fn metadata(&self) -> &TextureMetadata;
    fn size(&self) -> lawn_toolkit::base::geometry::Size;
    fn format(&self) -> PixelFormat {
        PixelFormat::Rgba8888
    }
}

downcast_rs::impl_downcast!(Texture);

pub fn labelled(
    texture: Option<Box<dyn Texture>>,
    label: &'static str,
) -> Option<Box<dyn Texture>> {
    if let Some(texture) = &texture {
        texture.metadata().label.set(Some(label));
    }
    texture
}
