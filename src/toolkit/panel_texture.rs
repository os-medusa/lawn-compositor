// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source toolkit_host.cpp PanelTexture. The actual embedded toolkit host
//! supplies frames and context/batch operations; this owner retains textures,
//! updates only provided device-pixel damage and preserves CPU/GPU fallback.
//! It does not invent GPUI window pixels or an independent drawing engine.
use crate::render::{
    egl_context::EglContext,
    gl_texture::GlTexture,
    renderer::Renderer,
    texture::{PixelFormat, Texture, labelled},
};
use lawn_toolkit::{
    base::{
        geometry::{Rect, Size},
        region::Region,
    },
    ui::{
        bitmap::{Bitmap, Format},
        embedded_window::Frame,
    },
};
use std::rc::Rc;

pub trait PanelFrameBackend {
    fn gpu_allowed(&self) -> bool;
    fn begin_frame(&mut self, frame_time_ns: u64);
    fn pixel_size(&self) -> Size;
    /// Source EmbeddedWindow render result and effective post-layout scale.
    fn render_cpu(&mut self, frame_time_ns: u64) -> Option<(&Frame, f64)>;
    fn current_gpu(&mut self, context: &Rc<EglContext>) -> bool;
    fn open_batch(&mut self);
    fn close_batch(&mut self);
    /// Render on the actual compositor GL texture; false/None means fallback.
    fn render_gpu(
        &mut self,
        texture: &GlTexture,
        keeps_last_frame: bool,
        frame_time_ns: u64,
    ) -> Option<&Frame>;
    fn release_gpu_resources(&mut self);
}

#[derive(Default)]
pub struct PanelTexture {
    frame_time_ns: u64,
    image: Bitmap<'static>,
    image_scale: f64,
    pending_upload: Region,
    cpu_texture: Option<Rc<dyn Texture>>,
    gpu_texture: Option<Rc<dyn Texture>>,
    last_damage: Region,
    gpu_current: bool,
    image_behind: bool,
    last_on_gpu: bool,
    /// The source remembers a renderer whose textures are not GL textures.
    cpu_renderer: Option<usize>,
}
fn frame_damage(frame: &Frame, size: Size) -> Region {
    let rects: Vec<_> = frame
        .damage
        .iter()
        .map(|r| Rect::new(r.x, r.y, r.width, r.height))
        .collect();
    Region::from_rects(&rects).intersected(&Region::from(Rect::from(size)))
}
impl PanelTexture {
    pub fn set_frame_time(&mut self, frame_time_ns: u64) {
        self.frame_time_ns = frame_time_ns;
    }
    pub fn image(&self) -> &Bitmap<'static> {
        &self.image
    }
    pub fn last_damage(&self) -> &Region {
        &self.last_damage
    }
    pub fn last_frame_on_gpu(&self) -> bool {
        self.last_on_gpu
    }
    pub fn render_image(&mut self, backend: &mut (impl PanelFrameBackend + ?Sized)) -> bool {
        let Some((frame, scale)) = backend.render_cpu(self.frame_time_ns) else {
            return false;
        };
        let Some(pixels) = frame.pixels.as_ref() else {
            return false;
        };
        let size = Size::new(frame.width, frame.height);
        if size.is_empty() {
            return false;
        }
        let row = size.width as usize * 4;
        if frame.stride < row
            || frame
                .stride
                .checked_mul(size.height as usize)
                .is_none_or(|n| pixels.len() < n)
        {
            return false;
        }
        self.gpu_current = false;
        let whole = self.image.size() != size || self.image_scale != scale || self.image_behind;
        self.image_behind = false;
        if whole {
            self.image = Bitmap::new(size.width, size.height, Format::Rgba8888Premultiplied);
            self.image_scale = scale;
            if self.image.is_null() {
                return false;
            }
        } else if frame.damage.is_empty() {
            return false;
        }
        let changed = if whole {
            Region::from(Rect::from(size))
        } else {
            frame_damage(frame, size)
        };
        for rect in changed.rects() {
            let x = rect.x() as usize * 4;
            let w = rect.width() as usize * 4;
            for row in rect.y()..rect.bottom() {
                let source = row as usize * frame.stride + x;
                if let Some(target) = self.image.scan_line_mut(row) {
                    target[x..x + w].copy_from_slice(&pixels[source..source + w]);
                }
            }
        }
        self.pending_upload = self.pending_upload.united(&changed);
        true
    }
    pub fn shared_texture(
        &mut self,
        renderer: &mut dyn Renderer,
        backend: &mut (impl PanelFrameBackend + ?Sized),
        dirty: bool,
    ) -> Option<Rc<dyn Texture>> {
        let was_on_gpu = self.last_on_gpu;
        self.last_damage.clear();
        if let Some(texture) = self.gpu_texture(renderer, backend, dirty) {
            self.last_on_gpu = true;
            if !was_on_gpu {
                self.last_damage = Region::from(Rect::from(texture.size()));
            }
            return Some(texture);
        }
        self.last_on_gpu = false;
        let texture = self.cpu_texture(renderer, backend, dirty);
        if let Some(texture) = &texture {
            if was_on_gpu {
                self.last_damage = Region::from(Rect::from(texture.size()));
            }
        }
        texture
    }
    fn gpu_texture(
        &mut self,
        renderer: &mut dyn Renderer,
        backend: &mut (impl PanelFrameBackend + ?Sized),
        dirty: bool,
    ) -> Option<Rc<dyn Texture>> {
        let renderer_identity = renderer.state() as *const _ as usize;
        if self.cpu_renderer == Some(renderer_identity) || !backend.gpu_allowed() {
            return None;
        }
        if dirty || !self.gpu_current {
            backend.begin_frame(self.frame_time_ns);
        }
        let size = backend.pixel_size();
        if size.is_empty() {
            return None;
        }
        let compatible = self.gpu_texture.as_ref().is_some_and(|texture| {
            texture.size() == size && texture.downcast_ref::<GlTexture>().is_some()
        });
        if !compatible {
            self.gpu_texture = None;
            self.gpu_current = false;
            backend.close_batch();
            let byte_count = (size.width as usize)
                .checked_mul(size.height as usize)?
                .checked_mul(4)?;
            if byte_count > 256 * 1024 * 1024 {
                return None;
            }
            let mut clear = Vec::new();
            clear.try_reserve_exact(byte_count).ok()?;
            clear.resize(byte_count, 0);
            self.gpu_texture = labelled(
                renderer.create_owned_texture(
                    size,
                    &clear,
                    size.width.checked_mul(4)?,
                    PixelFormat::Rgba8888,
                ),
                "panel",
            )
            .map(Rc::from);
            if !self
                .gpu_texture
                .as_ref()
                .and_then(|texture| texture.downcast_ref::<GlTexture>())
                .is_some_and(|texture| texture.target() == glow::TEXTURE_2D)
            {
                self.gpu_texture = None;
                self.cpu_renderer = Some(renderer_identity);
                return None;
            }
        }
        let texture = self.gpu_texture.as_ref()?.downcast_ref::<GlTexture>()?;
        if !backend.current_gpu(texture.context()) {
            return None;
        }
        if !dirty && self.gpu_current {
            return self.gpu_texture.clone();
        }
        let keeps_last_frame = self.gpu_current;
        backend.open_batch();
        let Some(frame) = backend.render_gpu(texture, keeps_last_frame, self.frame_time_ns) else {
            self.gpu_current = false;
            return None;
        };
        self.last_damage = if keeps_last_frame {
            frame_damage(frame, size)
        } else {
            Region::from(Rect::from(size))
        };
        self.gpu_current = true;
        self.image_behind = true;
        self.gpu_texture.clone()
    }
    fn cpu_texture(
        &mut self,
        renderer: &mut dyn Renderer,
        backend: &mut (impl PanelFrameBackend + ?Sized),
        dirty: bool,
    ) -> Option<Rc<dyn Texture>> {
        backend.close_batch();
        if dirty || self.image.is_null() {
            self.render_image(backend);
        }
        if self.image.is_null() {
            return None;
        }
        if let Some(texture) = &self.cpu_texture {
            if texture.size() != self.image.size()
                || (!self.pending_upload.is_empty()
                    && !renderer.update_owned_texture(
                        texture.as_ref(),
                        self.image.bits(),
                        self.image.stride() as i32,
                        PixelFormat::Rgba8888,
                        &self.pending_upload,
                    ))
            {
                self.cpu_texture = None;
            }
        }
        self.last_damage = self.pending_upload.clone();
        if self.cpu_texture.is_none() {
            self.cpu_texture = labelled(
                renderer.create_owned_texture(
                    self.image.size(),
                    self.image.bits(),
                    self.image.stride() as i32,
                    PixelFormat::Rgba8888,
                ),
                "panel",
            )
            .map(Rc::from);
            self.last_damage = Region::from(self.image.rect());
        }
        self.pending_upload.clear();
        self.cpu_texture.clone()
    }
    pub fn release_render_resources(&mut self, backend: &mut (impl PanelFrameBackend + ?Sized)) {
        self.cpu_renderer = None;
        self.cpu_texture = None;
        self.gpu_texture = None;
        self.gpu_current = false;
        self.pending_upload = Region::from(self.image.rect());
        backend.close_batch();
        backend.release_gpu_resources();
    }
}
