// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source ShellWindow PanelBuffer/BitmapBuffer on the real SurfaceBuffer seam.
use super::{
    buffer::Buffer,
    surface::{SurfaceBuffer, sealed::Sealed},
};
use crate::{
    render::texture::{PixelFormat, Texture},
    shell::shell_window_frame::SharedPanelBuffer,
};
use lawn_toolkit::{
    base::geometry::Size,
    ui::bitmap::{Bitmap, Format},
};
use std::rc::Rc;

/// Native surface adapter keeps the existing frame PanelBuffer's identity
/// and texture. The ShellWindow owns one adapter for each distinct panel.
pub struct ShellPanelBuffer<T: Texture> {
    panel: SharedPanelBuffer<T>,
    buffer: Buffer,
}
impl<T: Texture> ShellPanelBuffer<T> {
    pub fn new(panel: SharedPanelBuffer<T>) -> Rc<Self> {
        Rc::new(Self {
            panel,
            buffer: Buffer::new(true),
        })
    }
    pub fn panel(&self) -> &SharedPanelBuffer<T> {
        &self.panel
    }
}
impl<T: Texture> Sealed for ShellPanelBuffer<T> {}
impl<T: Texture> SurfaceBuffer for ShellPanelBuffer<T> {
    fn buffer(&self) -> &Buffer {
        &self.buffer
    }
    fn size(&self) -> Size {
        self.panel.borrow().size()
    }
    fn format(&self) -> PixelFormat {
        PixelFormat::Rgba8888
    }
    fn stride(&self) -> i32 {
        0
    }
    fn with_pixel_access(&self, _: &mut dyn FnMut(*const u8, usize)) -> Option<bool> {
        None
    }
    fn shared_texture(&self) -> Option<Rc<dyn Texture>> {
        self.panel
            .borrow()
            .texture()
            .map(|texture| texture as Rc<dyn Texture>)
    }
}
/// Original own-pixel cursor/shell buffer, converted to premultiplied ARGB32.
pub struct ShellBitmapBuffer {
    bitmap: Bitmap<'static>,
    buffer: Buffer,
}
impl ShellBitmapBuffer {
    pub fn new(bitmap: Bitmap<'static>) -> Rc<Self> {
        Rc::new(Self {
            bitmap: bitmap.converted(Format::Argb32Premultiplied),
            buffer: Buffer::new(true),
        })
    }
}
impl Sealed for ShellBitmapBuffer {}
impl SurfaceBuffer for ShellBitmapBuffer {
    fn buffer(&self) -> &Buffer {
        &self.buffer
    }
    fn size(&self) -> Size {
        self.bitmap.size()
    }
    fn format(&self) -> PixelFormat {
        PixelFormat::Bgra8888
    }
    fn stride(&self) -> i32 {
        i32::try_from(self.bitmap.stride()).unwrap_or(0)
    }
    fn with_pixel_access(&self, read: &mut dyn FnMut(*const u8, usize)) -> Option<bool> {
        let bits = self.bitmap.bits();
        if bits.is_empty() {
            return None;
        }
        read(bits.as_ptr(), bits.len());
        Some(true)
    }
}
