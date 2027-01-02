//! Translate the existing Lawn scene paint contract to a Blik DisplayList.
//! No Vulkan commands, shaders, queues or memory pools live here.
//! Qualification of the initial SDR raster/SHM slice only. Unsupported
//! operations reject the entire recorded frame, not just a draw. Do not
//! install this as the native shell renderer before full scene parity.
#![allow(unsafe_code)]

use super::{
    blik_samples::{BlikImportedTexture, FrameSamples},
    color_description::ColorDescription,
    color_transform::ColorTransform,
    foreign_storage::ForeignStorageClaims,
    glass::{BackdropItem, GlassParams},
    output_render_context::OutputRenderContext,
    renderer::{Color, RenderState, Renderer, ShadowLobe, TextureUploader},
    rounded_shape::RoundedShape,
    sync_fence::{FenceStatus, SyncFence},
    texture::{PixelFormat, Texture, TextureMetadata},
    vulkan_image::GuardedPixels,
};
use blik_runtime::{
    Color as BlikColor, DisplayList, GpuTexture, Quad, Rect as BlikRect, SourceRect, SpriteKind,
    TextureFactory, TextureSprite,
};
use lawn_toolkit::{
    base::{
        geometry::{PointF, Rect, RectF, Size},
        region::Region,
        transform::AffineTransform,
    },
    ui::{bitmap::Bitmap, path::Path},
};
use std::{io, rc::Rc, sync::Arc};

// Bound retained primitive/texture owners just like the existing Vulkan
// recorder. Blik independently checks its own generated GPU workloads.
const MAX_RECORDED_DRAWS: usize = 16_384;

struct BlikTexture {
    gpu: GpuTexture,
    size: Size,
    format: PixelFormat,
    metadata: TextureMetadata,
}
impl Texture for BlikTexture {
    fn metadata(&self) -> &TextureMetadata {
        &self.metadata
    }
    fn size(&self) -> Size {
        self.size
    }
    fn format(&self) -> PixelFormat {
        self.format
    }
}

/// Persistent scene-to-display-list recorder and exact-device SHM uploader.
/// The same renderer identity is retained between recordings for scene caches.
pub struct BlikSceneRecorder {
    factory: TextureFactory,
    state: RenderState,
    context: Option<OutputRenderContext>,
    list: Option<DisplayList>,
    failure: Option<&'static str>,
    foreign_claims: Option<Rc<ForeignStorageClaims>>,
    samples: FrameSamples,
    native_ordinary: bool,
    paint_started: bool,
    pending_acquires: Vec<SyncFence>,
    retryable_failure: bool,
}

/// A complete scene recording and its exact moved input owners. Dropping
/// it before submission rolls back unsubmitted sample preparations.
pub struct BlikRecordedFrame {
    pub(super) list: DisplayList,
    pub(super) samples: FrameSamples,
    device: Arc<blik_runtime::context::Device>,
    context: OutputRenderContext,
}
impl BlikRecordedFrame {
    pub(crate) fn revalidate_samples(&mut self) -> io::Result<()> {
        self.samples.revalidate()
    }
    pub(crate) fn take_pending_samples(&mut self) -> Vec<SyncFence> {
        self.samples.take_pending()
    }

    pub(crate) fn validate_for(&self, factory: &TextureFactory, size: Size) -> io::Result<()> {
        if !Arc::ptr_eq(&self.device, factory.device()) || self.context.native_target_size != size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Blik recorded frame has another device or extent",
            ));
        }
        Ok(())
    }
}

impl BlikSceneRecorder {
    pub fn new(factory: TextureFactory) -> Self {
        Self {
            factory,
            state: RenderState::default(),
            context: None,
            list: None,
            failure: None,
            foreign_claims: None,
            samples: FrameSamples::default(),
            native_ordinary: false,
            paint_started: false,
            pending_acquires: Vec::new(),
            retryable_failure: false,
        }
    }

    pub(super) fn with_foreign_claims(
        factory: TextureFactory,
        claims: Rc<ForeignStorageClaims>,
    ) -> Self {
        let mut recorder = Self::new(factory);
        recorder.foreign_claims = Some(claims);
        recorder
    }

    /// Full-frame qualification only; no physical presentation token.
    /// Start with exact unrotated SDR output geometry at integral scale.
    pub fn begin(&mut self, context: OutputRenderContext) -> io::Result<()> {
        self.begin_mode(context, false)
    }

    /// Called only by the typed ordinary native target. Secure frames
    /// are rejected independently by that target until full auth parity.
    pub(crate) fn begin_native(&mut self, context: OutputRenderContext) -> io::Result<()> {
        self.begin_mode(context, true)
    }

    fn begin_mode(&mut self, context: OutputRenderContext, native: bool) -> io::Result<()> {
        use super::color_description::OutputColorMode;
        if self.list.is_some() {
            return Err(io::Error::other("Blik frame already recording"));
        }
        let size = context.native_target_size;
        let scale = context.scale;
        let viewport = context.logical_viewport;
        if (!native && context.frame != 0)
            || context.transform != 0
            || context.has_hdr_content
            || context.color_mode != OutputColorMode::Sdr
            || size.is_empty()
            || viewport.is_empty()
            || !scale.is_finite()
            || scale < 1.0
            || scale.fract() != 0.0
            || f64::from(viewport.width()) * scale != f64::from(size.width)
            || f64::from(viewport.height()) * scale != f64::from(size.height)
            || (!context.native_content_rect.is_empty()
                && context.native_content_rect != Rect::from(size))
        {
            return Err(io::Error::other(
                "Blik output geometry or color not qualified",
            ));
        }
        self.state.set_output_context(context.clone());
        self.state.paint_clip = None;
        self.state.replace_rounded_clips(Vec::new());
        self.state.presentation_submission = None;
        self.state.auth_ui_painted = false;
        self.context = Some(context);
        self.samples = FrameSamples::default();
        self.failure = None;
        self.native_ordinary = native;
        self.paint_started = false;
        self.pending_acquires.clear();
        self.retryable_failure = false;
        self.list = Some(DisplayList::new(BlikColor::TRANSPARENT));
        Ok(())
    }

    /// The ordinary list path cannot discard live input-owner obligations.
    pub fn finish(&mut self) -> io::Result<DisplayList> {
        let recorded = self.finish_recorded()?;
        if !recorded.samples.is_empty() {
            return Err(io::Error::other(
                "external samples require a recorded output submission",
            ));
        }
        Ok(recorded.list)
    }

    /// Transfer the sample owners and the paint together, or roll back
    /// every never-submitted input on a failed recording.
    pub fn finish_recorded(&mut self) -> io::Result<BlikRecordedFrame> {
        let _ = self.valid();
        let list = self
            .list
            .take()
            .ok_or_else(|| io::Error::other("no Blik recording"))?;
        let mut samples = std::mem::take(&mut self.samples);
        samples.prune_unused();
        if !self.state.rounded_clips().is_empty() {
            self.fail("unbalanced Blik clips");
        }
        let context = self
            .context
            .take()
            .ok_or_else(|| io::Error::other("Blik recording missing output context"))?;
        if (!self.native_ordinary && self.state.presentation_submission.is_some())
            || self.state.auth_ui_painted
        {
            self.fail("native presentation/secure UI not qualified");
        }
        if let Some(reason) = self.failure.take() {
            return Err(io::Error::other(reason));
        }
        Ok(BlikRecordedFrame {
            list,
            samples,
            device: self.factory.device().clone(),
            context,
        })
    }

    pub(crate) fn frame_failure_reason(&self) -> Option<&'static str> {
        self.failure
    }
    pub(crate) fn retryable_failure(&self) -> bool {
        self.retryable_failure
    }
    pub(crate) fn add_pending_acquires(&mut self, pending: Vec<SyncFence>) {
        if !pending.is_empty() {
            self.pending_acquires.extend(pending);
            self.fail_pending("pending native sample at preflight");
        }
    }
    pub(crate) fn cancel_recording(&mut self) {
        self.list = None;
        self.context = None;
        self.samples = FrameSamples::default();
        self.state.paint_clip = None;
        self.state.replace_rounded_clips(Vec::new());
    }

    fn fail(&mut self, reason: &'static str) {
        self.failure.get_or_insert(reason);
    }
    fn fail_pending(&mut self, reason: &'static str) {
        if self.failure.is_none() {
            self.retryable_failure = true;
            self.failure = Some(reason);
        }
    }

    fn valid(&mut self) -> bool {
        if self.failure.is_some() {
            return false;
        }
        if self.list.is_none()
            || self.context.as_ref() != Some(self.state.output_context())
            || self.state.raster_scale() != self.state.output_context().scale
            || self.state.color_managed()
            || self.state.capturing
            || self.state.overwrite_opaque
            || self.state.window_corners.is_some()
            || self.state.source_color_description() != ColorDescription::default()
        {
            self.fail("unsupported Blik render state");
            return false;
        }
        true
    }

    fn device_rect(&mut self, logical: RectF) -> Option<BlikRect> {
        let context = self.context.as_ref()?;
        let origin = context.logical_viewport.top_left();
        let scale = context.scale;
        let edges = [
            (logical.left() - f64::from(origin.x)) * scale,
            (logical.top() - f64::from(origin.y)) * scale,
            (logical.right() - f64::from(origin.x)) * scale,
            (logical.bottom() - f64::from(origin.y)) * scale,
        ];
        // Do not silently change the existing fractional-edge raster rules.
        // Require exact representable device-pixel edges for this slice.
        if edges
            .into_iter()
            .chain([edges[2] - edges[0], edges[3] - edges[1]])
            .any(|v| !v.is_finite() || v.fract() != 0.0 || f64::from(v as f32) != v)
        {
            self.fail("fractional or unrepresentable Blik raster edge");
            return None;
        }
        let bounds = BlikRect::new(
            edges[0] as f32,
            edges[1] as f32,
            (edges[2] - edges[0]) as f32,
            (edges[3] - edges[1]) as f32,
        );
        if bounds.validate().is_err() {
            self.fail("invalid Blik raster geometry");
            return None;
        }
        Some(bounds)
    }

    fn device_clip(&mut self) -> Option<BlikRect> {
        let size = self.viewport_size();
        let mut clip = BlikRect::new(0., 0., size.width as f32, size.height as f32);
        if let Some(logical) = self.state.paint_clip {
            clip = clip.intersection(self.device_rect(RectF::from(logical))?)?;
        }
        for index in 0..self.state.rounded_clips().len() {
            let shape = self.state.rounded_clips()[index];
            if shape.excluded || shape.radius != 0.0 {
                self.fail("continuous or excluded rounded clip not qualified");
                return None;
            }
            clip = clip.intersection(self.device_rect(shape.bounds)?)?;
        }
        Some(clip)
    }

    fn color(&mut self, color: Color) -> Option<BlikColor> {
        let converted = BlikColor::rgba(color.r, color.g, color.b, color.a);
        if converted.validate().is_err() {
            self.fail("invalid Blik color");
            return None;
        }
        Some(converted)
    }

    fn record_texture(
        &mut self,
        texture: &dyn Texture,
        target: RectF,
        alpha: f32,
        mapping: &AffineTransform,
    ) {
        if !self.valid() || target.is_empty() {
            return;
        }
        let gpu = if let Some(local) = texture.downcast_ref::<BlikTexture>() {
            local.gpu.clone()
        } else if let Some(imported) = texture.downcast_ref::<BlikImportedTexture>() {
            let Some(gpu) = self.samples.texture(imported) else {
                self.fail("imported texture without exact prepared sample lease");
                return;
            };
            gpu
        } else {
            self.fail("foreign or unqualified sample texture");
            return;
        };
        if !self.factory.owns(&gpu)
            || !alpha.is_finite()
            || !(0.0..=1.0).contains(&alpha)
            || (texture.format().has_alpha() && texture.metadata().content_opaque.get())
        {
            self.fail("unsupported Blik texture/alpha semantics");
            return;
        }
        // Source Rect accepts integer positive texel spans. Flips, rotations
        // and fractional crops must be ported with exact sampling parity.
        if mapping.m12() != 0. || mapping.m21() != 0. || mapping.m11() <= 0. || mapping.m22() <= 0.
        {
            self.fail("unsupported Blik texture mapping");
            return;
        }
        let w = f64::from(texture.size().width);
        let h = f64::from(texture.size().height);
        let texels = [
            mapping.dx() * w,
            mapping.dy() * h,
            mapping.m11() * w,
            mapping.m22() * h,
        ];
        if texels
            .iter()
            .any(|&v| !v.is_finite() || v < 0. || v.fract() != 0. || v > u32::MAX as f64)
            || texels[2] == 0.
            || texels[3] == 0.
            || texels[0] + texels[2] > w
            || texels[1] + texels[3] > h
        {
            self.fail("invalid or fractional Blik texture crop");
            return;
        }
        let Some(bounds) = self.device_rect(target) else {
            return;
        };
        let Some(clip) = self.device_clip() else {
            return;
        };
        let sprite = TextureSprite::new(gpu, bounds)
            .with_source(SourceRect::new(
                texels[0] as u32,
                texels[1] as u32,
                texels[2] as u32,
                texels[3] as u32,
            ))
            .with_clip(clip)
            .with_tint(BlikColor::rgba(1., 1., 1., alpha));
        if self.list.as_ref().unwrap().draws.len() >= MAX_RECORDED_DRAWS {
            self.fail("Blik recording draw budget");
            return;
        }
        self.paint_started = true;
        self.list.as_mut().unwrap().push_texture(sprite);
        if let Some(imported) = texture.downcast_ref::<BlikImportedTexture>() {
            self.samples.mark_drawn(imported);
        }
    }

    fn upload(
        &mut self,
        size: Size,
        pixels: Vec<u8>,
        format: PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        let gpu = match self.factory.create_immutable_texture(
            size.width as u32,
            size.height as u32,
            SpriteKind::ColorPremultiplied,
            &pixels,
        ) {
            Ok(gpu) => gpu,
            Err(_) => {
                self.fail("Blik SHM upload failed");
                return None;
            }
        };
        let texture = BlikTexture {
            gpu,
            size,
            format,
            metadata: TextureMetadata::default(),
        };
        texture.metadata.content_opaque.set(!format.has_alpha());
        Some(Box::new(texture))
    }
}

impl Renderer for BlikSceneRecorder {
    fn state(&self) -> &RenderState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut RenderState {
        &mut self.state
    }
    fn set_output_context(&mut self, context: OutputRenderContext) {
        if let Some(previous) = self.context.as_ref() {
            if self.native_ordinary && previous != &context {
                // SceneOutputDrawHost starts on the local scheduler
                // generation; OutputFrameBinding then refines it to the
                // global attempt token before applied content is painted.
                // Admit only that exact token-only refinement, before any
                // draws/sample preparation. No geometry/color change or
                // later token replacement can inherit this recording.
                let mut expected = previous.clone();
                expected.frame = context.frame;
                if expected == context
                    && context.frame != 0
                    && !self.paint_started
                    && self.samples.is_empty()
                {
                    self.context = Some(context.clone());
                } else {
                    self.fail("Blik output geometry/color/token changed during recording");
                }
            }
        }
        self.state.set_output_context(context);
    }
    fn viewport_size(&self) -> Size {
        self.context
            .as_ref()
            .map_or(Size::default(), |c| c.native_target_size)
    }
    fn fail_frame(&mut self) {
        self.fail("Lawn scene failed");
    }
    fn clear(&mut self, color: Color) {
        if !self.valid() {
            return;
        }
        if !self.state.rounded_clips().is_empty() || self.state.paint_clip.is_some() {
            self.fail("clipped clear not qualified");
            return;
        }
        if let Some(color) = self.color(color) {
            // Clear is a whole-target overwrite; previously recorded color
            // draws are no longer visible. Unsupported earlier draws still
            // latch failure and cannot be hidden by clear.
            self.paint_started = true;
            self.list = Some(DisplayList::new(color));
            self.samples = FrameSamples::default();
        }
    }
    fn fill_rect(&mut self, rect: Rect, color: Color) {
        self.fill_rect_f(RectF::from(rect), color);
    }
    fn fill_rect_f(&mut self, rect: RectF, color: Color) {
        if !self.valid() || rect.is_empty() {
            return;
        }
        let Some(bounds) = self.device_rect(rect) else {
            return;
        };
        let Some(clip) = self.device_clip() else {
            return;
        };
        let Some(color) = self.color(color) else {
            return;
        };
        if self.list.as_ref().unwrap().draws.len() >= MAX_RECORDED_DRAWS {
            self.fail("Blik recording draw budget");
            return;
        }
        self.paint_started = true;
        self.list
            .as_mut()
            .unwrap()
            .push_quad(Quad::new(bounds, color).with_clip(clip));
    }
    fn draw_texture(&mut self, texture: &dyn Texture, target: Rect, alpha: f32) {
        self.draw_texture_f(texture, RectF::from(target), alpha);
    }
    fn draw_texture_f(&mut self, texture: &dyn Texture, target: RectF, alpha: f32) {
        self.record_texture(texture, target, alpha, &AffineTransform::default());
    }
    fn draw_texture_mapped(
        &mut self,
        texture: &dyn Texture,
        target: Rect,
        alpha: f32,
        mapping: &AffineTransform,
    ) {
        self.record_texture(texture, RectF::from(target), alpha, mapping);
    }
    fn draw_texture_mapped_rects(
        &mut self,
        texture: &dyn Texture,
        rects: &[super::renderer::MappedRect],
        alpha: f32,
    ) {
        for rect in rects {
            self.record_texture(texture, rect.target, alpha, &rect.mapping);
        }
    }
    fn draw_texture_transformed(
        &mut self,
        texture: &dyn Texture,
        target: RectF,
        transform: &AffineTransform,
        alpha: f32,
    ) {
        if transform.m11() != 1.0
            || transform.m22() != 1.0
            || transform.m12() != 0.0
            || transform.m21() != 0.0
            || transform.dx() != 0.0
            || transform.dy() != 0.0
        {
            self.fail("transformed texture not qualified");
            return;
        }
        self.draw_texture_f(texture, target, alpha);
    }
    fn draw_texture_grid(&mut self, _: &dyn Texture, _: &[PointF], _: i32, _: i32, _: f32) {
        self.fail("mesh texture not qualified");
    }
    fn draw_cross_fade(
        &mut self,
        _: &dyn Texture,
        _: RectF,
        _: &dyn Texture,
        _: RectF,
        _: f32,
        _: f32,
    ) {
        self.fail("cross-fade not qualified");
    }
    fn pop_rounded_clip(&mut self) {
        if !self.state.pop_rounded_clip_checked() {
            self.fail("unbalanced Blik clip pop");
        }
    }
    fn draw_rounded_outline(&mut self, _: RoundedShape, _: Color, _: f64) {
        self.fail("rounded outline not qualified");
    }
    fn render_to_texture(
        &mut self,
        _: &mut Option<Box<dyn Texture>>,
        _: Rect,
        _: Rect,
        _: &mut dyn FnMut(&mut dyn Renderer),
    ) -> bool {
        self.fail("nested texture pass not qualified");
        false
    }
    fn render_to_image(
        &mut self,
        _: Size,
        _: &mut dyn FnMut(&mut dyn Renderer),
    ) -> Bitmap<'static> {
        self.fail("nested readback not qualified");
        Bitmap::default()
    }
    fn animation_snapshot_available(&self) -> bool {
        false
    }
    fn enable_trilinear_filtering(&mut self, _: &dyn Texture) {
        self.fail("mipmap sampling not qualified");
    }
    fn limit_mipmap_level(&mut self, _: &dyn Texture, _: i32) {
        self.fail("mipmap sampling not qualified");
    }
    fn create_owned_texture(
        &mut self,
        size: Size,
        pixels: &[u8],
        stride: i32,
        format: PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        // SAFETY: ordinary borrowed bytes are readable throughout copy.
        unsafe { self.create_texture(size, pixels.as_ptr(), pixels.len(), stride, format) }
    }
    fn render_shadow(
        &mut self,
        _: Size,
        _: &[ShadowLobe],
        _: &mut dyn FnMut(&mut dyn Renderer),
    ) -> Option<Box<dyn Texture>> {
        self.fail("shadow pass not qualified");
        None
    }
    fn draw_background_blur(
        &mut self,
        _: Rect,
        _: i32,
        _: Rect,
        _: &GlassParams,
        _: &Path,
        _: u64,
    ) {
        self.fail("backdrop blur not qualified");
    }
    fn draw_background_blur_items(
        &mut self,
        _: Rect,
        _: &[BackdropItem],
        _: Rect,
        _: &GlassParams,
        _: u64,
    ) {
        self.fail("backdrop material not qualified");
    }
    fn wait_fence(&mut self, fence: &SyncFence) -> bool {
        match fence.status() {
            FenceStatus::Signaled => true,
            FenceStatus::Failed => {
                self.fail("failed sample dependency");
                false
            }
            FenceStatus::Pending => {
                self.pending_acquires.push(fence.duplicate());
                self.fail_pending("pending sample dependency");
                false
            }
        }
    }
    fn retain_gpu_sample(
        &mut self,
        sample: &Rc<crate::compositor::dmabuf_buffer::PreparedSample>,
    ) -> bool {
        if !self.valid() {
            return false;
        }
        let Some(claims) = self.foreign_claims.as_ref() else {
            self.fail("no native sample owner");
            return false;
        };
        if let Err(error) = self.samples.retain(&self.factory, claims, sample) {
            let pending = self.samples.take_pending();
            if error.kind() == io::ErrorKind::WouldBlock && !pending.is_empty() {
                self.pending_acquires.extend(pending);
                self.fail_pending("pending Blik sample dependency");
            } else {
                self.fail("unqualified or unavailable trusted Blik sample");
            }
            return false;
        }
        true
    }
    fn record_presentation(
        &mut self,
        content: Option<&Rc<super::presentation::PresentationContent>>,
        rect: Rect,
    ) {
        // Qualification recordings grant no authority. Native ordinary
        // attempts use the existing host's token and shared attribution.
        if self.native_ordinary && self.state.output_context().frame != 0 {
            self.paint_started = true;
            let size = self.viewport_size();
            self.state
                .record_presentation_for_output(size, content, rect);
        }
    }
    fn can_reuse_texture(&self, texture: &dyn Texture) -> bool {
        texture
            .downcast_ref::<BlikTexture>()
            .is_some_and(|t| self.factory.owns(&t.gpu))
    }
}
impl TextureUploader for BlikSceneRecorder {
    unsafe fn create_texture(
        &mut self,
        size: Size,
        pixels: *const u8,
        len: usize,
        stride: i32,
        format: PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        // SAFETY: reuse the existing volatile guarded pointer copy, never a
        // Rust slice borrowed from client-owned potentially changing memory.
        let rgba = unsafe { GuardedPixels::copy(size, pixels, len, stride, format) }
            .and_then(GuardedPixels::into_full_rgba);
        match rgba {
            Ok(rgba) => self.upload(size, rgba, format),
            Err(_) => {
                self.fail("invalid or unsupported Blik SHM image");
                None
            }
        }
    }
    unsafe fn update_texture(
        &mut self,
        _: &dyn Texture,
        _: *const u8,
        _: usize,
        _: i32,
        _: PixelFormat,
        _: &Region,
    ) -> bool {
        // Immutable images retain exact earlier draw content. The existing
        // owner will create a new full texture if update returns false. Do
        // not silently mutate an in-flight frame. Partial uploads need
        // the same versioned transfer contract before native activation.
        false
    }
}

impl crate::backend::drm::scene_output_host::NativeFrameRenderer for BlikSceneRecorder {
    fn frame_failed(&self) -> bool {
        self.failure.is_some()
            || self.factory.device().is_lost()
            || self
                .foreign_claims
                .as_ref()
                .is_some_and(|claims| claims.is_withdrawn())
    }
    fn in_frame(&self) -> bool {
        self.list.is_some()
    }
    fn cancel_frame(&mut self) {
        self.cancel_recording();
    }
    fn invalidate_frame(&mut self) {
        // Blik currently always clears/repaints the full target, no
        // retained damage base that can grant stale partial contents.
        if self.state.paint_clip.is_some()
            && self.list.as_ref().is_some_and(|l| !l.draws.is_empty())
        {
            self.fail("cannot widen an already clipped Blik recording");
        }
        self.state.paint_clip = None;
    }
    fn tint_frame(&mut self, transform: ColorTransform) {
        if !transform.is_identity() {
            self.fail("software color tint not qualified");
        }
    }
    fn uses_native_readiness() -> bool {
        true
    }
    fn take_pending_acquires(&mut self) -> Vec<SyncFence> {
        std::mem::take(&mut self.pending_acquires)
    }
    fn fatal_error(&self) -> Option<String> {
        if self.factory.device().is_lost()
            || self
                .foreign_claims
                .as_ref()
                .is_some_and(|claims| claims.is_withdrawn())
        {
            return Some("Blik native graphics owner withdrawn".into());
        }
        if self.native_ordinary && !self.retryable_failure {
            return self.failure.map(str::to_owned);
        }
        None
    }
    fn before_target_finish(&mut self) -> crate::backend::drm::scene_output_host::DrawCompletion {
        // Actual proof comes from the issuing target, never an inferred mark.
        Default::default()
    }
}
