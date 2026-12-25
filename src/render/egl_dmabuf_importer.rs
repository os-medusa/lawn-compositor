// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original native EGL DMA-BUF capability discovery and EGLImage import.
//! Preserve raw FourCC/modifier data from the driver. Smithay owns plane
//! descriptors; EGL receives only borrowed fds and duplicates its imports.
#![allow(unsafe_code)]
use super::{
    dmabuf::{DmaBufAttributes, DmaBufFormats, MAX_DMABUF_PLANES},
    dmabuf_color_formats::has_named_rgb_samples,
    egl_context::EglContext,
    gl_texture::GlTexture,
    texture::PixelFormat,
};
use glow::HasContext;
use lawn_toolkit::base::geometry::Size;
use smithay::backend::allocator::{Fourcc, Modifier};
use std::{
    ffi::{CStr, c_char, c_void},
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::Path,
    ptr::{self, NonNull},
    rc::Rc,
};

const EGL_NONE: i32 = 0x3038;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_DEVICE_EXT: i32 = 0x322c;
const EGL_DRM_RENDER_NODE_FILE_EXT: i32 = 0x3377;
const EGL_LINUX_DMA_BUF_EXT: u32 = 0x3270;
const EGL_LINUX_DRM_FOURCC_EXT: i32 = 0x3271;
const FD: [i32; 4] = [0x3272, 0x3275, 0x3278, 0x3440];
const OFFSET: [i32; 4] = [0x3273, 0x3276, 0x3279, 0x3441];
const PITCH: [i32; 4] = [0x3274, 0x3277, 0x327a, 0x3442];
const MOD_LO: [i32; 4] = [0x3443, 0x3445, 0x3447, 0x3449];
const MOD_HI: [i32; 4] = [0x3444, 0x3446, 0x3448, 0x344a];
pub const TEXTURE_EXTERNAL_OES: u32 = 0x8d65;

// Source's exact no-alpha DRM list (including raw YUV codes), with unknown
// driver FourCCs defaulting to RGBA just as the original does.
const OPAQUE_FOURCC: [[u8; 4]; 33] = [
    *b"XR24", *b"XB24", *b"RX24", *b"BX24", *b"XR30", *b"XB30", *b"RX30", *b"BX30", *b"RG16",
    *b"BG16", *b"RG24", *b"BG24", *b"XYUV", *b"YUYV", *b"YVYU", *b"UYVY", *b"VYUY", *b"NV12",
    *b"NV21", *b"NV16", *b"NV61", *b"NV24", *b"NV42", *b"P010", *b"P012", *b"P016", *b"P210",
    *b"YU12", *b"YV12", *b"YU16", *b"YV16", *b"YU24", *b"YV24",
];
pub fn drm_format_has_alpha(format: u32) -> bool {
    // Exactly the source switch entries (zero remains unknown).
    !OPAQUE_FOURCC
        .iter()
        .any(|&code| u32::from_le_bytes(code) == format)
}

type QueryDisplay = unsafe extern "system" fn(*mut c_void, i32, *mut isize) -> u32;
type QueryDevice = unsafe extern "system" fn(*mut c_void, i32) -> *const c_char;
fn main_device(context: &EglContext, scanout: libc::dev_t) -> libc::dev_t {
    let query = || -> Option<libc::dev_t> {
        // SAFETY: official EGL_EXT_device_query signatures and live display.
        let display: QueryDisplay =
            unsafe { std::mem::transmute(context.proc_address("eglQueryDisplayAttribEXT")?) };
        let device: QueryDevice =
            unsafe { std::mem::transmute(context.proc_address("eglQueryDeviceStringEXT")?) };
        let mut value = 0isize;
        if unsafe { display(context.native_display(), EGL_DEVICE_EXT, &mut value) } == 0
            || value == 0
        {
            return None;
        }
        let node = unsafe { device(value as *mut c_void, EGL_DRM_RENDER_NODE_FILE_EXT) };
        if node.is_null() {
            return None;
        }
        let path = Path::new(std::ffi::OsStr::from_bytes(
            unsafe { CStr::from_ptr(node) }.to_bytes(),
        ));
        Some(std::fs::metadata(path).ok()?.rdev() as libc::dev_t)
    };
    query().filter(|dev| *dev != 0).unwrap_or(scanout)
}
trait FormatQueries {
    fn formats(&self) -> Option<Vec<i32>>;
    fn modifiers(&self, format: i32) -> Option<Vec<u64>>;
}
type QueryFormats = unsafe extern "system" fn(*mut c_void, i32, *mut i32, *mut i32) -> u32;
type QueryModifiers =
    unsafe extern "system" fn(*mut c_void, i32, i32, *mut u64, *mut u32, *mut i32) -> u32;
struct NativeFormatQueries {
    display: *mut c_void,
    formats: QueryFormats,
    modifiers: QueryModifiers,
}
fn zeroed_vec<T: Default + Clone>(count: i32) -> Option<Vec<T>> {
    let count = usize::try_from(count).ok()?;
    let mut values = Vec::new();
    values.try_reserve_exact(count).ok()?;
    values.resize(count, T::default());
    Some(values)
}
impl NativeFormatQueries {
    fn load(context: &EglContext) -> Option<Self> {
        if !context.supports("EGL_EXT_image_dma_buf_import_modifiers") {
            return None;
        }
        Some(Self {
            display: context.native_display(),
            formats: unsafe {
                std::mem::transmute::<extern "system" fn(), QueryFormats>(
                    context.proc_address("eglQueryDmaBufFormatsEXT")?,
                )
            },
            modifiers: unsafe {
                std::mem::transmute::<extern "system" fn(), QueryModifiers>(
                    context.proc_address("eglQueryDmaBufModifiersEXT")?,
                )
            },
        })
    }
}
impl FormatQueries for NativeFormatQueries {
    fn formats(&self) -> Option<Vec<i32>> {
        let mut count = 0;
        if unsafe { (self.formats)(self.display, 0, ptr::null_mut(), &mut count) } == 0
            || count <= 0
        {
            return None;
        }
        let mut formats = zeroed_vec(count)?;
        if unsafe { (self.formats)(self.display, count, formats.as_mut_ptr(), &mut count) } == 0 {
            return None;
        }
        if count < 0 || count as usize > formats.len() {
            return None;
        }
        formats.truncate(count as usize);
        Some(formats)
    }
    fn modifiers(&self, format: i32) -> Option<Vec<u64>> {
        let mut count = 0;
        if unsafe {
            (self.modifiers)(
                self.display,
                format,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut count,
            )
        } == 0
        {
            return None;
        }
        if count <= 0 {
            return Some(Vec::new());
        }
        let mut result = zeroed_vec(count)?;
        // Source imports all modifiers (including external-only) into the
        // external texture target. Do not silently filter the advertised list.
        if unsafe {
            (self.modifiers)(
                self.display,
                format,
                count,
                result.as_mut_ptr(),
                ptr::null_mut(),
                &mut count,
            )
        } == 0
        {
            return None;
        }
        if count.max(0) as usize > result.len() {
            return None;
        }
        result.truncate(count.max(0) as usize);
        Some(result)
    }
}
fn enumerate(queries: Option<&dyn FormatQueries>) -> DmaBufFormats {
    let Some(queries) = queries else {
        return [
            Fourcc::Argb8888,
            Fourcc::Xrgb8888,
            Fourcc::Abgr8888,
            Fourcc::Xbgr8888,
        ]
        .into_iter()
        .map(|format| (format as u32, Vec::new()))
        .collect();
    };
    let mut formats = DmaBufFormats::new();
    for format in queries.formats().unwrap_or_default() {
        if let Some(modifiers) = queries.modifiers(format) {
            formats.entry(format as u32).or_insert(modifiers);
        }
    }
    formats
}

pub fn image_attributes(attributes: &DmaBufAttributes) -> Option<Vec<i32>> {
    let size = attributes.size();
    let count = attributes.plane_count();
    if size.is_empty() || !(1..=MAX_DMABUF_PLANES).contains(&count) {
        return None;
    }
    let explicit = attributes.modifier() != u64::from(Modifier::Invalid);
    let mut attrs = vec![
        EGL_WIDTH,
        size.width,
        EGL_HEIGHT,
        size.height,
        EGL_LINUX_DRM_FOURCC_EXT,
        attributes.format() as i32,
    ];
    for (i, plane) in attributes.planes().enumerate() {
        attrs.extend([
            FD[i],
            plane.fd.as_raw_fd(),
            OFFSET[i],
            plane.offset as i32,
            PITCH[i],
            plane.stride as i32,
        ]);
        if explicit {
            attrs.extend([
                MOD_LO[i],
                attributes.modifier() as i32,
                MOD_HI[i],
                (attributes.modifier() >> 32) as i32,
            ]);
        }
    }
    attrs.push(EGL_NONE);
    Some(attrs)
}
type CreateImage = unsafe extern "system" fn(
    *mut c_void,
    *mut c_void,
    u32,
    *mut c_void,
    *const i32,
) -> *mut c_void;
type DestroyImage = unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32;
type BindImage = unsafe extern "system" fn(u32, *mut c_void);
/// Independent native EGLImage ownership; image is destroyed before GL
/// external texture name. Source descriptors are never closed by this owner.
pub struct EglImage {
    context: Rc<EglContext>,
    image: NonNull<c_void>,
    destroy: DestroyImage,
}
impl EglImage {
    fn create(context: &Rc<EglContext>, attributes: &DmaBufAttributes) -> Option<Self> {
        let attrs = image_attributes(attributes)?;
        let create: CreateImage =
            unsafe { std::mem::transmute(context.proc_address("eglCreateImageKHR")?) };
        let destroy: DestroyImage =
            unsafe { std::mem::transmute(context.proc_address("eglDestroyImageKHR")?) };
        // SAFETY: borrowed owned plane descriptors and terminated native ABI
        // attributes live throughout this synchronous import; EGL duplicates.
        let raw = unsafe {
            create(
                context.native_display(),
                ptr::null_mut(),
                EGL_LINUX_DMA_BUF_EXT,
                ptr::null_mut(),
                attrs.as_ptr(),
            )
        };
        Some(Self {
            context: context.clone(),
            image: NonNull::new(raw)?,
            destroy,
        })
    }
    /// Attach storage to an ordinary GLES texture without transferring image
    /// ownership. The caller keeps the image alive until that name is retired.
    pub(super) fn bind_2d(
        &self,
        context: &Rc<EglContext>,
        size: Size,
        filter: bool,
    ) -> Option<GlTexture> {
        if !Rc::ptr_eq(&self.context, context) || !context.is_current() {
            return None;
        }
        let bind: BindImage =
            unsafe { std::mem::transmute(context.proc_address("glEGLImageTargetTexture2DOES")?) };
        let gl = context.gl()?;
        let name = unsafe { gl.create_texture().ok()? };
        let texture = unsafe {
            GlTexture::from_owned_name(
                context.clone(),
                name,
                size,
                PixelFormat::Rgba8888,
                glow::TEXTURE_2D,
            )
        };
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(name));
            if filter {
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MIN_FILTER,
                    glow::NEAREST as i32,
                );
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MAG_FILTER,
                    glow::NEAREST as i32,
                );
            }
            bind(glow::TEXTURE_2D, self.raw());
            gl.bind_texture(glow::TEXTURE_2D, None);
            if context.checked_gl_error() != glow::NO_ERROR {
                return None;
            }
        }
        Some(texture)
    }
    #[cfg(test)]
    pub(super) fn from_gl_texture(context: &Rc<EglContext>, source: &GlTexture) -> Option<Self> {
        let create: CreateImage =
            unsafe { std::mem::transmute(context.proc_address("eglCreateImageKHR")?) };
        let destroy: DestroyImage =
            unsafe { std::mem::transmute(context.proc_address("eglDestroyImageKHR")?) };
        let attrs = [0x30bc, 0, 0x30d2, 1, EGL_NONE];
        let raw = unsafe {
            create(
                context.native_display(),
                context.native_context(),
                0x30b1,
                source.name().0.get() as usize as *mut c_void,
                attrs.as_ptr(),
            )
        };
        Some(Self {
            context: context.clone(),
            image: NonNull::new(raw)?,
            destroy,
        })
    }
    pub(super) fn raw(&self) -> *mut c_void {
        self.image.as_ptr()
    }
}
impl Drop for EglImage {
    fn drop(&mut self) {
        let _scope = self.context.scoped_current();
        // SAFETY: independent image reference from this owning live display.
        unsafe {
            (self.destroy)(self.context.native_display(), self.image.as_ptr());
        }
    }
}

fn bind_external(
    context: &Rc<EglContext>,
    image: EglImage,
    size: Size,
    format: PixelFormat,
    y_invert: bool,
    named_rgb: bool,
) -> Option<Box<GlTexture>> {
    let bind: BindImage =
        unsafe { std::mem::transmute(context.proc_address("glEGLImageTargetTexture2DOES")?) };
    let scope = context.scoped_current().ok()?;
    let gl = context.gl()?;
    let name = unsafe { gl.create_texture().ok()? };
    // SAFETY: live native EGLImage, owning current GLES context and exact
    // source external texture parameters.
    let error = unsafe {
        gl.bind_texture(TEXTURE_EXTERNAL_OES, Some(name));
        gl.tex_parameter_i32(
            TEXTURE_EXTERNAL_OES,
            glow::TEXTURE_MIN_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            TEXTURE_EXTERNAL_OES,
            glow::TEXTURE_MAG_FILTER,
            glow::LINEAR as i32,
        );
        gl.tex_parameter_i32(
            TEXTURE_EXTERNAL_OES,
            glow::TEXTURE_WRAP_S,
            glow::CLAMP_TO_EDGE as i32,
        );
        gl.tex_parameter_i32(
            TEXTURE_EXTERNAL_OES,
            glow::TEXTURE_WRAP_T,
            glow::CLAMP_TO_EDGE as i32,
        );
        bind(TEXTURE_EXTERNAL_OES, image.raw());
        let error = context.checked_gl_error();
        gl.bind_texture(TEXTURE_EXTERNAL_OES, None);
        error
    };
    if error != glow::NO_ERROR {
        unsafe {
            gl.delete_texture(name);
        }
        return None; // image guard retires it
    }
    let mut texture = unsafe {
        GlTexture::from_owned_name(context.clone(), name, size, format, TEXTURE_EXTERNAL_OES)
    };
    texture.own_image(image);
    texture.properties().inverted.set(y_invert);
    texture.properties().named_color_rgb.set(named_rgb);
    drop(scope);
    Some(Box::new(texture))
}

pub struct EglDmaBufImporter {
    context: Rc<EglContext>,
    formats: DmaBufFormats,
    main_device: libc::dev_t,
    scanout_device: libc::dev_t,
}
impl EglDmaBufImporter {
    pub fn new(context: Rc<EglContext>) -> Self {
        if !context.supports("EGL_EXT_image_dma_buf_import") {
            return Self {
                context,
                formats: DmaBufFormats::new(),
                main_device: 0,
                scanout_device: 0,
            };
        }
        let scanout_device = context.scanout_device();
        let main_device = main_device(&context, scanout_device);
        let native = NativeFormatQueries::load(&context);
        let formats = enumerate(native.as_ref().map(|q| q as &dyn FormatQueries));
        Self {
            context,
            formats,
            main_device,
            scanout_device,
        }
    }
    pub fn formats(&self) -> &DmaBufFormats {
        &self.formats
    }
    pub fn main_device(&self) -> libc::dev_t {
        self.main_device
    }
    pub fn scanout_device(&self) -> libc::dev_t {
        self.scanout_device
    }
    pub fn create_image(&self, attributes: &DmaBufAttributes) -> Option<EglImage> {
        EglImage::create(&self.context, attributes)
    }
    pub fn import(&self, attributes: &DmaBufAttributes) -> Option<Box<GlTexture>> {
        self.context.proc_address("glEGLImageTargetTexture2DOES")?;
        let image = self.create_image(attributes)?;
        let format = if drm_format_has_alpha(attributes.format()) {
            PixelFormat::Rgba8888
        } else {
            PixelFormat::Rgbx8888
        };
        bind_external(
            &self.context,
            image,
            attributes.size(),
            format,
            attributes.y_inverted(),
            has_named_rgb_samples(attributes.format()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compositor::dmabuf_buffer::DmaBufBuffer,
        render::{
            dmabuf::{DmaBufDevice, DmaBufPlane},
            egl_render_target::EglRenderTarget,
            egl_renderer::EglRenderer,
            gl_texture::GlTextureUploader,
            output_render_context::OutputRenderContext,
            renderer::{Color, Renderer},
        },
    };
    use lawn_toolkit::base::geometry::Rect;
    use std::{
        cell::RefCell, collections::BTreeMap, io::Read, os::unix::net::UnixStream, time::Duration,
    };

    fn attributes(
        size: Size,
        format: u32,
        modifier: u64,
        planes: usize,
    ) -> (DmaBufAttributes, Vec<UnixStream>) {
        let mut peer = Vec::new();
        let planes = (0..planes)
            .map(|i| {
                let (fd, p) = UnixStream::pair().unwrap();
                peer.push(p);
                DmaBufPlane {
                    fd: fd.into(),
                    offset: (i * 256 + 16) as u32,
                    stride: ((i + 1) * 64) as u32,
                }
            })
            .collect();
        (
            DmaBufAttributes::new(size, format, modifier, true, planes),
            peer,
        )
    }
    #[test]
    fn source_exact_four_plane_egl_attributes_and_raw_modifier_halves() {
        let raw_format = 0xf1ab1234u32;
        let modifier = 0xaabbccdd12345678u64;
        let (attrs, _) = attributes(Size::new(64, 32), raw_format, modifier, 4);
        let actual = image_attributes(&attrs).unwrap();
        let mut expected = vec![0x3057, 64, 0x3056, 32, 0x3271, raw_format as i32];
        let names = [
            [0x3272, 0x3273, 0x3274, 0x3443, 0x3444],
            [0x3275, 0x3276, 0x3277, 0x3445, 0x3446],
            [0x3278, 0x3279, 0x327a, 0x3447, 0x3448],
            [0x3440, 0x3441, 0x3442, 0x3449, 0x344a],
        ];
        for (i, p) in attrs.planes().enumerate() {
            expected.extend([
                names[i][0],
                p.fd.as_raw_fd(),
                names[i][1],
                p.offset as i32,
                names[i][2],
                p.stride as i32,
                names[i][3],
                0x12345678,
                names[i][4],
                0xaabbccddu32 as i32,
            ]);
        }
        expected.push(EGL_NONE);
        assert_eq!(actual, expected);
        let (implicit, _) = attributes(
            Size::new(2, 2),
            Fourcc::Argb8888 as u32,
            u64::from(Modifier::Invalid),
            1,
        );
        let raw = image_attributes(&implicit).unwrap();
        assert_eq!(
            raw,
            vec![
                0x3057,
                2,
                0x3056,
                2,
                0x3271,
                Fourcc::Argb8888 as i32,
                0x3272,
                implicit.planes().next().unwrap().fd.as_raw_fd(),
                0x3273,
                16,
                0x3274,
                64,
                EGL_NONE
            ]
        );
        for (size, num) in [
            (Size::new(0, 10), 1),
            (Size::new(10, 10), 0),
            (Size::new(10, 10), 5),
        ] {
            let (attrs, _) = attributes(size, raw_format, modifier, num);
            assert!(image_attributes(&attrs).is_none());
        }
    }

    struct RecordingFormats {
        formats: Option<Vec<i32>>,
        modifiers: BTreeMap<i32, Option<Vec<u64>>>,
    }
    impl FormatQueries for RecordingFormats {
        fn formats(&self) -> Option<Vec<i32>> {
            self.formats.clone()
        }
        fn modifiers(&self, format: i32) -> Option<Vec<u64>> {
            self.modifiers.get(&format).cloned().flatten()
        }
    }
    #[test]
    fn source_modifier_discovery_keeps_empty_raw_and_failed_queries_distinct() {
        assert_eq!(
            enumerate(None),
            [
                Fourcc::Argb8888,
                Fourcc::Xrgb8888,
                Fourcc::Abgr8888,
                Fourcc::Xbgr8888
            ]
            .into_iter()
            .map(|f| (f as u32, Vec::new()))
            .collect()
        );
        let raw = 0xa1b2c3d4u32 as i32;
        let ar = Fourcc::Argb8888 as i32;
        let xr = Fourcc::Xrgb8888 as i32;
        let expected = vec![0, 0x12345678f0123456, 5, 5];
        let recording = RecordingFormats {
            formats: Some(vec![raw, ar, xr, raw]),
            modifiers: BTreeMap::from([
                (raw, Some(expected.clone())),
                (ar, Some(vec![])),
                (xr, None),
            ]),
        };
        let result = enumerate(Some(&recording));
        assert_eq!(result.len(), 2);
        assert_eq!(result[&(raw as u32)], expected);
        assert!(result[&(ar as u32)].is_empty());
        assert!(!result.contains_key(&(xr as u32)));
        let failure = RecordingFormats {
            formats: None,
            modifiers: BTreeMap::new(),
        };
        assert!(enumerate(Some(&failure)).is_empty());
        assert!(!drm_format_has_alpha(Fourcc::Xrgb8888 as u32));
        assert!(!drm_format_has_alpha(u32::from_le_bytes(*b"P210")));
        assert!(drm_format_has_alpha(Fourcc::Argb8888 as u32));
        assert!(drm_format_has_alpha(0));
    }

    #[test]
    fn real_mesa_capability_gate_failed_image_import_keeps_borrowed_fds() {
        let context = EglContext::create_surfaceless(8).unwrap();
        let importer = EglDmaBufImporter::new(context.clone());
        assert_eq!(importer.scanout_device(), 0);
        if !context.supports("EGL_EXT_image_dma_buf_import") {
            assert!(importer.formats().is_empty());
            assert_eq!(importer.main_device(), 0);
        }
        let (attrs, mut peers) = attributes(
            Size::new(8, 8),
            0xffff_ffff,
            u64::from(Modifier::Invalid),
            1,
        );
        // Impossible FourCC plus a socket: native format validation must fail
        // without consuming the caller's owned plane fd. A driver can
        // defer fd validation until binding, so use a definite bad format.
        assert!(importer.create_image(&attrs).is_none());
        assert!(importer.import(&attrs).is_none());
        let fd = attrs.planes().next().unwrap().fd;
        assert!(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) } >= 0);
        let mut renderer = EglRenderer::new(context.clone());
        let target = Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&context, Size::new(4, 4)).unwrap(),
        ));
        renderer.set_output_context(OutputRenderContext {
            logical_viewport: Rect::new(0, 0, 4, 4),
            native_target_size: Size::new(4, 4),
            ..Default::default()
        });
        assert!(renderer.begin_frame(target));
        assert_eq!(renderer.dma_buf_formats(), importer.formats());
        // Transferred protocol-plane ownership is released on actual import failure.
        assert!(DmaBufBuffer::create(Some(&mut renderer), attrs).is_none());
        peers[0]
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        assert_eq!(peers[0].read(&mut [0; 1]).unwrap(), 0);
    }

    #[test]
    fn real_gl_backed_eglimage_external_texture_retains_storage_and_draws() {
        let context = EglContext::create_surfaceless(8).unwrap();
        if !context.supports("EGL_KHR_gl_texture_2D_image")
            || !context.supports_gl("GL_OES_EGL_image_external")
        {
            return;
        }
        let source = GlTextureUploader::new(context.clone())
            .create(Size::new(1, 1), &[255, 0, 0, 255], 4, PixelFormat::Rgba8888)
            .unwrap();
        let create: CreateImage =
            unsafe { std::mem::transmute(context.proc_address("eglCreateImageKHR").unwrap()) };
        let destroy: DestroyImage =
            unsafe { std::mem::transmute(context.proc_address("eglDestroyImageKHR").unwrap()) };
        // Real EGL image from ordinary GL storage, *not* a DMA-BUF import.
        let attrs = [0x30bc, 0, 0x30d2, 1, EGL_NONE];
        let raw = unsafe {
            create(
                context.native_display(),
                context.native_context(),
                0x30b1,
                source.name().0.get() as usize as *mut c_void,
                attrs.as_ptr(),
            )
        };
        let image = EglImage {
            context: context.clone(),
            image: NonNull::new(raw).expect("GL-backed EGLImage"),
            destroy,
        };
        let texture = bind_external(
            &context,
            image,
            Size::new(1, 1),
            PixelFormat::Rgbx8888,
            false,
            true,
        )
        .expect("external image texture");
        assert_eq!(texture.target(), TEXTURE_EXTERNAL_OES);
        assert_eq!(GlTexture::usage().imported.textures, 1);
        drop(source); // EGL image independently retains the texture storage
        let mut renderer = EglRenderer::new(context.clone());
        let size = Size::new(8, 8);
        let target = Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&context, size).unwrap(),
        ));
        renderer.set_output_context(OutputRenderContext {
            logical_viewport: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        });
        assert!(renderer.begin_frame(target));
        let captured = renderer.capture_frame(|r| {
            r.clear(Color::default());
            r.draw_texture(texture.as_ref(), Rect::from(size), 1.);
        });
        assert_eq!(captured.pixel(4, 4), 0xffff0000);
        let name = texture.name();
        drop(texture);
        assert_eq!(GlTexture::usage().imported.textures, 0);
        assert!(!unsafe { context.gl().unwrap().is_texture(name) });
    }
}
