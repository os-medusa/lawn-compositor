// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original GL texture and upload behavior: typed ownership, per-context
//! retirement, raw RGBA/BGRA/padded rows, damaged regions, and usage accounting.
#![allow(unsafe_code)]
use super::{
    color_description::OutputColorMode,
    egl_context::EglContext,
    texture::{PixelFormat, Texture, TextureMetadata},
};
use glow::HasContext;
use lawn_toolkit::base::{
    geometry::{Rect, RectF, Size},
    region::Region,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};

const SCRATCH_KEEP: usize = 1 << 20;
const CLASS_LIMITS: [u64; 4] = [64 << 10, 256 << 10, 1 << 20, 4 << 20];
thread_local! {
    static TEXTURES: RefCell<BTreeMap<u64, Weak<TextureState>>> = RefCell::default();
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct TextureCount {
    pub textures: usize,
    pub bytes: u64,
}
impl TextureCount {
    fn add(&mut self, bytes: u64) {
        self.textures += 1;
        self.bytes += bytes;
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct LargeTexture {
    pub size: Size,
    pub format: PixelFormat,
    pub mipmapped: bool,
    pub label: Option<&'static str>,
    pub bytes: u64,
}
#[derive(Default, Debug)]
pub struct GlTextureUsage {
    pub owned: TextureCount,
    pub imported: TextureCount,
    pub by_size: [TextureCount; 5],
    pub by_label: Vec<(Option<&'static str>, TextureCount)>,
    pub large: Vec<LargeTexture>,
}
pub struct TextureState {
    size: Size,
    format: PixelFormat,
    target: u32,
    metadata: TextureMetadata,
    pub content_pixels: Cell<RectF>,
    pub inverted: Cell<bool>,
    pub mipmapped: Cell<bool>,
    pub working_color: Cell<Option<OutputColorMode>>,
    pub working_white: Cell<f32>,
    pub working_peak: Cell<f32>,
    pub named_color_rgb: Cell<bool>,
    pub warned_unsupported_color: Cell<bool>,
}
impl TextureState {
    fn bytes(&self) -> u64 {
        let texels =
            u64::from(self.size.width.max(0) as u32) * u64::from(self.size.height.max(0) as u32);
        // Saturate pathological dimensions (real GL texture sizes are bounded).
        if self.mipmapped.get() {
            texels.saturating_mul(4) / 3
        } else {
            texels
        }
        .saturating_mul(4)
    }
}
pub struct GlTexture {
    context: Rc<EglContext>,
    name: glow::Texture,
    state: Rc<TextureState>,
    id: u64,
}
impl GlTexture {
    /// Takes exclusive ownership of a native GL texture name from this
    /// context, including EGLImage or render-target creation in later modules.
    ///
    /// # Safety
    /// Name must belong to this live context and must not be separately deleted.
    pub unsafe fn from_owned_name(
        context: Rc<EglContext>,
        name: glow::Texture,
        size: Size,
        format: PixelFormat,
        target: u32,
    ) -> Self {
        let id = NEXT_ID.with(|next| {
            let id = next.get();
            next.set(id.checked_add(1).expect("texture identity"));
            id
        });
        let state = Rc::new(TextureState {
            size,
            format,
            target,
            metadata: TextureMetadata::default(),
            content_pixels: Cell::default(),
            inverted: Cell::new(false),
            mipmapped: Cell::new(false),
            working_color: Cell::new(None),
            working_white: Cell::new(1.),
            working_peak: Cell::new(100.),
            named_color_rgb: Cell::new(true),
            warned_unsupported_color: Cell::new(false),
        });
        TEXTURES.with(|textures| textures.borrow_mut().insert(id, Rc::downgrade(&state)));
        Self {
            context,
            name,
            state,
            id,
        }
    }
    pub fn name(&self) -> glow::Texture {
        self.name
    }
    pub fn target(&self) -> u32 {
        self.state.target
    }
    pub fn context(&self) -> &Rc<EglContext> {
        &self.context
    }
    pub fn properties(&self) -> &TextureState {
        &self.state
    }
    pub fn bytes(&self) -> u64 {
        self.state.bytes()
    }
    pub fn usage() -> GlTextureUsage {
        let mut usage = GlTextureUsage::default();
        TEXTURES.with(|textures| {
            for texture in textures.borrow().values().rev().filter_map(Weak::upgrade) {
                let bytes = texture.bytes();
                if texture.target != glow::TEXTURE_2D {
                    usage.imported.add(bytes);
                    continue;
                }
                usage.owned.add(bytes);
                let class = CLASS_LIMITS.iter().filter(|&&limit| bytes >= limit).count();
                usage.by_size[class].add(bytes);
                let label = texture.metadata.label.get();
                if let Some((_, count)) = usage.by_label.iter_mut().find(|(name, _)| *name == label)
                {
                    count.add(bytes);
                } else {
                    let mut count = TextureCount::default();
                    count.add(bytes);
                    usage.by_label.push((label, count));
                }
                if bytes >= CLASS_LIMITS[3] {
                    usage.large.push(LargeTexture {
                        size: texture.size,
                        format: texture.format,
                        mipmapped: texture.mipmapped.get(),
                        label,
                        bytes,
                    });
                }
            }
        });
        usage
    }
}
impl Texture for GlTexture {
    fn metadata(&self) -> &TextureMetadata {
        &self.state.metadata
    }
    fn size(&self) -> Size {
        self.state.size
    }
    fn format(&self) -> PixelFormat {
        self.state.format
    }
}
impl Drop for GlTexture {
    fn drop(&mut self) {
        let _ = TEXTURES.try_with(|textures| textures.borrow_mut().remove(&self.id));
        if let Ok(_scope) = self.context.scoped_current() {
            if let Some(gl) = self.context.gl() {
                // SAFETY: context owns this GL name, exactly one retirement.
                unsafe {
                    gl.delete_texture(self.name);
                }
            }
        }
    }
}

pub struct GlTextureUploader {
    context: Rc<EglContext>,
    scratch: Vec<u8>,
    unpacks_rows: Option<bool>,
}
fn valid_pixels(size: Size, pixels: &[u8], stride: i32) -> bool {
    if size.is_empty() || stride < 0 {
        return false;
    }
    let Some(tight) = (size.width as usize).checked_mul(4) else {
        return false;
    };
    if (stride as usize) < tight {
        return false;
    }
    (size.height as usize - 1)
        .checked_mul(stride as usize)
        .and_then(|offset| offset.checked_add(tight))
        .is_some_and(|len| len <= pixels.len())
}
impl GlTextureUploader {
    pub fn new(context: Rc<EglContext>) -> Self {
        Self {
            context,
            scratch: Vec::new(),
            unpacks_rows: None,
        }
    }
    fn es3(&self) -> bool {
        self.context
            .info()
            .version
            .strip_prefix("OpenGL ES ")
            .and_then(|v| v.split('.').next())
            .and_then(|v| v.parse::<u32>().ok())
            .is_some_and(|major| major >= 3)
    }
    fn unpacks_rows(&mut self) -> bool {
        if let Some(value) = self.unpacks_rows {
            return value;
        }
        let value = self.es3() || self.context.supports_gl("GL_EXT_unpack_subimage");
        self.unpacks_rows = Some(value);
        value
    }
    fn upload(
        &mut self,
        gl: &glow::Context,
        size: Size,
        rect: Rect,
        pixels: &[u8],
        stride: i32,
        format: PixelFormat,
        create: bool,
    ) {
        let tight = rect.width() as usize * 4;
        let stride = stride as usize;
        let offset = rect.y() as usize * stride + rect.x() as usize * 4;
        let supports_rows = self.unpacks_rows();
        let es3 = self.es3();
        let rows = stride != tight && stride % 4 == 0 && supports_rows;
        let source = if stride != tight && !rows {
            let needed = tight * rect.height() as usize;
            if self.scratch.capacity() > 2 * needed && self.scratch.capacity() > SCRATCH_KEEP {
                self.scratch = Vec::new();
            }
            self.scratch.resize(needed, 0);
            for y in 0..rect.height() as usize {
                self.scratch[y * tight..(y + 1) * tight]
                    .copy_from_slice(&pixels[offset + y * stride..offset + y * stride + tight]);
            }
            &self.scratch[..]
        } else {
            &pixels[offset..]
        };
        let packed10 = format == PixelFormat::Xrgb2101010;
        let pixel_type = if packed10 {
            glow::UNSIGNED_INT_2_10_10_10_REV
        } else {
            glow::UNSIGNED_BYTE
        };
        // SAFETY: current owning context; validated full buffer/stride and
        // rectangle clipped to its bounds, GL reads only uploaded pixels.
        unsafe {
            // Source renderer keeps pixel-transfer buffer bindings clear.
            // The safe upload boundary also enforces that precondition so a
            // stale GL unpack state cannot read beyond the validated slice.
            if es3 {
                gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            }
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
            if supports_rows {
                gl.pixel_store_i32(
                    glow::UNPACK_ROW_LENGTH,
                    if rows { (stride / 4) as i32 } else { 0 },
                );
                gl.pixel_store_i32(glow::UNPACK_SKIP_ROWS, 0);
                gl.pixel_store_i32(glow::UNPACK_SKIP_PIXELS, 0);
            }
            if create {
                gl.tex_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    if packed10 { glow::RGB10_A2 } else { glow::RGBA } as i32,
                    size.width,
                    size.height,
                    0,
                    glow::RGBA,
                    pixel_type,
                    glow::PixelUnpackData::Slice(Some(source)),
                );
            } else {
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    rect.x(),
                    rect.y(),
                    rect.width(),
                    rect.height(),
                    glow::RGBA,
                    pixel_type,
                    glow::PixelUnpackData::Slice(Some(source)),
                );
            }
            if rows {
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            }
        }
    }
    pub fn create(
        &mut self,
        size: Size,
        pixels: &[u8],
        stride: i32,
        format: PixelFormat,
    ) -> Option<Box<GlTexture>> {
        if !valid_pixels(size, pixels, stride) {
            return None;
        }
        let context = self.context.clone();
        let scope = context.scoped_current().ok()?;
        let gl = context.gl()?;
        // SAFETY: current owning GLES context.
        let name = unsafe { gl.create_texture().ok()? };
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(name));
        }
        self.upload(gl, size, Rect::from(size), pixels, stride, format, true);
        unsafe {
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAG_FILTER,
                glow::LINEAR as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_S,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_WRAP_T,
                glow::CLAMP_TO_EDGE as i32,
            );
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
        drop(scope);
        Some(Box::new(unsafe {
            GlTexture::from_owned_name(context, name, size, format, glow::TEXTURE_2D)
        }))
    }
    pub fn update(
        &mut self,
        texture: &dyn Texture,
        pixels: &[u8],
        stride: i32,
        format: PixelFormat,
    ) -> bool {
        self.update_damage(
            texture,
            pixels,
            stride,
            format,
            &Region::from(Rect::from(texture.size())),
        )
    }
    pub fn update_damage(
        &mut self,
        texture: &dyn Texture,
        pixels: &[u8],
        stride: i32,
        format: PixelFormat,
        damage: &Region,
    ) -> bool {
        let Some(texture) = texture.downcast_ref::<GlTexture>() else {
            return false;
        };
        if texture.format() != format
            || texture.target() != glow::TEXTURE_2D
            || !Rc::ptr_eq(texture.context(), &self.context)
            || !valid_pixels(texture.size(), pixels, stride)
        {
            return false;
        }
        let changed = damage.intersected(&Region::from(Rect::from(texture.size())));
        if changed.is_empty() {
            return true;
        }
        let context = self.context.clone();
        let Ok(_scope) = context.scoped_current() else {
            return false;
        };
        let Some(gl) = context.gl() else {
            return false;
        };
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(texture.name()));
        }
        if changed.rects().len() <= 16 {
            for &rect in changed.rects() {
                self.upload(gl, texture.size(), rect, pixels, stride, format, false);
            }
        } else {
            self.upload(
                gl,
                texture.size(),
                changed.bounding_rect(),
                pixels,
                stride,
                format,
                false,
            );
        }
        unsafe {
            if texture.properties().mipmapped.replace(false) {
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MIN_FILTER,
                    glow::LINEAR as i32,
                );
            }
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
        true
    }
}
