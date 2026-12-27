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
// Only used for allocations held by renderer-owned backdrop caches, not
// external textures and not transient aliases to those allocations.
pub(super) fn owned_backdrop_bytes(texture: Option<&dyn Texture>) -> u64 {
    texture
        .and_then(|texture| texture.downcast_ref::<GlTexture>())
        .filter(|texture| texture.target() == glow::TEXTURE_2D)
        .map_or(0, GlTexture::bytes)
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
struct NativeTextureOwner {
    context: Rc<EglContext>,
    image: Option<super::egl_dmabuf_importer::EglImage>,
    name: glow::Texture,
    id: u64,
}
/// Retained handles in a nested backdrop pass share one GL name and state;
/// the GPU resource is retired exactly once when its last handle drops.
#[derive(Clone)]
pub struct GlTexture {
    owner: Rc<NativeTextureOwner>,
    state: Rc<TextureState>,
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
            owner: Rc::new(NativeTextureOwner {
                context,
                image: None,
                name,
                id,
            }),
            state,
        }
    }
    pub(super) fn own_image(&mut self, image: super::egl_dmabuf_importer::EglImage) {
        Rc::get_mut(&mut self.owner)
            .expect("new EGLImage texture")
            .image = Some(image);
    }
    pub fn name(&self) -> glow::Texture {
        self.owner.name
    }
    pub fn target(&self) -> u32 {
        self.state.target
    }
    pub fn context(&self) -> &Rc<EglContext> {
        &self.owner.context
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
impl Drop for NativeTextureOwner {
    fn drop(&mut self) {
        let _ = TEXTURES.try_with(|textures| textures.borrow_mut().remove(&self.id));
        // Original EglImageTexture destructor retires EGLImage before the
        // base GlTexture deletes its GL name.
        drop(self.image.take());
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

// Native SHM is shared with an independently writing Wayland client. Never
// create a Rust reference into that mapping. Raw native calls are used only
// for that exact guarded range; ordinary owned uploads still use glow.
#[derive(Clone, Copy)]
enum PixelSource<'a> {
    Owned(&'a [u8]),
    Native { pointer: *const u8, len: usize },
}
impl<'a> PixelSource<'a> {
    fn len(self) -> usize {
        match self {
            Self::Owned(bytes) => bytes.len(),
            Self::Native { len, .. } => len,
        }
    }
    fn valid(self) -> bool {
        match self {
            Self::Owned(_) => true,
            Self::Native { pointer, .. } => !pointer.is_null(),
        }
    }
    fn offset(self, offset: usize) -> Self {
        match self {
            Self::Owned(bytes) => Self::Owned(&bytes[offset..]),
            Self::Native { pointer, len } => {
                // SAFETY: validated pixel layout and clipped rectangle.
                Self::Native {
                    pointer: unsafe { pointer.add(offset) },
                    len: len - offset,
                }
            }
        }
    }
    fn copy_row(self, offset: usize, dst: &mut [u8]) {
        match self {
            Self::Owned(bytes) => dst.copy_from_slice(&bytes[offset..offset + dst.len()]),
            Self::Native { pointer, .. } => {
                // SAFETY: sealed SHM guard keeps mapped span live. The native
                // source memcpy reads it without forming Rust references.
                unsafe {
                    libc::memcpy(
                        dst.as_mut_ptr().cast(),
                        pointer.add(offset).cast(),
                        dst.len(),
                    );
                }
            }
        }
    }
}
type TexImage2D =
    unsafe extern "system" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const std::ffi::c_void);
type TexSubImage2D =
    unsafe extern "system" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const std::ffi::c_void);
#[derive(Clone, Copy)]
struct NativeUpload {
    image: TexImage2D,
    sub_image: TexSubImage2D,
}
impl NativeUpload {
    fn load(context: &EglContext) -> Option<Self> {
        // SAFETY: official GLES ABI and the native EGL proc address loader.
        let image = unsafe {
            std::mem::transmute::<extern "system" fn(), TexImage2D>(
                context.proc_address("glTexImage2D")?,
            )
        };
        let sub_image = unsafe {
            std::mem::transmute::<extern "system" fn(), TexSubImage2D>(
                context.proc_address("glTexSubImage2D")?,
            )
        };
        Some(Self { image, sub_image })
    }
}

pub struct GlTextureUploader {
    context: Rc<EglContext>,
    scratch: Vec<u8>,
    unpacks_rows: Option<bool>,
    native: Option<NativeUpload>,
}
fn valid_pixels(size: Size, pixels: PixelSource<'_>, stride: i32) -> bool {
    if size.is_empty() || stride < 0 || !pixels.valid() {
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
            native: None,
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
        pixels: PixelSource<'_>,
        stride: i32,
        format: PixelFormat,
        create: bool,
    ) -> bool {
        let tight = rect.width() as usize * 4;
        let stride = stride as usize;
        let offset = rect.y() as usize * stride + rect.x() as usize * 4;
        let supports_rows = self.unpacks_rows();
        let es3 = self.es3();
        let rows = stride != tight && stride % 4 == 0 && supports_rows;
        let repack = stride != tight && !rows;
        let native = if !repack && matches!(pixels, PixelSource::Native { .. }) {
            if self.native.is_none() {
                self.native = NativeUpload::load(&self.context);
            }
            if self.native.is_none() {
                return false;
            }
            self.native
        } else {
            None
        };
        let source = if repack {
            let needed = tight * rect.height() as usize;
            if self.scratch.capacity() > 2 * needed && self.scratch.capacity() > SCRATCH_KEEP {
                self.scratch = Vec::new();
            }
            self.scratch.resize(needed, 0);
            for y in 0..rect.height() as usize {
                pixels.copy_row(
                    offset + y * stride,
                    &mut self.scratch[y * tight..(y + 1) * tight],
                );
            }
            PixelSource::Owned(&self.scratch)
        } else {
            pixels.offset(offset)
        };
        let packed10 = format == PixelFormat::Xrgb2101010;
        let pixel_type = if packed10 {
            glow::UNSIGNED_INT_2_10_10_10_REV
        } else {
            glow::UNSIGNED_BYTE
        };
        let internal = if packed10 { glow::RGB10_A2 } else { glow::RGBA } as i32;
        // SAFETY: very same validated span, row layout and live current
        // GLES context. Client memory stays raw; GLES consumes it before
        // returning because no pixel-unpack buffer is bound.
        unsafe {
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
            match source {
                PixelSource::Owned(source) => {
                    if create {
                        gl.tex_image_2d(
                            glow::TEXTURE_2D,
                            0,
                            internal,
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
                }
                PixelSource::Native { pointer, .. } => {
                    let fns = native.expect("native upload resolved");
                    if create {
                        (fns.image)(
                            glow::TEXTURE_2D,
                            0,
                            internal,
                            size.width,
                            size.height,
                            0,
                            glow::RGBA,
                            pixel_type,
                            pointer.cast(),
                        );
                    } else {
                        (fns.sub_image)(
                            glow::TEXTURE_2D,
                            0,
                            rect.x(),
                            rect.y(),
                            rect.width(),
                            rect.height(),
                            glow::RGBA,
                            pixel_type,
                            pointer.cast(),
                        );
                    }
                }
            }
            if rows {
                gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
            }
        }
        true
    }
    pub fn create(
        &mut self,
        size: Size,
        pixels: &[u8],
        stride: i32,
        format: PixelFormat,
    ) -> Option<Box<GlTexture>> {
        self.create_pixels(size, PixelSource::Owned(pixels), stride, format)
    }
    /// # Safety
    /// Client span remains readable within the existing SHM SIGBUS guard
    /// for this synchronous call, including concurrent client writes.
    pub unsafe fn create_native(
        &mut self,
        size: Size,
        pixels: *const u8,
        len: usize,
        stride: i32,
        format: PixelFormat,
    ) -> Option<Box<GlTexture>> {
        self.create_pixels(
            size,
            PixelSource::Native {
                pointer: pixels,
                len,
            },
            stride,
            format,
        )
    }
    fn create_pixels(
        &mut self,
        size: Size,
        pixels: PixelSource<'_>,
        stride: i32,
        format: PixelFormat,
    ) -> Option<Box<GlTexture>> {
        if !valid_pixels(size, pixels, stride) {
            return None;
        }
        let context = self.context.clone();
        let scope = context.scoped_current().ok()?;
        let gl = context.gl()?;
        let name = unsafe { gl.create_texture().ok()? };
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(name));
        }
        if !self.upload(gl, size, Rect::from(size), pixels, stride, format, true) {
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, None);
                gl.delete_texture(name);
            }
            return None;
        }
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
        self.update_pixels(texture, PixelSource::Owned(pixels), stride, format, damage)
    }
    /// # Safety
    /// Same guarded client span lifetime as create_native. Neither raw
    /// pointer nor native GPU access to it outlives this call.
    pub unsafe fn update_native(
        &mut self,
        texture: &dyn Texture,
        pixels: *const u8,
        len: usize,
        stride: i32,
        format: PixelFormat,
        damage: &Region,
    ) -> bool {
        self.update_pixels(
            texture,
            PixelSource::Native {
                pointer: pixels,
                len,
            },
            stride,
            format,
            damage,
        )
    }
    fn update_pixels(
        &mut self,
        texture: &dyn Texture,
        pixels: PixelSource<'_>,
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
        let ok = if changed.rects().len() <= 16 {
            changed
                .rects()
                .iter()
                .all(|&rect| self.upload(gl, texture.size(), rect, pixels, stride, format, false))
        } else {
            self.upload(
                gl,
                texture.size(),
                changed.bounding_rect(),
                pixels,
                stride,
                format,
                false,
            )
        };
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
        ok
    }
}
