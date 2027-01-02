//! Original renderer.h state and the draw interface required by the base
//! scene nodes. GPU allocation, offscreen effects and frame methods follow
//! with the original EGL/GLES implementation.
use super::{
    color_description::{ColorDescription, OutputColorMode},
    glass::{BackdropItem, GlassParams},
    output_render_context::OutputRenderContext,
    presentation::{PresentationContent, PresentationSubmission},
    rounded_shape::RoundedShape,
    sync_fence::SyncFence,
    texture::{PixelFormat, Texture},
};
use lawn_toolkit::{
    base::{
        geometry::{Point, PointF, Rect, RectF, Size, SizeF},
        region::Region,
        transform::AffineTransform,
    },
    ui::bitmap::Bitmap,
};
use std::{
    cell::Cell,
    collections::{BTreeMap, VecDeque},
    rc::{Rc, Weak},
    sync::Mutex,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}
impl Default for Color {
    fn default() -> Self {
        Self {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        }
    }
}

/// Blur lobe in the image's physical pixels (positive offset down/right).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShadowLobe {
    pub sigma: f32,
    pub offset: Point,
    pub opacity: f32,
}

#[cfg(feature = "vulkan")]
impl ShadowLobe {
    /// Gaussian level shared by native effect recorders. Large radii halve
    /// with the source hierarchy until the existing eight-pixel filter fits.
    pub(super) fn raster_level(self) -> Result<Option<(usize, i32, f32)>, &'static str> {
        if self.opacity <= 0. {
            return Ok(None);
        }
        if !self.opacity.is_finite() || !self.sigma.is_finite() {
            return Err("non-finite shadow lobe");
        }
        let mut level = 0usize;
        let mut sigma = self.sigma.max(0.);
        while sigma > 8. {
            sigma /= 2.;
            level += 1;
        }
        let factor = 1i32
            .checked_shl(level as u32)
            .filter(|f| *f > 0)
            .ok_or("shadow downsample factor")?;
        Ok(Some((level, factor, sigma)))
    }
}

static OPAQUE_BACKDROP: Mutex<Option<Color>> = Mutex::new(None);
pub fn opaque_backdrop() -> Option<Color> {
    *OPAQUE_BACKDROP.lock().expect("opaque backdrop")
}
pub fn set_opaque_backdrop(color: Option<Color>) {
    *OPAQUE_BACKDROP.lock().expect("opaque backdrop") = color;
}
pub fn uses_opaque_backdrop(glass: &GlassParams) -> bool {
    !glass.ignores_opaque_backdrop && opaque_backdrop().is_some()
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct KeptBackdrop {
    pub owner: u64,
    pub changed: Rect,
    pub stale: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowCorners {
    pub radius: f64,
    pub radius_scale: SizeF,
}
impl Default for WindowCorners {
    fn default() -> Self {
        Self {
            radius: 0.0,
            radius_scale: SizeF::new(1.0, 1.0),
        }
    }
}

/// Internal minimized-window thumbnail request. It describes one existing
/// compositor-owned animation image, not an arbitrary capture painter.
#[derive(Clone, Copy)]
pub struct AnimationSnapshotRequest {
    pub size: Size,
    pub target: RectF,
    pub body: RoundedShape,
    pub landing: bool,
}
/// Return false when the precise animation request has been superseded.
pub type AnimationSnapshotCallback = Rc<dyn Fn(&Bitmap<'_>) -> bool>;
/// An independently generated landing image. Deferred renderers may use its
/// exact ordered producer within the issuing frame, but may not carry it to
/// later frames until actual presentation and GPU readback proof succeed.
pub struct AnimationLandingTexture {
    texture: Box<dyn Texture>,
    accepted: Rc<Cell<Option<bool>>>,
}
impl AnimationLandingTexture {
    pub(crate) fn proved(texture: Box<dyn Texture>) -> Self {
        Self {
            texture,
            accepted: Rc::new(Cell::new(Some(true))),
        }
    }
    #[cfg(feature = "vulkan")]
    pub(crate) fn pending(texture: Box<dyn Texture>) -> (Self, Rc<Cell<Option<bool>>>) {
        let accepted = Rc::new(Cell::new(None));
        (
            Self {
                texture,
                accepted: accepted.clone(),
            },
            accepted,
        )
    }
    pub fn texture_if_ready(&self, renderer: &dyn Renderer) -> Option<&dyn Texture> {
        let issuing_frame_only = match self.accepted.get() {
            Some(false) => return None,
            Some(true) => false,
            None => true,
        };
        renderer
            .animation_snapshot_texture_ready(self.texture.as_ref(), issuing_frame_only)
            .then_some(self.texture.as_ref())
    }
}
/// Immediate bitmap on the original synchronous backend, or a deferred
/// delivery bound to the actual accepting frame on the native Vulkan backend.
pub struct AnimationSnapshot {
    pub immediate: Option<Bitmap<'static>>,
    pub landing: Option<AnimationLandingTexture>,
}

pub type TextureSet = Vec<Option<Rc<dyn Texture>>>;
pub const TEXTURE_CACHE_LIMIT: usize = 16;

/// Ephemeral current-output paint proof. Not a visibility decision, and not
/// usable by snapshots/captures or another framebuffer/clip/pass.
struct CulledBodies {
    scope: u64,
    context: OutputRenderContext,
    clip: Option<Rect>,
    bodies: BTreeMap<u64, Rect>,
    used: Cell<bool>,
}

pub struct RenderState {
    identity: Rc<()>,
    output_context: OutputRenderContext,
    raster_scale: f64,
    source_color_description: ColorDescription,
    rounded_clips: Vec<RoundedShape>,
    texture_cache: VecDeque<(String, TextureSet)>,
    texture_cache_misses: u64,
    pub presentation_submission: Option<PresentationSubmission>,
    pub paint_clip: Option<Rect>,
    culled_bodies: Option<CulledBodies>,
    /// Complete compositor-owned credential panel painted on this target.
    pub auth_ui_painted: bool,
    pub suppress_window_outlines: bool,
    pub suppress_background_blur: bool,
    pub reveal_hidden_surfaces: bool,
    pub opacity_scale: f32,
    pub overwrite_opaque: bool,
    pub window_corners: Option<WindowCorners>,
    pub capturing: bool,
    pub frame_time: f64,
    pub frame_period: f64,
    pub backdrop_scope: u64,
}
#[cfg(feature = "vulkan")]
pub(super) struct RenderPaintState {
    output: OutputRenderContext,
    scale: f64,
    source: ColorDescription,
    presentation: Option<PresentationSubmission>,
    capturing: bool,
    backdrop_scope: u64,
    paint_clip: Option<Rect>,
    auth_painted: bool,
    pub(super) rounded: Vec<RoundedShape>,
    window_corners: Option<WindowCorners>,
    opacity: f32,
    overwrite: bool,
    suppress_outlines: bool,
    suppress_blur: bool,
    reveal_hidden: bool,
}
#[cfg(feature = "vulkan")]
impl RenderPaintState {
    pub(super) fn take(state: &mut RenderState) -> Self {
        Self {
            output: state.output_context().clone(),
            scale: state.raster_scale(),
            source: state.source_color_description(),
            presentation: state.presentation_submission.take(),
            capturing: state.capturing,
            backdrop_scope: std::mem::take(&mut state.backdrop_scope),
            paint_clip: state.paint_clip.take(),
            auth_painted: state.auth_ui_painted,
            rounded: state.rounded_clips().to_vec(),
            window_corners: state.window_corners,
            opacity: state.opacity_scale,
            overwrite: state.overwrite_opaque,
            suppress_outlines: state.suppress_window_outlines,
            suppress_blur: state.suppress_background_blur,
            reveal_hidden: state.reveal_hidden_surfaces,
        }
    }
    pub(super) fn restore(&mut self, state: &mut RenderState) {
        state.set_output_context(self.output.clone());
        state.set_raster_scale(self.scale);
        state.set_source_color_description(self.source);
        state.presentation_submission = self.presentation.take();
        state.capturing = self.capturing;
        state.backdrop_scope = self.backdrop_scope;
        state.paint_clip = self.paint_clip;
        state.auth_ui_painted = self.auth_painted;
        state.replace_rounded_clips(std::mem::take(&mut self.rounded));
        state.window_corners = self.window_corners;
        state.opacity_scale = self.opacity;
        state.overwrite_opaque = self.overwrite;
        state.suppress_window_outlines = self.suppress_outlines;
        state.suppress_background_blur = self.suppress_blur;
        state.reveal_hidden_surfaces = self.reveal_hidden;
    }
}

impl Default for RenderState {
    fn default() -> Self {
        Self {
            identity: Rc::new(()),
            output_context: OutputRenderContext::default(),
            raster_scale: 1.0,
            source_color_description: ColorDescription::default(),
            rounded_clips: Vec::new(),
            texture_cache: VecDeque::new(),
            texture_cache_misses: 0,
            presentation_submission: None,
            paint_clip: None,
            culled_bodies: None,
            auth_ui_painted: false,
            suppress_window_outlines: false,
            suppress_background_blur: false,
            reveal_hidden_surfaces: false,
            opacity_scale: 1.0,
            overwrite_opaque: false,
            window_corners: None,
            capturing: false,
            frame_time: -1.0,
            frame_period: 0.0,
            backdrop_scope: 0,
        }
    }
}
impl RenderState {
    pub fn identity(&self) -> Weak<()> {
        Rc::downgrade(&self.identity)
    }
    pub fn clear_texture_cache(&mut self) {
        self.texture_cache.clear();
    }
    pub fn texture_cache_size(&self) -> usize {
        self.texture_cache.len()
    }
    pub fn texture_cache_misses(&self) -> u64 {
        self.texture_cache_misses
    }
    pub fn output_context(&self) -> &OutputRenderContext {
        &self.output_context
    }
    pub fn set_output_context(&mut self, context: OutputRenderContext) {
        self.raster_scale = context.scale;
        self.output_context = context;
    }
    pub fn color_managed(&self) -> bool {
        self.output_context.has_hdr_content
            || self.output_context.color_mode == OutputColorMode::HdrPq
    }
    pub fn raster_scale(&self) -> f64 {
        self.raster_scale
    }
    pub fn set_raster_scale(&mut self, scale: f64) {
        self.raster_scale = scale;
    }
    pub fn source_color_description(&self) -> ColorDescription {
        self.source_color_description
    }
    pub fn set_source_color_description(&mut self, color: ColorDescription) {
        self.source_color_description = color;
    }
    pub fn rounded_clips(&self) -> &[RoundedShape] {
        &self.rounded_clips
    }
    pub(super) fn replace_rounded_clips(&mut self, clips: Vec<RoundedShape>) -> Vec<RoundedShape> {
        std::mem::replace(&mut self.rounded_clips, clips)
    }
    #[cfg(feature = "blik")]
    pub(super) fn pop_rounded_clip_checked(&mut self) -> bool {
        self.rounded_clips.pop().is_some()
    }
    /// Shared ordinary presentation attribution, using the same viewport
    /// test regardless of the actual native graphics backend.
    pub(super) fn record_presentation_for_output(
        &mut self,
        size: Size,
        content: Option<&Rc<PresentationContent>>,
        rect: Rect,
    ) {
        let mut viewport = self.output_context.logical_viewport;
        if viewport.is_empty() {
            let scale = self.raster_scale;
            viewport = Rect::from(Size::new(
                (f64::from(size.width) / scale).ceil() as i32,
                (f64::from(size.height) / scale).ceil() as i32,
            ));
        }
        if rect.intersects(viewport) {
            if let Some(submission) = &mut self.presentation_submission {
                submission.add(content, false);
            }
        }
    }
    pub fn draws_into(&self, logical: Rect) -> bool {
        self.paint_clip.is_none_or(|clip| clip.intersects(logical))
    }
    pub(crate) fn body_culled(&self, id: u64, bounds: Rect) -> bool {
        let Some(proof) = &self.culled_bodies else {
            return false;
        };
        let culled = !self.capturing
            && proof.scope == self.backdrop_scope
            && proof.context == self.output_context
            && proof.clip == self.paint_clip
            && self.raster_scale == proof.context.scale
            && self.rounded_clips.is_empty()
            && self.opacity_scale == 1.0
            && !self.overwrite_opaque
            && self.window_corners.is_none()
            && !self.reveal_hidden_surfaces
            && !self.suppress_background_blur
            && !self.suppress_window_outlines
            && proof.bodies.get(&id) == Some(&bounds);
        if culled {
            proof.used.set(true);
        }
        culled
    }
    fn origin(&self) -> PointF {
        let p = self.output_context.logical_viewport.top_left();
        PointF::new(f64::from(p.x), f64::from(p.y))
    }
    pub fn pixel_aligned(&self, logical: PointF) -> PointF {
        let origin = self.origin();
        let point = (logical - origin) * self.raster_scale;
        origin + PointF::new(point.x.round(), point.y.round()) / self.raster_scale
    }
    /// Leave out a partially covered pixel; the client owns its antialiasing.
    pub fn pixels_inside(&self, logical: RectF) -> RectF {
        const EPSILON: f64 = 0.01;
        let origin = self.origin();
        let start = (logical.top_left() - origin) * self.raster_scale;
        let end = (logical.bottom_right() - origin) * self.raster_scale;
        let first = PointF::new((start.x - EPSILON).ceil(), (start.y - EPSILON).ceil());
        let last = PointF::new(
            (end.x + EPSILON).floor().max(first.x),
            (end.y + EPSILON).floor().max(first.y),
        );
        let top_left = origin + first / self.raster_scale;
        let bottom_right = origin + last / self.raster_scale;
        RectF::from_edges(top_left.x, top_left.y, bottom_right.x, bottom_right.y)
    }
    pub(crate) fn align_texture_draw(
        &self,
        size: Size,
        target: RectF,
        mapping: &AffineTransform,
    ) -> (RectF, AffineTransform) {
        // Source egl_renderer_draw::align_texture_draw: same texel geometry
        // for client-buffer mapping at fractional output scales.
        let scale = self.raster_scale();
        let mut aligned = target;
        let mut texel = mapping.clone();
        if scale > 0. && !target.is_empty() {
            let point = |p| {
                let uv = mapping.map(p);
                PointF::new(uv.x * f64::from(size.width), uv.y * f64::from(size.height))
            };
            let source = point(PointF::new(0., 0.));
            let horizontal = point(PointF::new(1., 0.)) - source;
            let vertical = point(PointF::new(0., 1.)) - source;
            let sw = horizontal.x.hypot(horizontal.y);
            let sh = vertical.x.hypot(vertical.y);
            let dw = (target.width() * scale).round();
            let dh = (target.height() * scale).round();
            let equal = |a: f64, b: f64| (a - b).abs() < 0.001;
            let near = |a: f64, b: f64| equal(a, a.round()) && (a - b).abs() < 1.001;
            if sw > 0.
                && sh > 0.
                && near(sw, dw)
                && near(sh, dh)
                && equal(source.x, source.x.round())
                && equal(source.y, source.y.round())
            {
                if !equal(sw, dw) || !equal(sh, dh) {
                    texel = AffineTransform::from_scale(dw / sw, dh / sh) * mapping.clone();
                }
                let top = self.pixel_aligned(target.top_left());
                return (RectF::new(top.x, top.y, dw / scale, dh / scale), texel);
            }
            if mapping.m12() == 0.
                && mapping.m21() == 0.
                && target.width() > 0.
                && target.height() > 0.
            {
                let outer = self.pixels_around(target);
                let to_target = AffineTransform::new(
                    outer.width() / target.width(),
                    0.,
                    0.,
                    outer.height() / target.height(),
                    (outer.x() - target.x()) / target.width(),
                    (outer.y() - target.y()) / target.height(),
                );
                texel = to_target * mapping.clone();
                aligned = outer;
            }
        }
        (aligned, texel)
    }
    pub fn pixels_around(&self, logical: RectF) -> RectF {
        const EPSILON: f64 = 0.01;
        let origin = self.origin();
        let start = (logical.top_left() - origin) * self.raster_scale;
        let end = (logical.bottom_right() - origin) * self.raster_scale;
        let first = PointF::new((start.x + EPSILON).floor(), (start.y + EPSILON).floor());
        let last = PointF::new((end.x - EPSILON).ceil(), (end.y - EPSILON).ceil());
        let top_left = origin + first / self.raster_scale;
        let bottom_right = origin + last / self.raster_scale;
        RectF::from_edges(top_left.x, top_left.y, bottom_right.x, bottom_right.y)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MappedRect {
    pub target: RectF,
    pub mapping: AffineTransform,
}

/// Output-local physical pixel cells for an ordinary, opaque, axis-aligned
/// primitive. A pixel in `interior` is covered independently of edge ownership;
/// pixels outside `possible` cannot be touched. These describe the whole output
/// image, not the current buffer's damage repair.
#[derive(Clone, Copy, PartialEq)]
pub struct OrdinaryRaster {
    pub possible: Rect,
    pub interior: Rect,
}

pub trait OrdinaryOutputQuads {
    fn fill_coverage(&self, target: Rect) -> Option<OrdinaryRaster>;
    fn mapped_opaque_coverage(
        &self,
        target: Rect,
        texture: &dyn Texture,
        mapping: &AffineTransform,
    ) -> Option<OrdinaryRaster>;
}

/// Base draw contract from the original Renderer. Concrete renderer must
/// implement these draw calls; there is no production no-op renderer.
pub trait Renderer {
    fn state(&self) -> &RenderState;
    fn state_mut(&mut self) -> &mut RenderState;
    fn viewport_size(&self) -> Size;
    /// Opt in only for a normal output pass whose actual issued primitives
    /// support the bilateral, single-sample coverage contract.
    fn ordinary_output_quads(&self) -> Option<&dyn OrdinaryOutputQuads> {
        None
    }
    /// The live output pass can prove its root backdrop source in global
    /// device pixels. Captures and other unproved targets return None.
    fn output_backdrop_source(&self) -> Option<Rect> {
        None
    }

    /// Security-critical scene content failed to render. A native renderer
    /// must reject this frame, never publish an incomplete secure interface.
    fn fail_frame(&mut self) {}

    fn clear(&mut self, color: Color);
    fn fill_rect(&mut self, rect: Rect, color: Color);
    fn draw_texture(&mut self, texture: &dyn Texture, target: Rect, alpha: f32);
    fn draw_texture_mapped(
        &mut self,
        texture: &dyn Texture,
        target: Rect,
        alpha: f32,
        mapping: &AffineTransform,
    );

    /// Draw only the parent pixels not guaranteed to be overwritten by
    /// an immediately following opaque surface. Returning false leaves the
    /// ordinary mapped draw to the caller.
    fn draw_covered_texture(
        &mut self,
        _: &dyn Texture,
        _: &dyn Texture,
        _: Rect,
        _: f32,
        _: &AffineTransform,
    ) -> bool {
        false
    }

    fn prepare_damage(&mut self, _: &Region, _: &[Rect]) {}
    /// Scene opt-in: only audited independent paints may split physical
    /// writes into distinct scissors. Other renderers remain conservative.
    fn prepare_scene_damage(&mut self, damage: &Region, samples: &[Rect], _: bool) {
        self.prepare_damage(damage, samples);
    }
    fn repaints(&self, _: Rect) -> bool {
        true
    }
    fn can_reuse_texture(&self, _: &dyn Texture) -> bool {
        true
    }
    /// An immediate backend's source cache is always valid. A deferred
    /// backend may reject a set whose producer was canceled or is outside
    /// this recording, without changing ordinary texture reuse policy.
    fn texture_cache_set_ready(&self, _: &TextureSet) -> bool {
        true
    }

    fn set_output_context(&mut self, context: OutputRenderContext) {
        self.state_mut().set_output_context(context);
    }
    fn draws_into(&self, logical: Rect) -> bool {
        self.state().draws_into(logical)
    }
    fn fill_rect_f(&mut self, rect: RectF, color: Color) {
        self.fill_rect(rect.to_enclosing_rect(), color);
    }
    fn draw_texture_f(&mut self, texture: &dyn Texture, target: RectF, alpha: f32) {
        self.draw_texture(texture, target.to_enclosing_rect(), alpha);
    }
    fn draw_cross_fade(
        &mut self,
        from: &dyn Texture,
        from_target: RectF,
        to: &dyn Texture,
        to_target: RectF,
        blend: f32,
        alpha: f32,
    ) {
        self.draw_texture_f(to, to_target, alpha);
        if blend < 1.0 {
            self.draw_texture_f(from, from_target, alpha * (1.0 - blend));
        }
    }
    fn draw_texture_transformed(
        &mut self,
        texture: &dyn Texture,
        target: RectF,
        transform: &AffineTransform,
        alpha: f32,
    ) {
        self.draw_texture_f(texture, transform.map_rect_f(target), alpha);
    }
    fn draw_texture_grid(
        &mut self,
        texture: &dyn Texture,
        points: &[PointF],
        columns: i32,
        rows: i32,
        alpha: f32,
    ) {
        if points.is_empty() || columns < 1 || rows < 1 {
            return;
        }
        let mut left = points[0].x;
        let mut right = left;
        let mut top = points[0].y;
        let mut bottom = top;
        for point in points {
            left = left.min(point.x);
            right = right.max(point.x);
            top = top.min(point.y);
            bottom = bottom.max(point.y);
        }
        self.draw_texture_f(texture, RectF::from_edges(left, top, right, bottom), alpha);
    }
    fn draw_texture_mapped_rects(
        &mut self,
        texture: &dyn Texture,
        rects: &[MappedRect],
        alpha: f32,
    ) {
        for rect in rects {
            self.draw_texture_mapped(
                texture,
                rect.target.to_enclosing_rect(),
                alpha,
                &rect.mapping,
            );
        }
    }
    fn push_rounded_clip(&mut self, shape: RoundedShape) {
        self.state_mut().rounded_clips.push(shape);
    }
    fn push_excluded_rounded_clip(&mut self, shape: RoundedShape) {
        self.push_rounded_clip(RoundedShape {
            excluded: true,
            ..shape
        });
    }
    fn pop_rounded_clip(&mut self) {
        self.state_mut().rounded_clips.pop();
    }
    fn draw_rounded_outline(&mut self, _: RoundedShape, _: Color, _: f64) {}

    /// Original virtual native nested render pass. Unsupported renderers
    /// return false without painting, so animation can draw directly.
    fn render_to_texture(
        &mut self,
        _texture: &mut Option<Box<dyn Texture>>,
        _bounds: Rect,
        _repaint: Rect,
        _paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> bool {
        false
    }
    fn render_to_image(
        &mut self,
        _size: Size,
        _paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> lawn_toolkit::ui::bitmap::Bitmap<'static> {
        lawn_toolkit::ui::bitmap::Bitmap::default()
    }
    /// A separate native capture owner is still required for screen capture.
    /// This path is only the existing internal minimized-window snapshot.
    fn animation_snapshot_available(&self) -> bool {
        true
    }
    fn animation_snapshot_texture_ready(
        &self,
        _texture: &dyn Texture,
        issuing_frame_only: bool,
    ) -> bool {
        !issuing_frame_only
    }
    fn snapshot_animation_texture(
        &mut self,
        texture: &dyn Texture,
        request: AnimationSnapshotRequest,
        _on_ready: AnimationSnapshotCallback,
    ) -> Option<AnimationSnapshot> {
        // Preserve the original synchronous EGL/mocks path, including the
        // exact body and previously selected texture LOD. The caller invokes
        // the returned bitmap callback only after releasing its cache borrow.
        let image = self.render_to_image(request.size, &mut |r| {
            r.push_rounded_clip(request.body);
            r.draw_texture_f(texture, request.target, 1.);
            r.pop_rounded_clip();
        });
        if image.is_null() {
            return None;
        }
        // The original caller restores source LOD before uploading the
        // immediate landing bitmap; that order remains at the caller.
        Some(AnimationSnapshot {
            immediate: Some(image),
            landing: None,
        })
    }
    fn enable_trilinear_filtering(&mut self, _texture: &dyn Texture) {}
    fn limit_mipmap_level(&mut self, _texture: &dyn Texture, _level: i32) {}
    fn create_owned_texture(
        &mut self,
        _size: Size,
        _pixels: &[u8],
        _stride: i32,
        _format: PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        None
    }
    /// Source renderer updateTexture for owned, validated CPU image data.
    fn update_owned_texture(
        &mut self,
        _texture: &dyn Texture,
        _pixels: &[u8],
        _stride: i32,
        _format: PixelFormat,
        _damage: &Region,
    ) -> bool {
        false
    }
    /// Paint the caster in an unclipped one-device-pixel coordinate system.
    fn render_shadow(
        &mut self,
        _size: Size,
        _lobes: &[ShadowLobe],
        _paint_caster: &mut dyn FnMut(&mut dyn Renderer),
    ) -> Option<Box<dyn Texture>> {
        None
    }

    fn keeps_backdrop(&self, _scope: u64, _owner: u64) -> bool {
        false
    }
    fn kept_backdrop_change(&self, _scope: u64, _owner: u64) -> Option<Rect> {
        None
    }
    fn begin_backdrop_pass(&mut self, _scope: u64, _kept: &[KeptBackdrop]) {}

    fn draw_background_blur(
        &mut self,
        _: Rect,
        _: i32,
        _: Rect,
        _: &GlassParams,
        _: &lawn_toolkit::ui::path::Path,
        _: u64,
    ) {
    }
    fn draw_background_blur_items(
        &mut self,
        _: Rect,
        _: &[BackdropItem],
        _: Rect,
        _: &GlassParams,
        _: u64,
    ) {
    }
    /// Original bounded fallback; native GLES overrides with a GPU-side wait.
    fn wait_fence(&mut self, fence: &SyncFence) -> bool {
        fence.wait(500)
    }

    /// Synchronous recording/CPU renderers need no persistent read pin.
    /// Native executors retain the image across every asynchronous sample.
    fn retain_gpu_sample(
        &mut self,
        _: &Rc<crate::compositor::dmabuf_buffer::PreparedSample>,
    ) -> bool {
        true
    }

    fn record_presentation(&mut self, content: Option<&Rc<PresentationContent>>, rect: Rect) {
        let size = self.viewport_size();
        self.state_mut()
            .record_presentation_for_output(size, content, rect);
    }
}

/// Original 16-entry LRU. A short-lived Rc snapshot allows callers to draw
/// with the same mutable renderer without aliasing its cache or duplicating GPU
/// ownership. The factory is invoked only on a miss, never while cache is borrowed.
pub fn cached_texture_set(
    renderer: &mut dyn Renderer,
    key: String,
    make: impl FnOnce(&mut dyn Renderer) -> Vec<Option<Box<dyn Texture>>>,
) -> TextureSet {
    let pos = renderer
        .state()
        .texture_cache
        .iter()
        .position(|(k, _)| *k == key);
    if let Some(i) = pos {
        let entry = renderer
            .state_mut()
            .texture_cache
            .remove(i)
            .expect("cache position");
        if renderer.texture_cache_set_ready(&entry.1) {
            let result = entry.1.clone();
            renderer.state_mut().texture_cache.push_front(entry);
            return result;
        }
        // No issuing command produced this set for the current recording.
        // Rebuild via the original owner rather than drawing an undefined image.
    }
    let textures: TextureSet = make(renderer)
        .into_iter()
        .map(|t| t.map(Rc::from))
        .collect();
    let ready = renderer.texture_cache_set_ready(&textures);
    let state = renderer.state_mut();
    state.texture_cache_misses += 1;
    if !ready {
        return textures;
    }
    if state.texture_cache.len() == TEXTURE_CACHE_LIMIT {
        state.texture_cache.pop_back();
    }
    state.texture_cache.push_front((key, textures.clone()));
    textures
}

/// The original renderer's SHM texture upload methods. Implementations must
/// consume the client-memory range synchronously while the SIGBUS guard is
/// held, and must not create Rust references into volatile client storage or
/// retain the pointer. The concrete native GLES backend uses this narrow
/// upload interface alongside Renderer.
#[allow(unsafe_code)]
pub trait TextureUploader {
    /// # Safety
    /// The pointer addresses at least len readable bytes for this call, in the
    /// described size/stride/format layout. The caller keeps the native SHM
    /// access guard and buffer claim alive; concurrent client writes remain
    /// possible.
    unsafe fn create_texture(
        &mut self,
        size: Size,
        pixels: *const u8,
        len: usize,
        stride: i32,
        format: PixelFormat,
    ) -> Option<Box<dyn Texture>>;
    /// # Safety
    /// Same memory and lifetime contract as create_texture. Return false if
    /// the existing texture is not owned/compatible; caller creates a new one.
    unsafe fn update_texture(
        &mut self,
        texture: &dyn Texture,
        pixels: *const u8,
        len: usize,
        stride: i32,
        format: PixelFormat,
        damage: &Region,
    ) -> bool;
}

/// Original nested BackdropPass. The renderer sees the pass scope during
/// draw commands; even an unwinding draw restores its former scope.
pub struct BackdropPass<'a> {
    renderer: &'a mut dyn Renderer,
    saved: u64,
    saved_cull: Option<CulledBodies>,
}
impl<'a> BackdropPass<'a> {
    pub fn new(renderer: &'a mut dyn Renderer, scope: u64, kept: &[KeptBackdrop]) -> Self {
        let state = renderer.state_mut();
        let saved = std::mem::replace(&mut state.backdrop_scope, scope);
        let saved_cull = state.culled_bodies.take();
        let pass = Self {
            renderer,
            saved,
            saved_cull,
        };
        pass.renderer.begin_backdrop_pass(scope, kept);
        pass
    }
    pub fn renderer(&mut self) -> &mut dyn Renderer {
        &mut *self.renderer
    }
    pub(crate) fn set_culled_bodies(&mut self, bodies: BTreeMap<u64, Rect>) {
        if bodies.is_empty() {
            return;
        }
        let state = self.renderer.state_mut();
        state.culled_bodies = Some(CulledBodies {
            scope: state.backdrop_scope,
            context: state.output_context.clone(),
            clip: state.paint_clip,
            bodies,
            used: Cell::new(false),
        });
    }
    pub(crate) fn used_body_culling(&self) -> bool {
        self.renderer
            .state()
            .culled_bodies
            .as_ref()
            .is_some_and(|proof| proof.used.get())
    }
}
impl Drop for BackdropPass<'_> {
    fn drop(&mut self) {
        let state = self.renderer.state_mut();
        state.backdrop_scope = self.saved;
        state.culled_bodies = self.saved_cull.take();
    }
}
