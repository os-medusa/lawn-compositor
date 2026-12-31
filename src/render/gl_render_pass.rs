//! Source render-pass geometry, framebuffer/state guards, native nested
//! SDR capture and delayed readback. GPU-backed textures and GLES dispatch
//! reuse the actual native texture/context owners.
#![allow(unsafe_code)]
use super::{
    color_description::{ColorDescription, OutputColorMode},
    color_transform::ColorTransform,
    dmabuf::{DmaBufAttributes, DmaBufFormats, DmaBufPlane},
    egl_context::{CurrentBinding, EglContext},
    egl_dmabuf_importer::EglImage,
    egl_renderer::EglRenderer,
    gl_hdr_color::{ProbeBindings, requires_color_management, working_reference_white},
    gl_texture::GlTexture,
    output_render_context::OutputRenderContext,
    presentation::PresentationSubmission,
    renderer::{Color, Renderer, ShadowLobe},
    rounded_shape::RoundedShape,
    texture::{PixelFormat, Texture},
};
use crate::compositor::{
    buffer::SampledBufferLease, dmabuf_buffer::capture_write_ready, surface::SurfaceBuffer,
};
use glow::HasContext;
use lawn_toolkit::{
    base::geometry::{PointF, Rect, RectF, Size},
    ui::bitmap::{Bitmap, Format},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlendMode {
    #[default]
    SourceOver,
    Copy,
}

#[derive(Clone)]
pub struct BackdropSource {
    pub framebuffer: Option<glow::Framebuffer>,
    pub size: Size,
    pub offset: PointF,
    pub transform: u32,
    pub texture: Option<GlTexture>,
}
impl BackdropSource {
    pub fn oriented(&self) -> Size {
        if self.transform % 2 != 0 {
            self.size.transposed()
        } else {
            self.size
        }
    }
    pub fn framebuffer_rect(&self, rect: Rect) -> Rect {
        let layout = self.oriented();
        let r = rect.translated(
            -(self.offset.x.round() as i32),
            -(self.offset.y.round() as i32),
        );
        let turned = match self.transform {
            1 => Rect::new(
                r.y(),
                layout.width - r.x() - r.width(),
                r.height(),
                r.width(),
            ),
            2 => Rect::new(
                layout.width - r.x() - r.width(),
                layout.height - r.y() - r.height(),
                r.width(),
                r.height(),
            ),
            3 => Rect::new(
                layout.height - r.y() - r.height(),
                r.x(),
                r.height(),
                r.width(),
            ),
            _ => r,
        };
        Rect::new(
            turned.x(),
            self.size.height - turned.y() - turned.height(),
            turned.width(),
            turned.height(),
        )
    }
}
#[derive(Clone)]
struct PassSnapshot {
    viewport: Size,
    offset: PointF,
    blend_mode: BlendMode,
    target_texture: Option<GlTexture>,
    depth: usize,
}
#[derive(Default)]
pub struct GlRenderPass {
    viewport: Size,
    offset: PointF,
    blend_mode: BlendMode,
    target_texture: Option<GlTexture>,
    sources: Vec<BackdropSource>,
    framebuffers: Vec<GlFramebuffer>,
    max_texture_size: i32,
}
impl GlRenderPass {
    pub fn viewport(&self) -> Size {
        self.viewport
    }
    pub(super) fn is_output_pass(&self) -> bool {
        self.sources.is_empty() && self.target_texture.is_none()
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
    fn snapshot(&self) -> PassSnapshot {
        PassSnapshot {
            viewport: self.viewport,
            offset: self.offset,
            blend_mode: self.blend_mode,
            target_texture: self.target_texture.clone(),
            depth: self.sources.len(),
        }
    }
    fn restore(&mut self, saved: PassSnapshot) {
        self.viewport = saved.viewport;
        self.offset = saved.offset;
        self.blend_mode = saved.blend_mode;
        self.target_texture = saved.target_texture;
        self.sources.truncate(saved.depth);
    }
    fn max_texture_size(&mut self, gl: &glow::Context) -> i32 {
        if self.max_texture_size == 0 {
            self.max_texture_size = unsafe { gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE) };
        }
        self.max_texture_size
    }
    fn push_source(&mut self, framebuffer: Option<glow::Framebuffer>, transform: u32) {
        self.sources.push(BackdropSource {
            framebuffer,
            size: self.viewport,
            offset: self.offset,
            transform,
            texture: self.target_texture.clone(),
        });
    }
    pub fn backdrop_sources(
        &self,
        context: &EglContext,
        scale: f64,
        transform: u32,
    ) -> Vec<BackdropSource> {
        let mut sources = self.sources.clone();
        if let Some(gl) = context.gl() {
            let framebuffer = unsafe { gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING) };
            sources.push(BackdropSource {
                framebuffer,
                size: self.viewport,
                offset: self.offset,
                transform,
                texture: self.target_texture.clone(),
            });
        }
        for source in &mut sources {
            source.offset = source.offset * scale;
        }
        sources
    }
    fn attach_cached_framebuffer(
        &mut self,
        context: &Rc<EglContext>,
        texture: glow::Texture,
    ) -> bool {
        let depth = self.sources.len();
        while self.framebuffers.len() <= depth {
            let Some(framebuffer) = GlFramebuffer::new(context) else {
                return false;
            };
            self.framebuffers.push(framebuffer);
        }
        self.framebuffers[depth].attach(texture)
    }
}

fn es3(context: &EglContext) -> bool {
    context.info().version.starts_with("OpenGL ES 3")
}

/// Original source saves only framebuffer (including read FBO on GLES3),
/// viewport and scissor. Pixel transfer buffer bindings are cleared.
struct ScopedGlState {
    context: Rc<EglContext>,
    binding: CurrentBinding,
    es3: bool,
    framebuffer: Option<glow::Framebuffer>,
    read_framebuffer: Option<glow::Framebuffer>,
    viewport: [i32; 4],
    scissor: [i32; 4],
    scissored: bool,
}
impl ScopedGlState {
    fn new(context: Rc<EglContext>) -> Option<Self> {
        let gl = context.gl()?;
        let binding = context.current_binding();
        let es3 = es3(&context);
        let mut viewport = [0; 4];
        let mut scissor = [0; 4];
        let (framebuffer, read_framebuffer, scissored) = unsafe {
            let framebuffer = gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING);
            let read = if es3 {
                let read = gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING);
                gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
                gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
                read
            } else {
                None
            };
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut scissor);
            let enabled = gl.is_enabled(glow::SCISSOR_TEST);
            gl.disable(glow::SCISSOR_TEST);
            (framebuffer, read, enabled)
        };
        Some(Self {
            context,
            binding,
            es3,
            framebuffer,
            read_framebuffer,
            viewport,
            scissor,
            scissored,
        })
    }
}
impl Drop for ScopedGlState {
    fn drop(&mut self) {
        self.context.restore_binding(self.binding);
        if let Some(gl) = self.context.gl() {
            unsafe {
                gl.bind_framebuffer(glow::FRAMEBUFFER, self.framebuffer);
                if self.es3 {
                    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, self.read_framebuffer);
                }
                gl.viewport(
                    self.viewport[0],
                    self.viewport[1],
                    self.viewport[2],
                    self.viewport[3],
                );
                gl.scissor(
                    self.scissor[0],
                    self.scissor[1],
                    self.scissor[2],
                    self.scissor[3],
                );
                if self.scissored {
                    gl.enable(glow::SCISSOR_TEST);
                } else {
                    gl.disable(glow::SCISSOR_TEST);
                }
            }
        }
    }
}
struct GlFramebuffer {
    context: Rc<EglContext>,
    name: glow::Framebuffer,
}
impl GlFramebuffer {
    fn new(context: &Rc<EglContext>) -> Option<Self> {
        let gl = context.gl()?;
        Some(Self {
            context: context.clone(),
            name: unsafe { gl.create_framebuffer().ok()? },
        })
    }
    fn attach(&self, texture: glow::Texture) -> bool {
        let Some(gl) = self.context.gl() else {
            return false;
        };
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(self.name));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            gl.check_framebuffer_status(glow::FRAMEBUFFER) == glow::FRAMEBUFFER_COMPLETE
        }
    }
}
impl Drop for GlFramebuffer {
    fn drop(&mut self) {
        if let Ok(_scope) = self.context.scoped_current() {
            if let Some(gl) = self.context.gl() {
                unsafe {
                    gl.delete_framebuffer(self.name);
                }
            }
        }
    }
}
pub(crate) use super::capture_renderer::CaptureWriteOutcome;

/// GL owns an actual imported write target until positive completion. A
/// failed context retains its native resources (and client buffer claim) in
/// the same proof-tracked batches as sampled textures; its protocol event
/// may not be emitted during uncertain GPU use.
pub(super) struct CaptureWrite {
    native: Option<CaptureWriteResources>,
    lease: Option<SampledBufferLease>,
    failed_after_proof: RefCell<Option<Box<dyn FnOnce()>>>,
}
enum CaptureImage {
    Retained(GlTexture),
    Fresh(Rc<EglImage>),
}

struct CaptureTarget {
    framebuffer: GlFramebuffer,
    _sibling: GlTexture,
    _image: CaptureImage,
}

impl CaptureTarget {
    fn bind(
        context: &Rc<EglContext>,
        size: Size,
        retained: Option<&GlTexture>,
        fresh: impl FnOnce() -> Option<Rc<EglImage>>,
    ) -> Option<Self> {
        if context.checked_gl_error() != glow::NO_ERROR {
            return None;
        }
        let bind = |backing: CaptureImage| {
            let image = match &backing {
                CaptureImage::Retained(texture) => texture.backing_image()?,
                CaptureImage::Fresh(image) => image.as_ref(),
            };
            let sibling = image.bind_2d(context, size, true)?;
            let framebuffer = GlFramebuffer::new(context)?;
            let complete = framebuffer.attach(sibling.name());
            let error = context.checked_gl_error();
            (complete && error == glow::NO_ERROR).then_some(Self {
                framebuffer,
                _sibling: sibling,
                _image: backing,
            })
        };
        // Some sampling imports cannot be attached for writes. Retry the
        // legacy fresh import only before any command writes client storage.
        retained
            .filter(|t| Rc::ptr_eq(t.context(), context))
            .and_then(|t| bind(CaptureImage::Retained(t.clone())))
            .or_else(|| {
                if context.checked_gl_error() != glow::NO_ERROR {
                    return None;
                }
                bind(CaptureImage::Fresh(fresh()?))
            })
    }
}

struct CaptureWriteResources {
    _target: CaptureTarget,
    source: Box<GlTexture>,
    _destination: Option<Rc<dyn SurfaceBuffer>>,
}
impl Drop for CaptureWrite {
    fn drop(&mut self) {
        self.native.take();
        if let Some(lease) = self.lease.take() {
            lease.complete(super::sync_fence::SyncFence::default());
        }
        if let Some(failed) = self.failed_after_proof.get_mut().take() {
            failed();
        }
    }
}

fn allocate(
    context: &Rc<EglContext>,
    size: Size,
    filter: u32,
    linear: bool,
) -> Option<Box<GlTexture>> {
    let gl = context.gl()?;
    let name = unsafe { gl.create_texture().ok()? };
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, Some(name));
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, filter as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, filter as i32);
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
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            if linear { glow::RGBA16F } else { glow::RGBA } as i32,
            size.width,
            size.height,
            0,
            glow::RGBA,
            if linear {
                glow::HALF_FLOAT
            } else {
                glow::UNSIGNED_BYTE
            },
            glow::PixelUnpackData::Slice(None),
        );
        Some(Box::new(GlTexture::from_owned_name(
            context.clone(),
            name,
            size,
            PixelFormat::Rgba8888,
            glow::TEXTURE_2D,
        )))
    }
}
const TRANSPARENT: Color = Color {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 0.,
};

/// Original RendererState and the scoped pass geometry/clip values. Restore
/// on early return/unwind as well as successful paint. No capture records
/// presentation or changes the output damage tracker.
struct RendererStateGuard<'a> {
    renderer: &'a mut EglRenderer,
    context: OutputRenderContext,
    source_color: ColorDescription,
    scale: f64,
    submission: Option<PresentationSubmission>,
    capturing: bool,
    backdrop_scope: u64,
    paint_clip: Option<Rect>,
    pass: PassSnapshot,
    clips: Option<Vec<RoundedShape>>,
}
impl<'a> RendererStateGuard<'a> {
    fn new(renderer: &'a mut EglRenderer, clear_clips: bool) -> Self {
        let context = renderer.state.output_context().clone();
        let source_color = renderer.state.source_color_description();
        let scale = renderer.state.raster_scale();
        let submission = renderer.state.presentation_submission.take();
        let capturing = renderer.state.capturing;
        let backdrop_scope = std::mem::take(&mut renderer.state.backdrop_scope);
        let paint_clip = renderer.state.paint_clip.take();
        let pass = renderer.pass.snapshot();
        let clips = clear_clips.then(|| renderer.state.replace_rounded_clips(Vec::new()));
        renderer
            .state
            .set_source_color_description(ColorDescription::default());
        Self {
            renderer,
            context,
            source_color,
            scale,
            submission,
            capturing,
            backdrop_scope,
            paint_clip,
            pass,
            clips,
        }
    }
    fn renderer(&mut self) -> &mut EglRenderer {
        self.renderer
    }
}
impl Drop for RendererStateGuard<'_> {
    fn drop(&mut self) {
        self.renderer.state.set_output_context(self.context.clone());
        self.renderer.state.set_raster_scale(self.scale);
        self.renderer
            .state
            .set_source_color_description(self.source_color);
        self.renderer.state.presentation_submission = self.submission.take();
        self.renderer.state.capturing = self.capturing;
        self.renderer.state.backdrop_scope = self.backdrop_scope;
        self.renderer.state.paint_clip = self.paint_clip;
        self.renderer.pass.restore(self.pass.clone());
        if let Some(clips) = self.clips.take() {
            self.renderer.state.replace_rounded_clips(clips);
        }
    }
}

fn capture_texture(
    renderer: &mut EglRenderer,
    context: &Rc<EglContext>,
    output: &OutputRenderContext,
    size: Size,
    paint: impl FnOnce(&mut EglRenderer),
) -> Option<Box<GlTexture>> {
    if size.is_empty() {
        return None;
    }
    let managed = renderer.state.color_managed() || requires_color_management(output);
    if managed && renderer.managed.programs.is_none() {
        return None;
    }
    let gl = context.gl()?;
    let limit = renderer.pass.max_texture_size(gl);
    if size.width > limit || size.height > limit {
        return None;
    }
    let mut texture = allocate(context, size, glow::NEAREST, managed)?;
    let framebuffer = GlFramebuffer::new(context)?;
    if !framebuffer.attach(texture.name()) {
        return None;
    }
    let mut sdr = output.clone();
    sdr.color_mode = OutputColorMode::Sdr;
    sdr.has_hdr_content = managed;
    renderer.state.set_output_context(sdr.clone());
    let content = if output.native_content_rect.is_empty() {
        Rect::from(size)
    } else {
        output.native_content_rect
    };
    let origin = output.logical_viewport.top_left();
    renderer.pass.set_geometry(
        content.size(),
        PointF::new(origin.x as f64, origin.y as f64),
    );
    renderer.pass.target_texture = None;
    unsafe {
        gl.viewport(
            content.x(),
            size.height - content.y() - content.height(),
            content.width(),
            content.height(),
        );
        gl.disable(glow::SCISSOR_TEST);
    }
    renderer.state.capturing = true;
    renderer.clear(TRANSPARENT);
    paint(renderer);
    if managed {
        let encoded = allocate(context, size, glow::NEAREST, false)?;
        let destination = GlFramebuffer::new(context)?;
        if !destination.attach(encoded.name())
            || !renderer.resolve_working_color(
                texture.name(),
                size,
                &sdr,
                ColorTransform::default(),
                None,
            )
        {
            return None;
        }
        texture = encoded;
    }
    texture.properties().inverted.set(true);
    Some(texture)
}
fn bitmap_size(size: Size) -> Option<i32> {
    let bytes = i64::from(size.width)
        .checked_mul(i64::from(size.height))?
        .checked_mul(4)?;
    (bytes > 0 && bytes <= 256 * 1024 * 1024).then_some(bytes as i32)
}
fn pack_alignment(gl: &glow::Context, es3: bool) {
    unsafe {
        gl.pixel_store_i32(glow::PACK_ALIGNMENT, 4);
        if es3 {
            // Source renderer assumes these zero; ensure bounds of the Rust
            // readback allocation even if a previous caller changed them.
            gl.pixel_store_i32(glow::PACK_ROW_LENGTH, 0);
            gl.pixel_store_i32(glow::PACK_SKIP_ROWS, 0);
            gl.pixel_store_i32(glow::PACK_SKIP_PIXELS, 0);
        }
    }
}
fn read_image(context: &EglContext, size: Size) -> Bitmap<'static> {
    let mut bitmap = Bitmap::new(size.width, size.height, Format::Rgba8888Premultiplied);
    if bitmap.is_null() {
        return bitmap;
    }
    let Some(gl) = context.gl() else {
        return Bitmap::default();
    };
    pack_alignment(gl, es3(context));
    unsafe {
        gl.read_pixels(
            0,
            0,
            size.width,
            size.height,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(bitmap.bits_mut())),
        );
        if context.checked_gl_error() != glow::NO_ERROR {
            return Bitmap::default();
        }
    }
    bitmap
        .mirrored(false, true)
        .converted(Format::Argb32Premultiplied)
}

/// Source delayed GL pixel-pack buffer. Several output sessions may take the
/// same cached image; collect exactly once, with the originating context.
pub struct GlPendingImage {
    context: Rc<EglContext>,
    buffer: glow::Buffer,
    size: Size,
    taken: Cell<bool>,
    image: RefCell<Bitmap<'static>>,
}
impl GlPendingImage {
    pub fn take(&self) -> Bitmap<'static> {
        if self.taken.replace(true) {
            return self.image.borrow().clone();
        }
        let Ok(_scope) = self.context.scoped_current() else {
            return Bitmap::default();
        };
        let Some(gl) = self.context.gl() else {
            return Bitmap::default();
        };
        let Some(bytes) = bitmap_size(self.size) else {
            return Bitmap::default();
        };
        let mut bitmap = Bitmap::new(
            self.size.width,
            self.size.height,
            Format::Rgba8888Premultiplied,
        );
        if bitmap.is_null() {
            return bitmap;
        }
        unsafe {
            let previous = gl.get_parameter_buffer(glow::PIXEL_PACK_BUFFER_BINDING);
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(self.buffer));
            let pixels = gl.map_buffer_range(glow::PIXEL_PACK_BUFFER, 0, bytes, glow::MAP_READ_BIT);
            if !pixels.is_null() {
                std::ptr::copy_nonoverlapping(
                    pixels,
                    bitmap.bits_mut().as_mut_ptr(),
                    bytes as usize,
                );
                gl.unmap_buffer(glow::PIXEL_PACK_BUFFER);
            }
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, previous);
            if !pixels.is_null() {
                *self.image.borrow_mut() = bitmap
                    .mirrored(false, true)
                    .converted(Format::Argb32Premultiplied);
            }
        }
        self.image.borrow().clone()
    }
}
impl Drop for GlPendingImage {
    fn drop(&mut self) {
        if let Ok(_scope) = self.context.scoped_current() {
            if let Some(gl) = self.context.gl() {
                unsafe {
                    gl.delete_buffer(self.buffer);
                }
            }
        }
    }
}

impl EglRenderer {
    /// Advertise only formats actually allocated by this renderer's GBM device,
    /// imported as EGLImages and accepted as GL color attachments.
    pub fn capture_dma_buf_formats(&self) -> &DmaBufFormats {
        &self
            .capture_formats
            .get_or_init(|| self.probe_capture_formats())
            .0
    }
    pub fn capture_dma_buf_device(&self) -> libc::dev_t {
        self.capture_formats
            .get_or_init(|| self.probe_capture_formats())
            .1
    }
    fn probe_capture_formats(&self) -> (DmaBufFormats, libc::dev_t) {
        use smithay::{
            backend::allocator::{Fourcc, Modifier},
            reexports::drm::node::{DrmNode, NodeType},
        };
        let mut formats = DmaBufFormats::new();
        let context = &self.context;
        if !context.has_capture_device() {
            return (formats, 0);
        }
        let Ok(_current) = context.scoped_current() else {
            return (formats, 0);
        };
        if context
            .proc_address("glEGLImageTargetTexture2DOES")
            .is_none()
        {
            return (formats, 0);
        }
        let Some(_bindings) = ProbeBindings::new(context) else {
            return (formats, 0);
        };
        let device = DrmNode::from_dev_id(context.scanout_device() as _)
            .ok()
            .and_then(|node| node.node_with_type(NodeType::Render))
            .and_then(Result::ok)
            .map(|node| node.dev_id() as libc::dev_t)
            .filter(|&dev| dev != 0)
            .unwrap_or_else(|| self.importer.main_device());
        let size = Size::new(16, 16);
        for format in [Fourcc::Argb8888, Fourcc::Xrgb8888] {
            let mut modifiers = Vec::new();
            for explicit in [true, false] {
                let Some(bo) = context.capture_probe_bo(format, explicit) else {
                    continue;
                };
                let modifier = u64::from(bo.modifier());
                if (explicit && modifier != u64::from(Modifier::Linear))
                    || modifiers.contains(&modifier)
                {
                    continue;
                }
                let Ok(fd) = bo.fd() else {
                    continue;
                };
                let attrs = DmaBufAttributes::new(
                    size,
                    format as u32,
                    modifier,
                    false,
                    vec![DmaBufPlane {
                        fd,
                        offset: 0,
                        stride: bo.stride(),
                    }],
                );
                if !capture_write_ready(&attrs) {
                    continue;
                }
                let Some(image) = self.importer.create_image(&attrs) else {
                    continue;
                };
                let Some(texture) = image.bind_2d(context, size, false) else {
                    continue;
                };
                let Some(framebuffer) = GlFramebuffer::new(context) else {
                    continue;
                };
                let complete = framebuffer.attach(texture.name());
                let error = context.checked_gl_error();
                if complete && error == glow::NO_ERROR {
                    modifiers.push(modifier);
                }
            }
            if !modifiers.is_empty() {
                formats.insert(format as u32, modifiers);
            }
        }
        (formats, device)
    }
    /// Ext-image-copy-capture has no explicit release fence event. Return a
    /// terminal success/failure only when the client can actually reuse its
    /// destination, independent of output presentation or a failed modeset.
    pub(crate) fn capture_to_buffer(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        buffer: &Rc<dyn SurfaceBuffer>,
        paint: impl FnOnce(&mut Self),
        authorize_write: impl FnOnce() -> bool,
        failed_after_proof: impl FnOnce() + 'static,
    ) -> CaptureWriteOutcome {
        let Some(attributes) = buffer.scanout_attributes() else {
            return CaptureWriteOutcome::Rejected;
        };
        let Some(lease) = buffer.buffer().try_lease_capture_write() else {
            return CaptureWriteOutcome::Rejected;
        };
        if !self.can_capture_to_dma_buf(size, attributes) {
            lease.complete(super::sync_fence::SyncFence::default());
            return CaptureWriteOutcome::Rejected;
        }
        let imported = buffer.imported_texture();
        let retained = imported
            .as_deref()
            .filter(|i| std::ptr::eq(i.attributes(), attributes))
            .and_then(|i| i.texture().downcast_ref::<GlTexture>());
        self.capture_to_owned_image(
            output,
            size,
            |renderer| {
                CaptureTarget::bind(&renderer.context, size, retained, || {
                    renderer.importer.create_image(attributes).map(Rc::new)
                })
            },
            Some((buffer.clone(), lease)),
            paint,
            authorize_write,
            failed_after_proof,
            Self::finish_gpu_reads,
        )
    }
    fn can_capture_to_dma_buf(&self, size: Size, attributes: &DmaBufAttributes) -> bool {
        self.current.is_some()
            && !self.frame_failed
            && attributes.size() == size
            && self
                .capture_dma_buf_formats()
                .get(&attributes.format())
                .is_some_and(|modifiers| modifiers.contains(&attributes.modifier()))
            && capture_write_ready(attributes)
    }

    // Only native test fixtures may supply attributes without a SurfaceBuffer
    // storage claim. Production capture must go through capture_to_buffer.
    #[cfg(test)]
    fn capture_to_dma_buf(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        attributes: &DmaBufAttributes,
        paint: impl FnOnce(&mut Self),
    ) -> bool {
        if !self.can_capture_to_dma_buf(size, attributes) {
            return false;
        }
        let Some(image) = self.importer.create_image(attributes) else {
            return false;
        };
        self.capture_to_test_target(
            output,
            size,
            |r| CaptureTarget::bind(&r.context, size, None, || Some(Rc::new(image))),
            paint,
        )
    }
    #[cfg(test)]
    fn capture_to_test_target(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        bind: impl FnOnce(&Self) -> Option<CaptureTarget>,
        paint: impl FnOnce(&mut Self),
    ) -> bool {
        self.capture_to_owned_image(
            output,
            size,
            bind,
            None,
            paint,
            || true,
            || {},
            Self::finish_gpu_reads,
        ) == CaptureWriteOutcome::Complete
    }

    fn capture_to_owned_image(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        bind: impl FnOnce(&Self) -> Option<CaptureTarget>,
        destination: Option<(Rc<dyn SurfaceBuffer>, SampledBufferLease)>,
        paint: impl FnOnce(&mut Self),
        authorize_write: impl FnOnce() -> bool,
        failed_after_proof: impl FnOnce() + 'static,
        finish: impl FnOnce(&EglContext) -> bool,
    ) -> CaptureWriteOutcome {
        // Before the first write command every error is safely rejectable.
        // Return the reservation with no dependency on these preflight failures.
        let (destination, lease) = destination.unzip();
        let mut reservation = CaptureWrite {
            native: None,
            lease,
            failed_after_proof: RefCell::default(),
        };
        if self.current.is_none()
            || self.frame_failed
            || self
                .context
                .proc_address("glEGLImageTargetTexture2DOES")
                .is_none()
        {
            return CaptureWriteOutcome::Rejected;
        }
        let context = self.context.clone();
        let Some(_state) = ScopedGlState::new(context.clone()) else {
            return CaptureWriteOutcome::Rejected;
        };
        let Some(target) = bind(self) else {
            return CaptureWriteOutcome::Rejected;
        };
        // Preflight must not consume the one-shot paint on failure. Disarm
        // the client FBO; only the private capture texture may receive paint.
        let gl = context.gl().expect("current capture context");
        unsafe { gl.bind_framebuffer(glow::FRAMEBUFFER, None) };
        if context.checked_gl_error() != glow::NO_ERROR {
            return CaptureWriteOutcome::Rejected;
        }
        let mut guard = RendererStateGuard::new(self, true);
        let renderer = guard.renderer();
        let Some(texture) = capture_texture(renderer, &context, output, size, paint) else {
            return CaptureWriteOutcome::Rejected;
        };
        // Scene painting may invoke a callback that stops capture or changes
        // the privacy epoch. The temporary texture is compositor-owned;
        // never copy its pixels into a client destination after revocation.
        if !authorize_write() {
            return CaptureWriteOutcome::Revoked;
        }
        if renderer.frame_failed {
            return CaptureWriteOutcome::Rejected;
        }
        // Paint and the authorization callback ran external code. Recheck
        // the current context before rebinding this context's framebuffer.
        let Some(gl) = context.gl().filter(|_| !context.observed_loss()) else {
            return CaptureWriteOutcome::Rejected;
        };
        renderer.state.set_output_context(OutputRenderContext {
            output_id: output.output_id.clone(),
            logical_viewport: Rect::from(size),
            native_target_size: size,
            native_content_rect: Rect::from(size),
            ..Default::default()
        });
        renderer.pass.set_geometry(size, PointF::default());
        renderer.pass.set_blend_mode(BlendMode::Copy);
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(target.framebuffer.name));
            gl.viewport(0, 0, size.width, size.height);
            gl.disable(glow::SCISSOR_TEST);
        }
        if context.checked_gl_error() != glow::NO_ERROR {
            return CaptureWriteOutcome::Rejected;
        }
        // Capture is bottom-up. Sample it as top-down, replacing every pixel
        // of the reused client buffer without CPU readback. Register the
        // exact native storage before submitting its first write.
        texture.properties().inverted.set(false);
        reservation.native = Some(CaptureWriteResources {
            _target: target,
            source: texture,
            _destination: destination,
        });
        let reservation = Rc::new(reservation);
        renderer.capture_writes.record(&reservation);
        renderer.draw_texture(
            reservation.native.as_ref().unwrap().source.as_ref(),
            Rect::from(size),
            1.,
        );

        // A protocol frame.ready/failed has no fence. A timestamp, glFlush
        // or KMS acceptance cannot be used as a completion substitute.
        // This intentional synchronous boundary is isolated to client DMA-BUF
        // capture; ordinary compositing retains asynchronous sampled batches.
        let draw_error = context.checked_gl_error();
        if finish(&context) {
            renderer.gpu_reads.drain_proven();
            renderer.capture_writes.drain_proven();
            if !renderer.frame_failed && draw_error == glow::NO_ERROR {
                CaptureWriteOutcome::Complete
            } else {
                CaptureWriteOutcome::Rejected
            }
        } else {
            reservation
                .failed_after_proof
                .replace(Some(Box::new(failed_after_proof)));
            renderer
                .capture_writes
                .seal(super::sync_fence::SyncFence::uncertain(), None);
            renderer.frame_failed = true;
            CaptureWriteOutcome::Unproven
        }
    }
    pub(super) fn render_shadow_native(
        &mut self,
        size: Size,
        lobes: &[ShadowLobe],
        paint: impl FnOnce(&mut Self),
    ) -> Option<Box<dyn Texture>> {
        self.current.as_ref()?;
        let shadow = self.drop_shadow.clone()?;
        let mut guard = RendererStateGuard::new(self, true);
        let renderer = guard.renderer();
        renderer.state.set_raster_scale(1.);
        shadow.render(renderer, size, lobes, paint)
    }
    pub fn supports_managed_sdr_capture(&mut self) -> bool {
        self.supports_managed_color()
    }
    pub fn capture_transition_texture<T: super::egl_renderer::SceneRenderTarget + 'static>(
        &mut self,
        target: Rc<RefCell<T>>,
        mut output: OutputRenderContext,
        paint: impl FnOnce(&mut Self),
    ) -> Option<Box<GlTexture>> {
        if self.current.is_some() || output.logical_viewport.is_empty() {
            return None;
        }
        let context = self.context.clone();
        let _current = context.scoped_current().ok()?;
        let managed = requires_color_management(&output);
        if !self.recover_gpu_reads()
            || !self.ensure_programs()
            || (managed && !self.initialize_managed_color())
        {
            return None;
        }
        let mut size = if output.native_content_rect.is_empty() {
            target.borrow().size()
        } else {
            output.native_content_rect.size()
        };
        if output.transform % 2 != 0 {
            size = size.transposed();
        }
        output.native_target_size = size;
        output.native_content_rect = Rect::from(size);
        output.transform = 0;
        output.color_mode = OutputColorMode::Sdr;
        output.has_hdr_content = managed;
        // The output is a geometry anchor, never bound as a new frame.
        let previous_failed = self.frame_failed;
        self.current = Some(target);
        if let Some(backdrop) = &self.backdrop {
            backdrop.borrow_mut().set_drawing(true);
        }
        self.frame_failed = false;
        struct Anchor<'a> {
            renderer: &'a mut EglRenderer,
            failed: bool,
        }
        impl Drop for Anchor<'_> {
            fn drop(&mut self) {
                self.renderer.seal_gpu_reads();
                self.renderer.current = None;
                if let Some(backdrop) = &self.renderer.backdrop {
                    backdrop.borrow_mut().set_drawing(false);
                }
                self.renderer.frame_failed = self.failed;
            }
        }
        let anchor = Anchor {
            renderer: self,
            failed: previous_failed,
        };
        let _state = ScopedGlState::new(context.clone())?;
        let mut guard = RendererStateGuard::new(anchor.renderer, true);
        let renderer = guard.renderer();
        // Do not inherit a previously rendered head's color state. Pure
        // SDR snapshots keep ordinary blur/alpha and work without FP16;
        // HDR or tagged content still goes through the managed SDR resolve.
        renderer.state.set_output_context(output.clone());
        let result = capture_texture(renderer, &context, &output, size, paint);
        renderer.seal_gpu_reads();
        if renderer.frame_failed { None } else { result }
    }
    pub fn capture_frame(&mut self, paint: impl FnOnce(&mut Self)) -> Bitmap<'static> {
        let Some(target) = self.current.as_ref() else {
            return Bitmap::default();
        };
        if self.pass.viewport().is_empty() {
            return Bitmap::default();
        }
        let size = target.borrow().size();
        self.capture_image_impl(&self.state.output_context().clone(), size, false, paint)
    }
    pub fn capture_image(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        paint: impl FnOnce(&mut Self),
    ) -> Bitmap<'static> {
        self.capture_image_impl(output, size, true, paint)
    }
    fn capture_image_impl(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        clear_clips: bool,
        paint: impl FnOnce(&mut Self),
    ) -> Bitmap<'static> {
        if self.current.is_none() || bitmap_size(size).is_none() {
            return Bitmap::default();
        }
        let context = self.context.clone();
        let Some(_state) = ScopedGlState::new(context.clone()) else {
            return Bitmap::default();
        };
        let mut guard = RendererStateGuard::new(self, clear_clips);
        let renderer = guard.renderer();
        let Some(texture) = capture_texture(renderer, &context, output, size, paint) else {
            return Bitmap::default();
        };
        let Some(framebuffer) = GlFramebuffer::new(&context) else {
            return Bitmap::default();
        };
        if !framebuffer.attach(texture.name()) {
            return Bitmap::default();
        }
        read_image(&context, size)
    }
    /// Original GlRenderPass::snapshot, returning the inverted native texture.
    pub fn snapshot(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        paint: impl FnOnce(&mut Self),
    ) -> Option<Box<GlTexture>> {
        self.current.as_ref()?;
        let context = self.context.clone();
        let Some(_state) = ScopedGlState::new(context.clone()) else {
            return None;
        };
        let mut guard = RendererStateGuard::new(self, false);
        capture_texture(guard.renderer(), &context, output, size, paint)
    }
    pub fn capture_frame_later(
        &mut self,
        paint: impl FnOnce(&mut Self),
    ) -> Option<Rc<GlPendingImage>> {
        let size = self.current.as_ref()?.borrow().size();
        if self.pass.viewport().is_empty() {
            return None;
        }
        self.readback_impl(&self.state.output_context().clone(), size, false, paint)
    }
    pub fn capture_image_later(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        paint: impl FnOnce(&mut Self),
    ) -> Option<Rc<GlPendingImage>> {
        self.readback_impl(output, size, true, paint)
    }
    fn readback_impl(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        clear_clips: bool,
        paint: impl FnOnce(&mut Self),
    ) -> Option<Rc<GlPendingImage>> {
        self.current.as_ref()?;
        let context = self.context.clone();
        if !es3(&context) {
            return None;
        }
        let bytes = bitmap_size(size)?;
        let _state = ScopedGlState::new(context.clone())?;
        let mut guard = RendererStateGuard::new(self, clear_clips);
        let texture = capture_texture(guard.renderer(), &context, output, size, paint)?;
        let framebuffer = GlFramebuffer::new(&context)?;
        if !framebuffer.attach(texture.name()) {
            return None;
        }
        let gl = context.gl()?;
        let buffer = unsafe { gl.create_buffer().ok()? };
        let pending = Rc::new(GlPendingImage {
            context: context.clone(),
            buffer,
            size,
            taken: Cell::new(false),
            image: RefCell::default(),
        });
        unsafe {
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, Some(buffer));
            gl.buffer_data_size(glow::PIXEL_PACK_BUFFER, bytes, glow::STREAM_READ);
            pack_alignment(gl, true);
            gl.read_pixels(
                0,
                0,
                size.width,
                size.height,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::BufferOffset(0),
            );
            gl.bind_buffer(glow::PIXEL_PACK_BUFFER, None);
            if context.checked_gl_error() != glow::NO_ERROR {
                return None;
            }
        }
        Some(pending)
    }
    pub fn render_to_image(
        &mut self,
        size: Size,
        paint: impl FnOnce(&mut Self),
    ) -> Bitmap<'static> {
        if self.current.is_none() || bitmap_size(size).is_none() {
            return Bitmap::default();
        }
        if self.state.color_managed() {
            let mut output = self.state.output_context().clone();
            output.logical_viewport = Rect::from(size);
            output.native_target_size = size;
            output.native_content_rect = Rect::default();
            output.transform = 0;
            output.scale = 1.;
            return self.capture_image(&output, size, paint);
        }
        let context = self.context.clone();
        let Some(_state) = ScopedGlState::new(context.clone()) else {
            return Bitmap::default();
        };
        let mut guard = RendererStateGuard::new(self, true);
        let renderer = guard.renderer();
        let Some(gl) = context.gl() else {
            return Bitmap::default();
        };
        let limit = renderer.pass.max_texture_size(gl);
        if size.width > limit || size.height > limit {
            return Bitmap::default();
        }
        let Some(texture) = allocate(&context, size, glow::NEAREST, false) else {
            return Bitmap::default();
        };
        let previous = unsafe { gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING) };
        let Some(framebuffer) = GlFramebuffer::new(&context) else {
            return Bitmap::default();
        };
        if !framebuffer.attach(texture.name()) {
            return Bitmap::default();
        }
        renderer
            .pass
            .push_source(previous, renderer.state.output_context().transform);
        renderer.pass.target_texture = None;
        let mut output = renderer.state.output_context().clone();
        output.transform = 0;
        output.scale = 1.;
        output.logical_viewport = Rect::from(size);
        output.native_content_rect = Rect::from(size);
        renderer.state.set_output_context(output);
        renderer.pass.set_geometry(size, PointF::new(0., 0.));
        unsafe {
            gl.viewport(0, 0, size.width, size.height);
            gl.disable(glow::SCISSOR_TEST);
        }
        renderer.clear(TRANSPARENT);
        paint(renderer);
        read_image(&context, size)
    }
    /// Original fractional offscreen allocation/partial repaint, one FBO
    /// per nesting depth. Texture stores only actual native GL contents.
    pub fn render_to_texture(
        &mut self,
        texture: &mut Option<Box<dyn Texture>>,
        bounds: Rect,
        repaint: Rect,
        paint: impl FnOnce(&mut Self),
    ) -> bool {
        if self.current.is_none() || bounds.is_empty() {
            return false;
        }
        let context = self.context.clone();
        let Some(_state) = ScopedGlState::new(context.clone()) else {
            return false;
        };
        let mut guard = RendererStateGuard::new(self, false);
        let renderer = guard.renderer();
        let scale = renderer.state.raster_scale();
        if !scale.is_finite() || scale <= 0. {
            return false;
        }
        let origin = renderer.state.output_context().logical_viewport.top_left();
        let origin = PointF::new(origin.x as f64, origin.y as f64);
        let device = RectF::new(
            (bounds.x() as f64 - origin.x) * scale,
            (bounds.y() as f64 - origin.y) * scale,
            bounds.width() as f64 * scale,
            bounds.height() as f64 * scale,
        );
        let coverage = device.to_enclosing_rect();
        let fractional = i32::from(scale != scale.floor());
        let Some(width) = ((bounds.width() as f64 * scale).ceil() as i32).checked_add(fractional)
        else {
            return false;
        };
        let Some(height) = ((bounds.height() as f64 * scale).ceil() as i32).checked_add(fractional)
        else {
            return false;
        };
        let allocation = Size::new(width, height);
        let Some(gl) = context.gl() else {
            return false;
        };
        let limit = renderer.pass.max_texture_size(gl);
        if allocation.is_empty() || allocation.width > limit || allocation.height > limit {
            return false;
        }
        let output = renderer.state.output_context();
        let managed = renderer.state.color_managed();
        if managed && renderer.managed.programs.is_none() {
            return false;
        }
        let working = managed.then_some(output.color_mode);
        let white = working_reference_white(output);
        let peak = if output.color_mode == OutputColorMode::HdrPq {
            output.peak_luminance
        } else {
            100.
        };
        let compatible = texture
            .as_deref()
            .and_then(|t| t.downcast_ref::<GlTexture>())
            .is_some_and(|t| {
                t.size() == allocation
                    && Rc::ptr_eq(t.context(), &context)
                    && t.properties().working_color.get() == working
                    && (!managed
                        || (t.properties().working_white.get() == white
                            && t.properties().working_peak.get() == peak))
                    && t.target() == glow::TEXTURE_2D
            });
        let mut scissor = Rect::default();
        if !compatible {
            let Some(new) = allocate(&context, allocation, glow::LINEAR, managed) else {
                return false;
            };
            new.properties().inverted.set(true);
            new.properties().working_color.set(working);
            new.properties().working_white.set(white);
            new.properties().working_peak.set(peak);
            *texture = Some(new);
        } else if !repaint.is_empty() {
            scissor = RectF::new(
                (repaint.x() as f64 - origin.x) * scale,
                (repaint.y() as f64 - origin.y) * scale,
                repaint.width() as f64 * scale,
                repaint.height() as f64 * scale,
            )
            .to_enclosing_rect()
            .translated(-coverage.x(), -coverage.y())
            .intersected(Rect::from(allocation));
        }
        let Some(target) = texture
            .as_deref()
            .and_then(|t| t.downcast_ref::<GlTexture>())
        else {
            return false;
        };
        if target.properties().mipmapped.replace(false) {
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, Some(target.name()));
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MIN_FILTER,
                    glow::LINEAR as i32,
                );
            }
        }
        target
            .properties()
            .content_pixels
            .set(device.translated(-coverage.x() as f64, -coverage.y() as f64));
        let previous = unsafe { gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING) };
        if !renderer
            .pass
            .attach_cached_framebuffer(&context, target.name())
        {
            return false;
        }
        renderer
            .pass
            .push_source(previous, renderer.state.output_context().transform);
        renderer.pass.target_texture = Some(target.clone());
        let mut output = renderer.state.output_context().clone();
        output.transform = 0;
        output.scale = scale;
        renderer.state.set_output_context(output);
        renderer.pass.set_geometry(
            allocation,
            origin + PointF::new(coverage.x() as f64 / scale, coverage.y() as f64 / scale),
        );
        unsafe {
            gl.viewport(0, 0, allocation.width, allocation.height);
            if scissor.is_empty() {
                gl.disable(glow::SCISSOR_TEST);
            } else {
                gl.enable(glow::SCISSOR_TEST);
                gl.scissor(
                    scissor.x(),
                    allocation.height - scissor.y() - scissor.height(),
                    scissor.width(),
                    scissor.height(),
                );
            }
        }
        renderer.state.paint_clip = Some(if scissor.is_empty() {
            bounds
        } else {
            bounds.intersected(repaint.adjusted(-1, -1, 1, 1))
        });
        renderer.clear(TRANSPARENT);
        paint(renderer);
        true
    }
    pub fn backdrop_sources(&self) -> Vec<BackdropSource> {
        self.pass.backdrop_sources(
            &self.context,
            self.state.raster_scale(),
            self.state.output_context().transform,
        )
    }
    pub fn generate_mipmaps(&mut self, texture: &dyn Texture) {
        if self.current.is_none() {
            return;
        }
        let Some(t) = texture.downcast_ref::<GlTexture>() else {
            return;
        };
        if t.properties().mipmapped.get()
            || t.target() != glow::TEXTURE_2D
            || !Rc::ptr_eq(t.context(), &self.context)
            || (!es3(&self.context) && !self.context.supports_gl("GL_OES_texture_npot"))
        {
            return;
        }
        let Some(gl) = self.context.gl() else {
            return;
        };
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(t.name()));
            gl.generate_mipmap(glow::TEXTURE_2D);
            gl.tex_parameter_i32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MIN_FILTER,
                glow::LINEAR_MIPMAP_LINEAR as i32,
            );
            let ok = self.context.checked_gl_error() == glow::NO_ERROR;
            t.properties().mipmapped.set(ok);
            if !ok {
                gl.tex_parameter_i32(
                    glow::TEXTURE_2D,
                    glow::TEXTURE_MIN_FILTER,
                    glow::LINEAR as i32,
                );
            }
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }
    pub fn limit_mipmap_level(&mut self, texture: &dyn Texture, level: i32) {
        if self.current.is_none() || !es3(&self.context) {
            return;
        }
        let Some(t) = texture.downcast_ref::<GlTexture>() else {
            return;
        };
        if !t.properties().mipmapped.get() || !Rc::ptr_eq(t.context(), &self.context) {
            return;
        }
        let Some(gl) = self.context.gl() else {
            return;
        };
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(t.name()));
            gl.tex_parameter_f32(
                glow::TEXTURE_2D,
                glow::TEXTURE_MAX_LOD,
                if level < 0 { 1000. } else { level as f32 },
            );
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }
}

#[cfg(test)]
mod image_capture_tests {
    use super::*;
    use crate::render::egl_render_target::EglRenderTarget;
    use smithay::backend::allocator::{Fourcc, Modifier};

    #[test]
    fn native_image_capture_writes_top_down_and_restores_active_output() {
        let context = EglContext::create_surfaceless(8).unwrap();
        if !context.supports("EGL_KHR_gl_texture_2D_image")
            || !context.supports_gl("GL_OES_EGL_image")
        {
            return;
        }
        let size = Size::new(16, 12);
        let target = Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&context, size).unwrap(),
        ));
        let mut renderer = EglRenderer::new(context.clone());
        assert!(renderer.capture_dma_buf_formats().is_empty());
        assert_eq!(renderer.capture_dma_buf_device(), 0);
        let display = OutputRenderContext {
            output_id: "display".into(),
            logical_viewport: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        };
        renderer.set_output_context(display.clone());
        assert!(renderer.begin_frame(target));
        renderer.clear(Color {
            r: 0.,
            g: 0.,
            b: 1.,
            a: 1.,
        });
        // Actual EGLImage storage, not a synthetic exported DMA-BUF.
        let destination = renderer
            .uploader()
            .create(
                size,
                &vec![255; (size.width * size.height * 4) as usize],
                (size.width * 4) as i32,
                PixelFormat::Rgba8888,
            )
            .unwrap();
        let image = EglImage::from_gl_texture(&context, &destination).expect("native GL image");
        let mut owner = image.bind_2d(&context, size, true).unwrap();
        owner.own_image(image);
        let retained = |r: &EglRenderer| {
            CaptureTarget::bind(&r.context, size, Some(&owner), || {
                panic!("same-context capture must not import again")
            })
        };
        assert!(!renderer.capture_to_test_target(
            &display,
            size,
            |r| CaptureTarget::bind(&r.context, size, None, || None),
            |_| panic!("refused target must not consume the scene paint")
        ));
        let gl = context.gl().unwrap();
        let saved_framebuffer = unsafe { gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING) };
        unsafe {
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(3, 2, 1, 1);
        }
        for managed in [false, true] {
            if managed && !renderer.supports_managed_sdr_capture() {
                continue;
            }
            for transform in 0..4 {
                let content = Rect::new(2, 1, 12, 10);
                let logical = if transform % 2 == 0 {
                    content.size()
                } else {
                    content.size().transposed()
                };
                let output = OutputRenderContext {
                    output_id: "capture".into(),
                    logical_viewport: Rect::from(logical),
                    native_target_size: size,
                    native_content_rect: content,
                    transform,
                    has_hdr_content: managed,
                    ..Default::default()
                };
                let paint = |r: &mut EglRenderer| {
                    r.fill_rect(
                        Rect::new(0, 0, 3, 2),
                        Color {
                            r: 1.,
                            g: 0.,
                            b: 0.,
                            a: 1.,
                        },
                    );
                    r.fill_rect(
                        Rect::new(1, 3, 2, 4),
                        Color {
                            r: 0.,
                            g: 0.5,
                            b: 0.,
                            a: 0.5,
                        },
                    );
                };
                let expected = renderer.capture_image(&output, size, paint);
                assert_eq!(expected.size(), size);
                assert!(renderer.capture_to_test_target(&output, size, retained, paint));
                assert_eq!(renderer.state.output_context(), &display);
                assert!(!renderer.state.capturing);
                assert_eq!(renderer.pass.blend_mode(), BlendMode::SourceOver);
                assert_eq!(
                    unsafe { gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING) },
                    saved_framebuffer
                );
                assert!(unsafe { gl.is_enabled(glow::SCISSOR_TEST) });
                let mut scissor = [0; 4];
                unsafe {
                    gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut scissor);
                }
                assert_eq!(scissor, [3, 2, 1, 1]);
                {
                    let _restore = ScopedGlState::new(context.clone()).unwrap();
                    let fbo = GlFramebuffer::new(&context).unwrap();
                    assert!(fbo.attach(destination.name()));
                    // Raw GL row zero must equal the top of the scene.
                    // Unlike read_image, do not mirror.
                    let mut raw =
                        Bitmap::new(size.width, size.height, Format::Rgba8888Premultiplied);
                    pack_alignment(gl, es3(&context));
                    unsafe {
                        gl.read_pixels(
                            0,
                            0,
                            size.width,
                            size.height,
                            glow::RGBA,
                            glow::UNSIGNED_BYTE,
                            glow::PixelPackData::Slice(Some(raw.bits_mut())),
                        );
                    }
                    raw = raw.converted(Format::Argb32Premultiplied);
                    assert_eq!(
                        raw.bits(),
                        expected.bits(),
                        "transform {transform}, managed {managed}"
                    );
                }
            }
        }
        // Never advertise capture on software without a GBM device, nor paint
        // into an unsupported format/size.
        let attrs = DmaBufAttributes::new(
            size,
            Fourcc::Argb8888 as u32,
            u64::from(Modifier::Linear),
            false,
            vec![],
        );
        assert!(
            !renderer.capture_to_dma_buf(&display, size, &attrs, |_| panic!(
                "unsupported software capture"
            ))
        );
        let mut pixel = [0; 4];
        unsafe {
            gl.read_pixels(
                3,
                3,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixel)),
            );
            assert_eq!(gl.get_error(), glow::NO_ERROR);
        }
        assert_eq!(pixel, [0, 0, 255, 255]);
        renderer.cancel_frame();
        assert!(
            !renderer
                .capture_to_test_target(&display, size, retained, |_| panic!("no active frame"))
        );
    }

    #[test]
    fn capture_falls_back_for_unrenderable_or_foreign_retained_images() {
        let first = EglContext::create_surfaceless(8).unwrap();
        let other = EglContext::create_surfaceless(8).unwrap();
        let size = Size::new(4, 4);
        let texture = |context: &Rc<EglContext>| {
            EglRenderer::new(context.clone())
                .uploader()
                .create(size, &[255; 64], 16, PixelFormat::Rgba8888)
                .unwrap()
        };
        let _first = first.scoped_current().unwrap();
        let mut owner = texture(&first);
        let image = EglImage::from_gl_texture(&first, &owner).expect("software EGLImage");
        owner.own_image(image);
        // A depth EGLImage can be sampled but cannot be a color attachment.
        // Use a real driver refusal where Mesa supports depth image export.
        let mut depth = texture(&first);
        let gl = first.gl().unwrap();
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, Some(depth.name()));
            gl.tex_image_2d(
                glow::TEXTURE_2D,
                0,
                glow::DEPTH_COMPONENT as i32,
                size.width,
                size.height,
                0,
                glow::DEPTH_COMPONENT,
                glow::UNSIGNED_SHORT,
                glow::PixelUnpackData::Slice(None),
            );
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
        if first.checked_gl_error() == glow::NO_ERROR
            && let Some(image) = EglImage::from_gl_texture(&first, &depth)
        {
            depth.own_image(image);
            let fallback = texture(&first);
            let imports = Cell::new(0);
            let _target = CaptureTarget::bind(&first, size, Some(&depth), || {
                imports.set(imports.get() + 1);
                EglImage::from_gl_texture(&first, &fallback).map(Rc::new)
            })
            .unwrap();
            assert_eq!(
                imports.get(),
                1,
                "incomplete retained FBO needs a fresh image"
            );
        }
        let _other = other.scoped_current().unwrap();
        let other_storage = texture(&other);
        let imports = Cell::new(0);
        let _target = CaptureTarget::bind(&other, size, Some(&owner), || {
            imports.set(imports.get() + 1);
            EglImage::from_gl_texture(&other, &other_storage).map(Rc::new)
        })
        .unwrap();
        assert_eq!(imports.get(), 1);
    }

    #[test]
    fn unfinished_capture_write_pins_egl_import_until_checked_finish() {
        let context = EglContext::create_surfaceless(8).unwrap();
        if !context.supports("EGL_KHR_gl_texture_2D_image")
            || !context.supports_gl("GL_OES_EGL_image")
        {
            return;
        }
        let size = Size::new(8, 8);
        let target = Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&context, size).unwrap(),
        ));
        let mut renderer = EglRenderer::new(context.clone());
        let output = OutputRenderContext {
            output_id: "display".into(),
            logical_viewport: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        };
        renderer.set_output_context(output.clone());
        assert!(renderer.begin_frame(target));
        let destination = renderer
            .uploader()
            .create(size, &vec![255; 8 * 8 * 4], 8 * 4, PixelFormat::Rgba8888)
            .unwrap();
        let image = Rc::new(EglImage::from_gl_texture(&context, &destination).unwrap());
        let weak_image = Rc::downgrade(&image);
        let notified = Rc::new(Cell::new(false));
        let notify = notified.clone();
        // Issue a real GL capture write, then inject failed proof. Neither
        // the owning EGLImage nor the deferred failure may retire early.
        let outcome = renderer.capture_to_owned_image(
            &output,
            size,
            |r| CaptureTarget::bind(&r.context, size, None, || Some(image)),
            None,
            |r| {
                r.clear(Color {
                    r: 1.,
                    g: 0.,
                    b: 0.,
                    a: 1.,
                })
            },
            || true,
            move || notify.set(true),
            |_| false,
        );
        assert_eq!(outcome, CaptureWriteOutcome::Unproven);
        assert_eq!(weak_image.strong_count(), 1);
        assert!(!notified.get());
        assert!(renderer.frame_failed());
        assert!(renderer.capture_writes.has_unproven());
        renderer.cancel_frame();
        assert!(notified.get());
        assert_eq!(weak_image.strong_count(), 0);
        assert!(!renderer.capture_writes.has_unproven());
    }

    #[test]
    fn capture_revoked_during_paint_never_writes_client_image() {
        let context = EglContext::create_surfaceless(8).unwrap();
        if !context.supports("EGL_KHR_gl_texture_2D_image")
            || !context.supports_gl("GL_OES_EGL_image")
        {
            return;
        }
        let size = Size::new(8, 8);
        let target = Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&context, size).unwrap(),
        ));
        let mut renderer = EglRenderer::new(context.clone());
        let output = OutputRenderContext {
            output_id: "display".into(),
            logical_viewport: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        };
        renderer.set_output_context(output.clone());
        assert!(renderer.begin_frame(target));
        let white = vec![255u8; 8 * 8 * 4];
        let destination = renderer
            .uploader()
            .create(size, &white, 8 * 4, PixelFormat::Rgba8888)
            .unwrap();
        let image = Rc::new(EglImage::from_gl_texture(&context, &destination).unwrap());
        let allowed = Cell::new(true);
        let outcome = renderer.capture_to_owned_image(
            &output,
            size,
            |r| CaptureTarget::bind(&r.context, size, None, || Some(image)),
            None,
            |r| {
                r.clear(Color {
                    r: 1.,
                    g: 0.,
                    b: 0.,
                    a: 1.,
                });
                // Authorization is revoked only after private pixels exist.
                allowed.set(false);
            },
            || allowed.get(),
            || panic!("no client DMA write was submitted"),
            |_| panic!("no client DMA completion is required"),
        );
        assert_eq!(outcome, CaptureWriteOutcome::Revoked);
        assert!(!renderer.capture_writes.has_unproven());
        assert!(!renderer.frame_failed());
        {
            let _restore = ScopedGlState::new(context.clone()).unwrap();
            let framebuffer = GlFramebuffer::new(&context).unwrap();
            assert!(framebuffer.attach(destination.name()));
            let gl = context.gl().unwrap();
            let mut pixels = vec![0; white.len()];
            pack_alignment(gl, es3(&context));
            unsafe {
                gl.read_pixels(
                    0,
                    0,
                    size.width,
                    size.height,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(&mut pixels)),
                );
                assert_eq!(gl.get_error(), glow::NO_ERROR);
            }
            assert_eq!(pixels, white);
        }
        renderer.cancel_frame();
    }

    /// Source CaptureDmaBuf native hardware cases. Deliberately opt in; the
    /// software EGLImage test above does not stand in for a physical GBM BO.
    #[test]
    #[ignore = "requires CUTEFISH_TEST_DRM_DEVICE and native GBM capture support"]
    fn capture_dmabuf_gbm_source_cases() {
        use crate::backend::drm::gbm_surface::{DrmGbmSurface, GbmSurfaceOptions};
        use crate::render::{
            color_description::{ColorPrimaries, ColorTransfer},
            egl_render_target::EglGbmTarget,
        };
        use smithay::reexports::gbm::{self, BufferObjectFlags as Flags};
        let path = std::env::var_os("CUTEFISH_TEST_DRM_DEVICE").expect("accessible DRM node");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let device = Rc::new(gbm::Device::new(file).unwrap());
        let context =
            EglContext::create_gbm(device.clone(), Fourcc::Xrgb8888 as u32, true).unwrap();
        let mut renderer = EglRenderer::new(context.clone());
        if renderer.capture_dma_buf_formats().is_empty() {
            eprintln!("GPU does not support capture DMA-BUF");
            return;
        }
        assert_ne!(renderer.capture_dma_buf_device(), 0);
        let mods = renderer.capture_dma_buf_formats()[&(Fourcc::Argb8888 as u32)].clone();
        let size = Size::new(64, 48);
        let surface = Rc::new(
            DrmGbmSurface::new(
                &device,
                size,
                Fourcc::Xrgb8888 as u32,
                &[],
                GbmSurfaceOptions::default(),
            )
            .unwrap(),
        );
        let target = Rc::new(RefCell::new(
            EglGbmTarget::create(&context, surface).unwrap(),
        ));
        let output = OutputRenderContext {
            output_id: "test".into(),
            logical_viewport: Rect::from(size),
            native_target_size: size,
            native_content_rect: Rect::from(size),
            ..Default::default()
        };
        let attrs_of = |bo: &gbm::BufferObject<()>| {
            DmaBufAttributes::new(
                size,
                Fourcc::Argb8888 as u32,
                u64::from(bo.modifier()),
                false,
                vec![DmaBufPlane {
                    fd: bo.fd().unwrap(),
                    offset: 0,
                    stride: bo.stride(),
                }],
            )
        };
        let bo = device
            .create_buffer_object::<()>(64, 48, Fourcc::Argb8888, Flags::RENDERING | Flags::LINEAR)
            .unwrap();
        let attrs = attrs_of(&bo);
        let red = Color {
            r: 1.,
            g: 0.,
            b: 0.,
            a: 1.,
        };
        let blue = Color {
            r: 0.,
            g: 0.,
            b: 1.,
            a: 1.,
        };
        renderer.set_output_context(output.clone());
        assert!(renderer.begin_frame(target.clone()));
        let check = |renderer: &EglRenderer,
                     attrs: &DmaBufAttributes,
                     coords: &[(i32, i32, [u8; 4], u8)]| {
            assert!(context.finish());
            let _state = ScopedGlState::new(context.clone()).unwrap();
            // Fresh consumer import, not a CPU map (stale on virgl).
            let image = renderer.importer.create_image(attrs).unwrap();
            let tex = image.bind_2d(&context, size, false).unwrap();
            let fbo = GlFramebuffer::new(&context).unwrap();
            assert!(fbo.attach(tex.name()));
            let gl = context.gl().unwrap();
            pack_alignment(gl, es3(&context));
            for &(x, row, expected, tolerance) in coords {
                let mut rgba = [0; 4];
                unsafe {
                    gl.read_pixels(
                        x,
                        row,
                        1,
                        1,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelPackData::Slice(Some(&mut rgba)),
                    );
                    assert_eq!(gl.get_error(), glow::NO_ERROR);
                }
                assert!(
                    rgba.iter()
                        .zip(expected)
                        .all(|(a, b)| a.abs_diff(b) <= tolerance),
                    "{rgba:?} != {expected:?}"
                );
            }
        };
        assert!(renderer.capture_to_dma_buf(&output, size, &attrs, |r| {
            r.clear(blue);
            r.fill_rect(Rect::new(0, 0, 8, 8), red);
            r.fill_rect(
                Rect::new(56, 40, 8, 8),
                Color {
                    r: 0.,
                    g: 1.,
                    b: 0.,
                    a: 1.,
                },
            );
        }));
        check(
            &renderer,
            &attrs,
            &[
                (2, 2, [255, 0, 0, 255], 0),
                (61, 45, [0, 255, 0, 255], 0),
                (32, 24, [0, 0, 255, 255], 0),
            ],
        );
        // Exercise the real client import and capture-write lease twice on
        // the same GBM buffer, then verify it with a fresh consumer import.
        let client: Rc<dyn SurfaceBuffer> = Rc::new(
            crate::compositor::dmabuf_buffer::DmaBufBuffer::create(
                Some(&mut renderer),
                attrs_of(&bo),
            )
            .unwrap(),
        );
        for clear in [blue, TRANSPARENT] {
            assert_eq!(
                renderer.capture_to_buffer(
                    &output,
                    size,
                    &client,
                    |r| {
                        r.clear(clear);
                        r.fill_rect(Rect::new(0, 0, 8, 8), red);
                        r.fill_rect(
                            Rect::new(56, 40, 8, 8),
                            Color {
                                r: 0.,
                                g: 1.,
                                b: 0.,
                                a: 0.5,
                            },
                        );
                    },
                    || true,
                    || panic!("GBM completion was not established")
                ),
                CaptureWriteOutcome::Complete
            );
        }
        check(
            &renderer,
            &attrs,
            &[
                (2, 2, [255, 0, 0, 255], 0),
                (32, 24, [0, 0, 0, 0], 0),
                (61, 45, [0, 128, 0, 128], 1),
            ],
        );
        if mods.contains(&u64::from(Modifier::Linear)) {
            let explicit = device
                .create_buffer_object_with_modifiers2::<()>(
                    64,
                    48,
                    Fourcc::Argb8888,
                    std::iter::once(Modifier::Linear),
                    Flags::RENDERING,
                )
                .unwrap();
            assert_eq!(explicit.modifier(), Modifier::Linear);
            let attrs = attrs_of(&explicit);
            assert!(renderer.capture_to_dma_buf(&output, size, &attrs, |r| {
                r.clear(blue);
                r.fill_rect(Rect::new(0, 0, 8, 8), red);
            }));
            check(
                &renderer,
                &attrs,
                &[(2, 2, [255, 0, 0, 255], 0), (32, 24, [0, 0, 255, 255], 0)],
            );
        }
        if renderer.supports_managed_sdr_capture() {
            let mut managed = output.clone();
            managed.has_hdr_content = true;
            let patch = renderer
                .uploader()
                .create(
                    Size::new(1, 1),
                    &[76, 76, 76, 255],
                    4,
                    PixelFormat::Rgba8888,
                )
                .unwrap();
            assert!(renderer.capture_to_dma_buf(&managed, size, &attrs, |r| {
                r.state_mut()
                    .set_source_color_description(ColorDescription {
                        primaries: ColorPrimaries::Bt2020,
                        transfer: ColorTransfer::Pq,
                        ..Default::default()
                    });
                r.draw_texture(patch.as_ref(), Rect::from(size), 1.);
                r.state_mut()
                    .set_source_color_description(ColorDescription::default());
            }));
            check(&renderer, &attrs, &[(10, 10, [88, 88, 88, 255], 4)]);
        }
        renderer.cancel_frame();
    }
}
