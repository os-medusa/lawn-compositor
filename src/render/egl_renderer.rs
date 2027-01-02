//! Original native EGL renderer frame state and SDR scene drawing. Programs
//! and pixel ownership use the separately ported native glow/EGL modules.
#![allow(unsafe_code)]
use super::{
    backdrop_filter::{BackdropFilter, BackdropHolding, BackdropMemoryStats},
    color_description::OutputColorMode,
    color_transform::ColorTransform,
    damage::{logical_repaint, physical_damage},
    dmabuf::{DmaBufAttributes, DmaBufDevice, DmaBufFormats},
    drop_shadow::DropShadow,
    egl_context::EglContext,
    egl_dmabuf_importer::EglDmaBufImporter,
    egl_fence::EglFence,
    egl_render_target::{EglGbmTarget, EglRenderTarget, EglSwapState},
    gl_hdr_color::{ManagedColor, has_ten_bit_framebuffer},
    gl_program::{GlProgram, ProgramError, clipped_fragment},
    gl_render_pass::GlRenderPass,
    gl_texture::GlTextureUploader,
    gpu_timer::{GpuMark, GpuProfileStart, GpuTimer},
    output_render_context::OutputRenderContext,
    renderer::{RenderState, TextureUploader},
    rounded_shape::RoundedShape,
    shaders,
    texture::{PixelFormat, Texture},
};
use crate::backend::drm::{
    composited_buffer::{CompositedBuffer, CompositedTransferState},
    drm_framebuffer::DrmFramebufferImporter,
};
use glow::HasContext;
use lawn_toolkit::base::{
    geometry::{PointF, Rect, Size},
    region::Region,
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::BTreeMap,
    os::fd::AsFd,
    rc::{Rc, Weak},
};

/// Only the source target operations needed during drawing. The concrete
/// owner performs swap afterward, preserving the native GBM swap token.
pub trait SceneRenderTarget {
    fn size(&self) -> Size;
    fn make_current_for_probe(&self, context: &EglContext) -> bool;
    fn begin_frame(&mut self, context: &EglContext) -> bool;
    fn damage_prepared(&self) -> bool;
    fn prepare_damage(
        &mut self,
        damage: &Region,
        samples: &[Rect],
        context: &OutputRenderContext,
    ) -> Rect;
    /// Legacy/custom targets may retain their single-scissor contract.
    fn prepare_damage_region(
        &mut self,
        damage: &Region,
        samples: &[Rect],
        context: &OutputRenderContext,
        _: bool,
    ) -> Region {
        Region::from(self.prepare_damage(damage, samples, context))
    }
    fn invalidate(&mut self);
}
impl SceneRenderTarget for EglRenderTarget {
    fn make_current_for_probe(&self, context: &EglContext) -> bool {
        context.make_current(Some(self.surface())).is_ok()
    }
    fn size(&self) -> Size {
        self.size()
    }
    fn begin_frame(&mut self, context: &EglContext) -> bool {
        self.begin_frame(context).is_ok()
    }
    fn damage_prepared(&self) -> bool {
        self.damage_prepared()
    }
    fn prepare_damage(
        &mut self,
        damage: &Region,
        samples: &[Rect],
        context: &OutputRenderContext,
    ) -> Rect {
        self.prepare_damage(damage, samples, context)
    }
    fn prepare_damage_region(
        &mut self,
        damage: &Region,
        samples: &[Rect],
        context: &OutputRenderContext,
        allow_sparse: bool,
    ) -> Region {
        self.prepare_damage_region(damage, samples, context, allow_sparse)
    }
    fn invalidate(&mut self) {
        self.invalidate();
    }
}
impl<D: AsFd + 'static> SceneRenderTarget for EglGbmTarget<D> {
    fn make_current_for_probe(&self, context: &EglContext) -> bool {
        self.make_current_for_probe(context)
    }
    fn size(&self) -> Size {
        self.size()
    }
    fn begin_frame(&mut self, context: &EglContext) -> bool {
        self.begin_frame(context).is_ok()
    }
    fn damage_prepared(&self) -> bool {
        self.damage_prepared()
    }
    fn prepare_damage(
        &mut self,
        damage: &Region,
        samples: &[Rect],
        context: &OutputRenderContext,
    ) -> Rect {
        self.prepare_damage(damage, samples, context)
    }
    fn prepare_damage_region(
        &mut self,
        damage: &Region,
        samples: &[Rect],
        context: &OutputRenderContext,
        allow_sparse: bool,
    ) -> Region {
        self.prepare_damage_region(damage, samples, context, allow_sparse)
    }
    fn invalidate(&mut self) {
        self.invalidate();
    }
}

pub(super) struct Programs {
    pub color: GlProgram,
    pub texture: GlProgram,
    pub cross_fade: GlProgram,
    pub external: Option<GlProgram>,
}
impl Programs {
    fn create(context: &Rc<EglContext>) -> Result<Self, ProgramError> {
        let clipped = |vertex, body, extensions| {
            GlProgram::create(
                context.clone(),
                vertex,
                &clipped_fragment(context, body, extensions),
            )
        };
        let color = clipped(
            shaders::COLOR_VERTEX_SHADER,
            shaders::COLOR_FRAGMENT_SHADER,
            "",
        )?;
        let texture = clipped(
            shaders::TEXTURE_VERTEX_SHADER,
            shaders::TEXTURE_FRAGMENT_SHADER,
            "",
        )?;
        let cross_fade = clipped(
            shaders::TEXTURE_VERTEX_SHADER,
            shaders::CROSSFADE_FRAGMENT_SHADER,
            "",
        )?;
        let external = clipped(
            shaders::TEXTURE_VERTEX_SHADER,
            shaders::EXTERNAL_FRAGMENT_SHADER,
            shaders::EXTERNAL_EXTENSION,
        )
        .ok();
        // Source sampler uniforms always read texture unit 0, crossfade 0/1.
        let gl = context.gl().ok_or(ProgramError::Context)?;
        unsafe {
            for program in std::iter::once(&texture).chain(external.iter()) {
                gl.use_program(program.name());
                gl.uniform_1_i32(program.uniform("uTexture").as_ref(), 0);
            }
            gl.use_program(cross_fade.name());
            gl.uniform_1_i32(cross_fade.uniform("uFromTexture").as_ref(), 0);
            gl.uniform_1_i32(cross_fade.uniform("uToTexture").as_ref(), 1);
        }
        Ok(Self {
            color,
            texture,
            cross_fade,
            external,
        })
    }
}

pub(super) struct DrawBuffers {
    context: Rc<EglContext>,
    pub vertex: glow::Buffer,
    pub indices: glow::Buffer,
    pub scratch: RefCell<Vec<u8>>,
}
impl DrawBuffers {
    fn new(context: &Rc<EglContext>) -> Option<Self> {
        let gl = context.gl()?;
        let vertex = unsafe { gl.create_buffer().ok()? };
        let indices = match unsafe { gl.create_buffer() } {
            Ok(buffer) => buffer,
            Err(_) => {
                unsafe {
                    gl.delete_buffer(vertex);
                }
                return None;
            }
        };
        Some(Self {
            context: context.clone(),
            vertex,
            indices,
            scratch: RefCell::default(),
        })
    }
}
impl Drop for DrawBuffers {
    fn drop(&mut self) {
        if let Ok(_scope) = self.context.scoped_current() {
            if let Some(gl) = self.context.gl() {
                unsafe {
                    gl.delete_buffer(self.vertex);
                    gl.delete_buffer(self.indices);
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ClipState {
    pub count: i32,
    pub viewport: [i32; 4],
    pub transform: i32,
    pub bounds: [f32; 64],
    pub radii: [f32; 32],
    pub outline: [f32; 4],
    pub outline_radii: [f32; 2],
    pub outline_width: f32,
    pub continuous: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct TextureUniformState {
    pub alpha: f32,
    pub swizzle: f32,
    pub has_alpha: f32,
}

pub struct EglRenderer {
    pub(super) context: Rc<EglContext>,
    pub(super) state: RenderState,
    pub(super) pass: GlRenderPass,
    pub(super) current: Option<Rc<RefCell<dyn SceneRenderTarget>>>,
    last_target: Option<Weak<RefCell<dyn SceneRenderTarget>>>,
    pub(super) programs: Option<Programs>,
    pub(super) drop_shadow: Option<Rc<DropShadow>>,
    pub(super) backdrop: Option<Rc<RefCell<BackdropFilter>>>,
    backdrop_scratch_cache_cap: u64,
    pub(super) buffers: Option<DrawBuffers>,
    pub(super) frame_failed: bool,
    pub(super) managed: ManagedColor,
    frame_framebuffer: Option<glow::Framebuffer>,
    managed_frame: bool,
    managed_tint: ColorTransform,
    pub(super) repaint: Option<Rect>,
    sparse_scissors: Vec<[i32; 4]>,
    pub(super) outline_shape: RoundedShape,
    pub(super) outline_width: f64,
    pub(super) clip_uniforms: RefCell<BTreeMap<glow::Program, ClipState>>,
    pub(super) texture_uniforms: RefCell<BTreeMap<glow::Program, TextureUniformState>>,
    pub(super) uploader: GlTextureUploader,
    pub(super) fences: EglFence,
    timer: GpuTimer,
    pub(super) gpu_reads:
        super::gpu_reads::GpuReads<crate::compositor::dmabuf_buffer::PreparedSample>,
    pub(super) capture_writes: super::gpu_reads::GpuReads<super::gl_render_pass::CaptureWrite>,
    pub(super) importer: EglDmaBufImporter,
    pub(super) capture_formats: OnceCell<(DmaBufFormats, libc::dev_t)>,
    pub(super) swap_state: EglSwapState,
    pub(super) grid_indices: Vec<u16>,
    pub(super) grid_dimensions: (i32, i32),
    frames_ended: Cell<u64>,
}
impl EglRenderer {
    pub fn new(context: Rc<EglContext>) -> Self {
        Self {
            uploader: GlTextureUploader::new(context.clone()),
            fences: EglFence::new(context.clone()),
            timer: GpuTimer::new(context.clone()),
            gpu_reads: Default::default(),
            capture_writes: Default::default(),
            importer: EglDmaBufImporter::new(context.clone()),
            capture_formats: OnceCell::new(),
            context,
            state: RenderState::default(),
            current: None,
            last_target: None,
            programs: None,
            drop_shadow: None,
            backdrop: None,
            backdrop_scratch_cache_cap: 0,
            buffers: None,
            pass: GlRenderPass::default(),
            frame_failed: false,
            managed: ManagedColor::default(),
            frame_framebuffer: None,
            managed_frame: false,
            managed_tint: ColorTransform::default(),
            repaint: None,
            sparse_scissors: Vec::new(),
            outline_shape: RoundedShape::default(),
            outline_width: 0.,
            clip_uniforms: RefCell::default(),
            texture_uniforms: RefCell::default(),
            swap_state: EglSwapState::default(),
            grid_indices: Vec::new(),
            grid_dimensions: (0, 0),
            frames_ended: Cell::new(0),
        }
    }
    pub fn context(&self) -> &Rc<EglContext> {
        &self.context
    }
    pub fn uploader(&mut self) -> &mut GlTextureUploader {
        &mut self.uploader
    }
    pub fn marks_drawn(&self) -> bool {
        self.timer.available()
    }
    pub fn profile_draw_start(&self, generation: u64) -> GpuProfileStart {
        if self.current.is_some() {
            self.timer.profile_start(generation)
        } else {
            GpuProfileStart::default()
        }
    }
    pub fn mark_drawn(&self) -> GpuMark {
        if self.current.is_some() {
            self.timer.mark()
        } else {
            GpuMark::default()
        }
    }
    pub fn drawn_at(&self, mark: &GpuMark) -> Option<super::output_scheduler::Time> {
        self.timer.reached(mark)
    }
    pub fn create_release_fence(&self) -> super::sync_fence::SyncFence {
        self.fences.release(self.current.is_some())
    }
    pub(super) fn finish_gpu_reads(context: &EglContext) -> bool {
        // Only the same issuing context with checked completion/reset status
        // may retire renderer-owned native resources.
        context.finish()
    }
    pub(super) fn recover_gpu_reads(&mut self) -> bool {
        let mut proof = None;
        let context = &self.context;
        let mut finish = || *proof.get_or_insert_with(|| Self::finish_gpu_reads(context));
        self.gpu_reads.recover(&mut finish) && self.capture_writes.recover(finish)
    }
    pub(super) fn seal_gpu_reads(&mut self) {
        let active = (
            self.gpu_reads.needs_seal(),
            self.capture_writes.needs_seal(),
        );
        if active != (false, false) {
            let fence = self.fences.release(self.in_frame());
            let ev = crate::core::main_loop::main_loop()
                .or_else(lawn_toolkit::base::event_loop::EventLoop::current);
            match active {
                (true, true) => {
                    self.gpu_reads.seal(fence.duplicate(), ev.clone());
                    self.capture_writes.seal(fence, ev);
                }
                (true, false) => self.gpu_reads.seal(fence, ev),
                (false, true) => self.capture_writes.seal(fence, ev),
                (false, false) => unreachable!("no unsealed GPU access"),
            }
        }
        if !self.recover_gpu_reads() {
            self.frame_failed = true;
        }
    }
    pub fn frame_failed(&self) -> bool {
        self.frame_failed
    }
    pub fn frames_ended(&self) -> u64 {
        self.frames_ended.get()
    }
    pub fn in_frame(&self) -> bool {
        self.current.is_some()
    }
    pub fn begin_frame<T: SceneRenderTarget + 'static>(&mut self, target: Rc<RefCell<T>>) -> bool {
        self.begin_frame_erased(target)
    }
    pub(super) fn ensure_programs(&mut self) -> bool {
        if self.programs.is_some() {
            return true;
        }
        let Ok(programs) = Programs::create(&self.context) else {
            return false;
        };
        let Some(buffers) = DrawBuffers::new(&self.context) else {
            return false;
        };
        self.backdrop = BackdropFilter::initialize(&self.context, None).map(|mut filter| {
            filter.set_drawing(self.current.is_some());
            filter.set_scratch_cache_cap(self.backdrop_scratch_cache_cap);
            Rc::new(RefCell::new(filter))
        });
        self.drop_shadow = DropShadow::initialize(&self.context).map(Rc::new);
        self.programs = Some(programs);
        self.buffers = Some(buffers);
        self.clip_uniforms.get_mut().clear();
        self.texture_uniforms.get_mut().clear();
        true
    }
    pub(super) fn initialize_managed_color(&mut self) -> bool {
        if !self.ensure_programs() {
            return false;
        }
        let external = self.programs.as_ref().is_some_and(|p| p.external.is_some());
        self.managed.initialize(&self.context, external)
    }
    pub fn supports_managed_color(&mut self) -> bool {
        if !self.context.is_current() {
            if let Some(target) = self.last_target.as_ref().and_then(Weak::upgrade) {
                if !target.borrow().make_current_for_probe(&self.context) {
                    return false;
                }
                return self.initialize_managed_color();
            }
        }
        let context = self.context.clone();
        let Ok(_scope) = context.scoped_current() else {
            return false;
        };
        self.initialize_managed_color()
    }
    pub fn supports_ten_bit_target_format(&self, format: u32) -> bool {
        self.context.supports_ten_bit_target_format(format)
    }
    fn make_context_current(&self) -> bool {
        if let Some(target) = self.current.as_ref() {
            return self.context.is_current()
                || target.borrow().make_current_for_probe(&self.context);
        }
        if let Some(target) = self.last_target.as_ref().and_then(Weak::upgrade) {
            return target.borrow().make_current_for_probe(&self.context);
        }
        self.context.make_current(None).is_ok()
    }
    /// Original releaseTarget: stop retaining the last window surface and
    /// switch to surfaceless before its GBM owner is destroyed.
    pub fn release_target<T: SceneRenderTarget + 'static>(
        &mut self,
        target: &Rc<RefCell<T>>,
    ) -> bool {
        let erased: Rc<RefCell<dyn SceneRenderTarget>> = target.clone();
        let Some(last) = self.last_target.as_ref().and_then(Weak::upgrade) else {
            return true;
        };
        if !Rc::ptr_eq(&last, &erased) {
            return true;
        }
        if !target.borrow().make_current_for_probe(&self.context) {
            return false;
        }
        if let Some(backdrop) = &self.backdrop {
            backdrop.borrow_mut().reset_textures();
        }
        self.state.clear_texture_cache();
        self.cancel_frame();
        self.last_target = None;
        self.context.make_current(None).is_ok()
    }
    /// Deadline for a host without the native MainLoop; normally the
    /// BackdropFilter owns the existing Toolkit single-shot timer.
    pub fn backdrop_release_deadline(&self) -> Option<std::time::Instant> {
        self.backdrop.as_ref()?.borrow().release_deadline()
    }
    pub fn set_backdrop_scratch_cache_cap(&mut self, bytes: u64) {
        self.backdrop_scratch_cache_cap = bytes;
        if let Some(backdrop) = &self.backdrop {
            backdrop.borrow_mut().set_scratch_cache_cap(bytes);
        }
    }
    pub fn backdrop_memory_stats(&self) -> BackdropMemoryStats {
        self.backdrop.as_ref().map_or(
            BackdropMemoryStats {
                scratch_cap_bytes: self.backdrop_scratch_cache_cap,
                ..Default::default()
            },
            |backdrop| backdrop.borrow().memory_stats(),
        )
    }
    pub fn backdrop_holding(&self) -> BackdropHolding {
        self.backdrop
            .as_ref()
            .map_or_else(BackdropHolding::default, |b| b.borrow().holding())
    }
    pub fn service_backdrop_release(&mut self, now: std::time::Instant) {
        if let Some(backdrop) = &self.backdrop {
            backdrop.borrow_mut().service_release(now);
        }
    }
    #[doc(hidden)]
    pub fn set_backdrop_release_delay_for_tests(&mut self, delay: std::time::Duration) {
        if let Some(backdrop) = &self.backdrop {
            backdrop.borrow_mut().set_release_delay(delay);
        }
    }
    pub fn working_texture(&self) -> Option<glow::Texture> {
        self.managed.texture()
    }
    fn restore_framebuffer(&mut self) {
        if self.managed_frame {
            if let Some(gl) = self.context.gl() {
                unsafe {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, self.frame_framebuffer);
                }
            }
            self.managed_frame = false;
        }
    }
    fn begin_frame_erased(&mut self, target: Rc<RefCell<dyn SceneRenderTarget>>) -> bool {
        self.restore_framebuffer();
        let size = {
            let Ok(mut guard) = target.try_borrow_mut() else {
                return false;
            };
            if !guard.begin_frame(&self.context) {
                return false;
            }
            guard.size()
        };
        self.last_target = Some(Rc::downgrade(&target));
        self.current = Some(target);
        if !self.recover_gpu_reads() {
            self.cancel_frame();
            return false;
        }
        if let Some(backdrop) = &self.backdrop {
            backdrop.borrow_mut().set_drawing(true);
        }
        self.frame_failed = false;
        self.state.auth_ui_painted = false;
        self.managed_tint = ColorTransform::default();
        if !self.ensure_programs() {
            self.cancel_frame();
            return false;
        }
        let Some(gl) = self.context.gl() else {
            self.cancel_frame();
            return false;
        };
        self.frame_framebuffer = unsafe { gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING) };
        let output = self.state.output_context().clone();
        if output.color_mode == OutputColorMode::HdrPq
            && (!output.peak_luminance.is_finite()
                || !output.reference_white.is_finite()
                || output.peak_luminance < 1.
                || output.peak_luminance > 10000.
                || output.reference_white < 1.
                || output.reference_white > output.peak_luminance
                || !has_ten_bit_framebuffer(gl))
        {
            self.frame_failed = true;
            self.cancel_frame();
            return false;
        }
        if self.state.color_managed() {
            if !self.initialize_managed_color() || !self.managed.ensure_working(&self.context, size)
            {
                self.frame_failed = true;
                self.cancel_frame();
                return false;
            }
            let gl = self.context.gl().unwrap();
            if !self.managed.bind_working(gl) {
                self.cancel_frame();
                return false;
            }
            unsafe {
                gl.disable(glow::SCISSOR_TEST);
                gl.clear_color(0., 0., 0., 1.);
                gl.clear(glow::COLOR_BUFFER_BIT);
            }
            self.managed_frame = true;
        }
        let ctx = self.state.output_context();
        let content = if ctx.native_content_rect.is_empty() {
            Rect::from(size)
        } else {
            ctx.native_content_rect
        };
        let p = ctx.logical_viewport.top_left();
        self.pass
            .set_geometry(content.size(), PointF::new(p.x as f64, p.y as f64));
        let Some(gl) = self.context.gl() else {
            self.cancel_frame();
            return false;
        };
        unsafe {
            gl.viewport(
                content.x(),
                size.height - content.y() - content.height(),
                content.width(),
                content.height(),
            );
            gl.disable(glow::DEPTH_TEST);
            gl.disable(glow::SCISSOR_TEST);
        }
        self.repaint = None;
        self.sparse_scissors.clear();
        self.state.paint_clip = None;
        true
    }
    pub fn apply_repaint(&mut self, repaint: Rect) {
        self.sparse_scissors.clear();
        let Some(target) = &self.current else {
            return;
        };
        let size = target.borrow().size();
        self.repaint = Some(repaint);
        self.state.paint_clip = logical_repaint(repaint, self.state.output_context(), size);
        if let Some(gl) = self.context.gl() {
            unsafe {
                gl.enable(glow::SCISSOR_TEST);
                gl.scissor(
                    repaint.x(),
                    size.height - repaint.y() - repaint.height(),
                    repaint.width(),
                    repaint.height(),
                );
            }
        }
    }
    fn apply_repaint_region(&mut self, repaint: &Region) {
        self.apply_repaint(repaint.bounding_rect());
        if repaint.rects().len() <= 1 {
            return;
        }
        let Some(target) = &self.current else { return };
        let size = target.borrow().size();
        self.sparse_scissors = repaint
            .rects()
            .iter()
            .map(|rect| {
                [
                    rect.x(),
                    size.height - rect.y() - rect.height(),
                    rect.width(),
                    rect.height(),
                ]
            })
            .collect();
    }
    pub(super) fn sparse_output_repaint(&self) -> bool {
        !self.sparse_scissors.is_empty() && !self.state.capturing
    }
    /// Refine the common logical paint-clip query with the actual, disjoint
    /// output repair scissors. A body wholly in a gap cannot write a pixel;
    /// don't issue its draw/sample merely because the bounding clip hits it.
    /// Nested passes, captures and unproved geometry retain the old answer.
    pub(super) fn sparse_output_intersects(&self, logical: Rect) -> bool {
        if !self.sparse_output_repaint()
            || !self.pass.is_output_pass()
            || self.state.paint_clip.is_none()
            || self.state.color_managed()
        {
            return true;
        }
        let context = self.state.output_context();
        if context.logical_viewport.is_empty()
            || context.transform > 3
            || !context.scale.is_finite()
            || context.scale <= 0.
            || self.state.raster_scale() != context.scale
        {
            return true;
        }
        let Some(size) = self
            .current
            .as_ref()
            .and_then(|target| target.try_borrow().ok().map(|target| target.size()))
        else {
            return true;
        };
        let target = Rect::from(size);
        let content = if context.native_content_rect.is_empty() {
            target
        } else {
            context.native_content_rect
        };
        let origin = context.logical_viewport.top_left();
        if size.is_empty()
            || (!context.native_target_size.is_empty() && context.native_target_size != size)
            || !target.contains_rect(content)
            || self.pass.viewport() != content.size()
            || self.pass.offset() != PointF::new(f64::from(origin.x), f64::from(origin.y))
        {
            return true;
        }
        // Use the same enclosing transformed physical bounds as damage repair,
        // including native fractional-density rounding overhang. GL scissors
        // store bottom-left coordinates; physical_damage uses top-left.
        let physical = physical_damage(&Region::from(logical), context, size);
        self.sparse_scissors.iter().any(|&[x, y, width, height]| {
            let Some(top) = size
                .height
                .checked_sub(y)
                .and_then(|v| v.checked_sub(height))
            else {
                return true;
            };
            let scissor = Rect::new(x, top, width, height);
            !target.contains_rect(scissor) || scissor.intersects(physical)
        })
    }

    /// One scene traversal, one VBO upload per draw. Issue each primitive
    /// into non-overlapping physical scissor boxes instead of repainting
    /// the bounding gap or replaying stateful scene node behaviors.
    pub(super) fn with_output_scissors(&self, gl: &glow::Context, mut draw: impl FnMut()) {
        if !self.sparse_output_repaint() || !self.pass.is_output_pass() {
            draw();
            return;
        }
        // Only audited top-level ordinary paint calls are admitted. Save
        // the actual GL clip too, so a constrained primitive never expands
        // its write region beyond either clip.
        let mut saved = [0; 4];
        let enabled = unsafe {
            gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut saved);
            gl.is_enabled(glow::SCISSOR_TEST)
        };
        let clip = Rect::new(saved[0], saved[1], saved[2], saved[3]);
        unsafe {
            gl.enable(glow::SCISSOR_TEST);
        }
        for &[x, y, w, h] in &self.sparse_scissors {
            let mut rect = Rect::new(x, y, w, h);
            if enabled {
                rect = rect.intersected(clip);
            }
            if rect.is_empty() {
                continue;
            }
            unsafe {
                gl.scissor(rect.x(), rect.y(), rect.width(), rect.height());
            }
            draw();
        }
        unsafe {
            gl.scissor(saved[0], saved[1], saved[2], saved[3]);
            if !enabled {
                gl.disable(glow::SCISSOR_TEST);
            }
        }
    }
    pub fn invalidate_frame(&mut self) {
        if let Some(target) = &self.current {
            target.borrow_mut().invalidate();
        }
    }
    pub(super) fn same_target<T: SceneRenderTarget + 'static>(
        &self,
        target: &Rc<RefCell<T>>,
    ) -> bool {
        let erased: Rc<RefCell<dyn SceneRenderTarget>> = target.clone();
        self.current
            .as_ref()
            .is_some_and(|current| Rc::ptr_eq(current, &erased))
    }
    fn resolve_managed_frame(&mut self) -> bool {
        if !self.managed_frame {
            return true;
        }
        let Some(size) = self.current.as_ref().map(|target| target.borrow().size()) else {
            return false;
        };
        self.restore_framebuffer();
        let Some(texture) = self.managed.texture() else {
            return false;
        };
        self.resolve_working_color(
            texture,
            size,
            self.state.output_context(),
            self.managed_tint,
            self.repaint,
        )
    }
    /// Source copyOutputFrame: capture may copy the already drawn SDR
    /// framebuffer instead of repainting the scene. Exact size/active
    /// capture only; both buffers are bottom-up.
    pub fn copy_output_frame(&self, size: Size) -> bool {
        if !self.state.capturing
            || self.managed_frame
            || !self.context.info().version.starts_with("OpenGL ES 3")
            || !self
                .current
                .as_ref()
                .is_some_and(|target| target.borrow().size() == size)
        {
            return false;
        }
        let Some(gl) = self.context.gl() else {
            return false;
        };
        unsafe {
            let destination = gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING);
            if destination == self.frame_framebuffer {
                return false;
            }
            let scissored = gl.is_enabled(glow::SCISSOR_TEST);
            gl.disable(glow::SCISSOR_TEST);
            gl.bind_framebuffer(glow::READ_FRAMEBUFFER, self.frame_framebuffer);
            gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, destination);
            gl.blit_framebuffer(
                0,
                0,
                size.width,
                size.height,
                0,
                0,
                size.width,
                size.height,
                glow::COLOR_BUFFER_BIT,
                glow::NEAREST,
            );
            gl.bind_framebuffer(glow::FRAMEBUFFER, destination);
            if scissored {
                gl.enable(glow::SCISSOR_TEST);
            }
            self.context.checked_gl_error() == glow::NO_ERROR
        }
    }
    pub fn tint_frame(&mut self, transform: ColorTransform) {
        if self.current.is_some() && self.managed_frame && !transform.is_identity() {
            self.managed_tint = transform;
        } else if self.current.is_some() && !transform.is_identity() {
            self.tint_sdr_frame(transform);
        }
    }
    fn end_cleanup(&mut self) {
        if let Some(gl) = self.context.gl() {
            unsafe {
                gl.disable(glow::SCISSOR_TEST);
            }
        }
        self.frames_ended.set(self.frames_ended.get() + 1);
        if let Some(backdrop) = &self.backdrop {
            backdrop.borrow_mut().frame_ended();
            BackdropFilter::schedule_release(backdrop);
        }
        self.repaint = None;
        self.sparse_scissors.clear();
        self.state.paint_clip = None;
        self.current = None;
    }
    pub fn end_frame(&mut self, target: &Rc<RefCell<EglRenderTarget>>) -> bool {
        if !self.same_target(target) {
            return false;
        }
        self.seal_gpu_reads();
        if self.frame_failed || !self.resolve_managed_frame() {
            self.cancel_frame();
            return false;
        }
        let ok = target
            .borrow_mut()
            .swap(&self.context, &mut self.swap_state);
        self.end_cleanup();
        ok
    }
    pub fn end_gbm_frame<D: AsFd + 'static>(
        &mut self,
        target: &Rc<RefCell<EglGbmTarget<D>>>,
        importer: &DrmFramebufferImporter,
        primary_plane: u32,
        transfer: &mut CompositedTransferState,
    ) -> Option<CompositedBuffer> {
        self.end_gbm_frame_with_swap(target, importer, primary_plane, transfer)
            .1
    }
    /// Preserve source endFrame success separately from framebuffer acquire.
    pub fn end_gbm_frame_with_swap<D: AsFd + 'static>(
        &mut self,
        target: &Rc<RefCell<EglGbmTarget<D>>>,
        importer: &DrmFramebufferImporter,
        primary_plane: u32,
        transfer: &mut CompositedTransferState,
    ) -> (bool, Option<CompositedBuffer>) {
        if !self.same_target(target) {
            return (false, None);
        }
        self.seal_gpu_reads();
        if self.frame_failed || !self.resolve_managed_frame() {
            self.cancel_frame();
            return (false, None);
        }
        let context = self.context.clone();
        let mut guard = target.borrow_mut();
        let swap = guard.swap(&context, &mut self.swap_state);
        self.end_cleanup();
        match swap {
            Some(swap) => (true, swap.acquire(importer, primary_plane, transfer)),
            None => (false, None),
        }
    }
    pub fn cancel_frame(&mut self) {
        self.seal_gpu_reads();
        self.restore_framebuffer();
        if let Some(gl) = self.context.gl() {
            unsafe {
                gl.disable(glow::SCISSOR_TEST);
            }
        }
        self.repaint = None;
        self.sparse_scissors.clear();
        self.state.paint_clip = None;
        if let Some(backdrop) = &self.backdrop {
            backdrop.borrow_mut().set_drawing(false);
        }
        if let Some(target) = self.current.take() {
            target.borrow_mut().invalidate();
        }
    }
    pub(super) fn set_context(&mut self, context: OutputRenderContext) {
        self.state.set_output_context(context);
        if let Some(current) = self.current.clone() {
            if !self.begin_frame_erased(current) {
                self.frame_failed = true;
            }
        }
    }
    pub(super) fn prepare_frame_damage(
        &mut self,
        damage: &Region,
        samples: &[Rect],
        allow_sparse: bool,
    ) {
        if self.state.capturing {
            return;
        }
        let Some(target) = &self.current else {
            return;
        };
        let repaint = {
            let mut guard = target.borrow_mut();
            if guard.damage_prepared() {
                return;
            }
            guard.prepare_damage_region(
                damage,
                samples,
                self.state.output_context(),
                allow_sparse && !self.state.color_managed() && samples.is_empty(),
            )
        };
        self.apply_repaint_region(&repaint);
    }
    pub(super) fn frame_repaints(&self, logical: Rect) -> bool {
        if self.state.capturing {
            return true;
        }
        match (&self.current, self.repaint) {
            (Some(target), Some(repaint)) => repaint.intersects(physical_damage(
                &Region::from(logical),
                self.state.output_context(),
                target.borrow().size(),
            )),
            _ => true,
        }
    }
}
impl Drop for EglRenderer {
    fn drop(&mut self) {
        self.cancel_frame();
        if self.gpu_reads.has_unproven() || self.capture_writes.has_unproven() {
            if let Ok(_current) = self.context.scoped_current() {
                if Self::finish_gpu_reads(&self.context) {
                    self.gpu_reads.drain_proven();
                    self.capture_writes.drain_proven();
                }
            }
        }
        self.state.clear_texture_cache();
        // Program/buffer RAII releases only in this renderer's actual context.
    }
}

// Existing SurfaceHierarchy upload contract: the pool already guards SIGBUS
// and owns its copy claim. No independent signal handler or second SHM state.
impl TextureUploader for EglRenderer {
    unsafe fn create_texture(
        &mut self,
        size: Size,
        pixels: *const u8,
        len: usize,
        stride: i32,
        format: PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        if !self.make_context_current() {
            return None;
        }
        // SAFETY: caller holds native SHM access guard and validated span.
        unsafe {
            self.uploader
                .create_native(size, pixels, len, stride, format)
        }
        .map(|texture| texture as Box<dyn Texture>)
    }
    unsafe fn update_texture(
        &mut self,
        texture: &dyn Texture,
        pixels: *const u8,
        len: usize,
        stride: i32,
        format: PixelFormat,
        damage: &Region,
    ) -> bool {
        if !self.make_context_current() {
            return false;
        }
        // SAFETY: same guarded synchronous access contract.
        unsafe {
            self.uploader
                .update_native(texture, pixels, len, stride, format, damage)
        }
    }
}

impl DmaBufDevice for EglRenderer {
    fn dma_buf_formats(&self) -> &DmaBufFormats {
        self.importer.formats()
    }
    fn dma_buf_main_device(&self) -> libc::dev_t {
        self.importer.main_device()
    }
    fn dma_buf_scanout_device(&self) -> libc::dev_t {
        self.importer.scanout_device()
    }
    fn import_dma_buf(&mut self, attributes: &DmaBufAttributes) -> Option<Box<dyn Texture>> {
        // Source renderer only imports when the actual external sampler
        // program is available. Buffer ownership remains in DmaBufBuffer.
        self.programs.as_ref()?.external.as_ref()?;
        if !self.make_context_current() {
            return None;
        }
        self.importer
            .import(attributes)
            .map(|texture| texture as Box<dyn Texture>)
    }
}
