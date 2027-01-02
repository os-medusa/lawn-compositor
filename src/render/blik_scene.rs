//! Translate the existing Lawn scene paint contract to a Blik DisplayList.
//! No Vulkan commands, shaders, queues or memory pools live here.
//! Qualification of the initial SDR raster/SHM slice only. Unsupported
//! operations reject the entire recorded frame, not just a draw. Do not
//! install this as the native shell renderer before full scene parity.
#![allow(unsafe_code)]

use super::{
    blik_samples::{BlikImportedTexture, DrawSamples, FrameSamples},
    color_description::ColorDescription,
    color_transform::ColorTransform,
    foreign_storage::ForeignStorageClaims,
    glass::{BackdropItem, GlassParams},
    output_render_context::OutputRenderContext,
    raster_geometry::{NestedTextureGeometry, RasterGeometry, Vertex},
    renderer::{Color, RenderPaintState, RenderState, Renderer, ShadowLobe, TextureUploader},
    rounded_shape::RoundedShape,
    sync_fence::{FenceStatus, SyncFence},
    texture::{PixelFormat, Texture, TextureMetadata},
    vulkan_image::GuardedPixels,
};
use blik_runtime::{
    ClipCornerCurve, ClipOperation, ClipScope, Color as BlikColor, DisplayList, GpuTexture,
    ImageBrushSprite, LayerFrameGraph, LayerRenderBatch, MeshVertex, Quad, Rect as BlikRect,
    RoundedClip, RoundedClipCoverage, Sampling, SourceRect, SpriteKind, SpriteTransform,
    TextureFactory, TextureMesh, TextureSprite,
};
use lawn_toolkit::{
    base::{
        geometry::{PointF, Rect, RectF, Size},
        region::Region,
        transform::AffineTransform,
    },
    ui::{bitmap::Bitmap, path::Path},
};
use std::{
    io,
    rc::{Rc, Weak},
    sync::Arc,
};

// Bound retained primitive/texture owners just like the existing Vulkan
// recorder. Blik independently checks its own generated GPU workloads.
const MAX_RECORDED_DRAWS: usize = 16_384;

struct BlikTexture {
    gpu: GpuTexture,
    size: Size,
    format: PixelFormat,
    metadata: TextureMetadata,
    owner: Weak<()>,
    produced_in: Option<Weak<()>>,
    content: Option<RectF>,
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
    clip_run: Option<ClipRun>,
    mesh_vertices: usize,
    paint_origin: PointF,
    paint_size: Size,
    nested: Option<NestedPaint>,
    nested_depth: usize,
    graph_generation: Rc<()>,
    layers: LayerRenderBatch,
    draw_samples: DrawSamples,
    layer_samples: DrawSamples,
}

// Adjacent draws with the same mask stack share one painter range rather
// than allocating a new GPU clip stack per primitive.
struct ClipRun {
    start: usize,
    masks: Vec<(RoundedClip, RoundedClipCoverage)>,
}

struct NestedPaint {
    scissor: Rect,
    previous: Option<GpuTexture>,
}

/// A complete scene recording and its exact moved input owners. Dropping
/// it before submission rolls back unsubmitted sample preparations.
pub struct BlikRecordedFrame {
    pub(super) list: DisplayList,
    pub(super) samples: FrameSamples,
    layers: LayerRenderBatch,
    device: Arc<blik_runtime::context::Device>,
    context: OutputRenderContext,
}
impl BlikRecordedFrame {
    pub(super) fn take_graph(&mut self) -> io::Result<Option<LayerFrameGraph>> {
        if self.layers.staged_usage().0 == 0 {
            return Ok(None);
        }
        let list = std::mem::replace(&mut self.list, DisplayList::new(BlikColor::TRANSPARENT));
        let size = self.context.native_target_size;
        std::mem::take(&mut self.layers)
            .into_frame_graph(list, size.width as u32, size.height as u32)
            .map(Some)
            .map_err(io::Error::other)
    }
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
            clip_run: None,
            mesh_vertices: 0,
            paint_origin: PointF::default(),
            paint_size: Size::default(),
            nested: None,
            nested_depth: 0,
            graph_generation: Rc::new(()),
            layers: LayerRenderBatch::new(),
            draw_samples: DrawSamples::default(),
            layer_samples: DrawSamples::default(),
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
    /// Require an exact SDR viewport and qualified physical raster edges.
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
        let (logical_width, logical_height) = if matches!(context.transform, 1 | 3) {
            (viewport.height(), viewport.width())
        } else {
            (viewport.width(), viewport.height())
        };
        if (!native && context.frame != 0)
            || !matches!(context.transform, 0..=3)
            || context.has_hdr_content
            || context.color_mode != OutputColorMode::Sdr
            || size.is_empty()
            || viewport.is_empty()
            || !scale.is_finite()
            || scale < 1.0
            || f64::from(logical_width) * scale != f64::from(size.width)
            || f64::from(logical_height) * scale != f64::from(size.height)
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
        self.clip_run = None;
        self.mesh_vertices = 0;
        self.paint_origin = PointF::new(f64::from(viewport.x()), f64::from(viewport.y()));
        self.paint_size = size;
        self.nested = None;
        self.nested_depth = 0;
        self.graph_generation = Rc::new(());
        self.layers = LayerRenderBatch::new();
        self.draw_samples = DrawSamples::default();
        self.layer_samples = DrawSamples::default();
        self.list = Some(DisplayList::new(BlikColor::TRANSPARENT));
        Ok(())
    }

    /// The ordinary list path cannot discard live input-owner obligations.
    pub fn finish(&mut self) -> io::Result<DisplayList> {
        let recorded = self.finish_recorded()?;
        if !recorded.samples.is_empty() || recorded.layers.staged_usage().0 != 0 {
            return Err(io::Error::other(
                "external samples or nested layers require a recorded output submission",
            ));
        }
        Ok(recorded.list)
    }

    /// Transfer the sample owners and the paint together, or roll back
    /// every never-submitted input on a failed recording.
    pub fn finish_recorded(&mut self) -> io::Result<BlikRecordedFrame> {
        let _ = self.valid();
        self.flush_clip_run();
        let list = self
            .list
            .take()
            .ok_or_else(|| io::Error::other("no Blik recording"))?;
        let mut samples = std::mem::take(&mut self.samples);
        let mut uses = std::mem::take(&mut self.layer_samples);
        uses.append(std::mem::take(&mut self.draw_samples));
        samples.prune_unused(&uses);
        let layers = std::mem::take(&mut self.layers);
        self.graph_generation = Rc::new(());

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
            layers,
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
        self.clip_run = None;
        self.mesh_vertices = 0;
        self.layers = LayerRenderBatch::new();
        self.graph_generation = Rc::new(());
        self.draw_samples = DrawSamples::default();
        self.layer_samples = DrawSamples::default();
        self.nested = None;
        self.nested_depth = 0;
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

    fn device_point(
        context: &OutputRenderContext,
        origin: PointF,
        size: Size,
        logical: PointF,
    ) -> PointF {
        let x = (logical.x - origin.x) * context.scale;
        let y = (logical.y - origin.y) * context.scale;
        let w = f64::from(size.width);
        let h = f64::from(size.height);
        match context.transform {
            1 => PointF::new(y, h - x),
            2 => PointF::new(w - x, h - y),
            3 => PointF::new(w - y, x),
            _ => PointF::new(x, y),
        }
    }

    // For axis-aligned hard primitives, match the existing source raster
    // convention by selecting the exact integer cells covered at pixel centers.
    // The existing Vulkan path rounds NDC to f32 before raster quantization;
    // preserve that step and its bottom-inclusive horizontal tie rule.
    fn covered_rect(&mut self, logical: RectF) -> Option<BlikRect> {
        let context = self.context.as_ref()?;
        let size = self.paint_size;
        let a = Self::device_point(
            context,
            self.paint_origin,
            self.paint_size,
            logical.top_left(),
        );
        let b = Self::device_point(
            context,
            self.paint_origin,
            self.paint_size,
            logical.bottom_right(),
        );
        let width = f64::from(size.width);
        let height = f64::from(size.height);
        let grid = 2f64.powi(
            self.factory
                .device()
                .raster_subpixel_precision_bits()
                .clamp(4, 24) as i32,
        );
        let snap = |v: f64, extent: f64| {
            let ndc = (2. * v / extent - 1.) as f32;
            let physical = (f64::from(ndc) + 1.) * extent * 0.5;
            (physical * grid).round() / grid
        };
        if [(a.x, width), (a.y, height), (b.x, width), (b.y, height)]
            .iter()
            .any(|(v, extent)| !((2. * v / extent - 1.) as f32).is_finite())
        {
            self.fail("nonfinite Blik raster edge");
            return None;
        }
        let x0 = (snap(a.x.min(b.x), width) - 0.5).ceil().clamp(0., width);
        let x1 = (snap(a.x.max(b.x), width) - 0.5).ceil().clamp(0., width);
        let y0 = ((snap(a.y.min(b.y), height) - 0.5).floor() + 1.).clamp(0., height);
        let y1 = ((snap(a.y.max(b.y), height) - 0.5).floor() + 1.).clamp(0., height);
        let rect = BlikRect::new(x0 as f32, y0 as f32, (x1 - x0) as f32, (y1 - y0) as f32);
        if rect.validate().is_err() {
            self.fail("invalid Blik raster geometry");
            return None;
        }
        Some(rect)
    }

    fn device_rect(&mut self, logical: RectF) -> Option<BlikRect> {
        let context = self.context.as_ref()?;
        let a = Self::device_point(
            context,
            self.paint_origin,
            self.paint_size,
            logical.top_left(),
        );
        let b = Self::device_point(
            context,
            self.paint_origin,
            self.paint_size,
            logical.bottom_right(),
        );
        if [a.x, a.y, b.x, b.y].iter().any(|v| !v.is_finite()) {
            self.fail("nonfinite Blik raster edge");
            return None;
        }
        let edges = [a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y)];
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
        if let Some(nested) = &self.nested {
            let r = nested.scissor;
            return Some(BlikRect::new(
                r.x() as f32,
                r.y() as f32,
                r.width() as f32,
                r.height() as f32,
            ));
        }
        let size = self.viewport_size();
        let mut clip = BlikRect::new(0., 0., size.width as f32, size.height as f32);
        if let Some(logical) = self.state.paint_clip {
            clip = clip.intersection(self.device_rect(RectF::from(logical))?)?;
        }
        Some(clip)
    }

    fn flush_clip_run(&mut self) {
        let Some(run) = self.clip_run.take() else {
            return;
        };
        let Some(list) = self.list.as_mut() else {
            self.fail("missing Blik clip run target");
            return;
        };
        let end = list.draws.len();
        for (shape, coverage) in run.masks {
            if list
                .add_clip_scope(ClipScope::new(run.start..end, shape).with_coverage(coverage))
                .is_err()
            {
                self.fail("invalid Blik clip run");
                return;
            }
        }
    }

    fn update_clip_run(&mut self, outline: Option<(RoundedShape, f64)>) -> bool {
        let context = self.context.as_ref().unwrap();
        let curve = if super::rounded_shape::continuous_corners() {
            ClipCornerCurve::CubicSuperellipse
        } else {
            ClipCornerCurve::Ellipse
        };
        let mut masks = Vec::new();
        if self.state.rounded_clips().len() > 16 {
            self.fail("Blik rounded clip stack overflow");
            return false;
        }
        let ordinary_masks = self.state.rounded_clips().iter().copied().map(|shape| {
            (
                shape,
                if shape.excluded {
                    ClipOperation::Outside
                } else {
                    ClipOperation::Inside
                },
            )
        });
        let outline_mask = outline.map(|(shape, width)| {
            (
                shape,
                ClipOperation::Outline {
                    width: width as f32,
                },
            )
        });
        for (shape, operation) in ordinary_masks.chain(outline_mask) {
            if shape.bounds.is_empty() && matches!(operation, ClipOperation::Outside) {
                continue;
            }
            let p = Self::device_point(
                context,
                self.paint_origin,
                self.paint_size,
                shape.bounds.top_left(),
            );
            let q = Self::device_point(
                context,
                self.paint_origin,
                self.paint_size,
                shape.bounds.bottom_right(),
            );
            let mut rx = shape.radius * shape.radius_scale.width * context.scale;
            let mut ry = shape.radius * shape.radius_scale.height * context.scale;
            if matches!(context.transform, 1 | 3) {
                std::mem::swap(&mut rx, &mut ry);
            }
            if [p.x, p.y, q.x, q.y, rx, ry].iter().any(|v| !v.is_finite()) {
                self.fail("nonfinite Blik analytic mask");
                return false;
            }
            let rounded = RoundedClip::new(
                BlikRect::new(
                    p.x.min(q.x) as f32,
                    p.y.min(q.y) as f32,
                    (p.x - q.x).abs() as f32,
                    (p.y - q.y).abs() as f32,
                ),
                [rx as f32; 4],
                [ry as f32; 4],
            );
            let coverage = RoundedClipCoverage::Analytic { curve, operation };
            if shape.bounds.is_empty()
                || ClipScope::new(0..0, rounded)
                    .with_coverage(coverage)
                    .validate(0)
                    .is_err()
            {
                self.fail("invalid Blik analytic mask");
                return false;
            }
            masks.push((rounded, coverage));
        }
        if self.clip_run.as_ref().is_some_and(|run| run.masks == masks) {
            return true;
        }
        self.flush_clip_run();
        if !masks.is_empty() {
            self.clip_run = Some(ClipRun {
                start: self.list.as_ref().unwrap().draws.len(),
                masks,
            });
        }
        self.failure.is_none()
    }

    fn record_fill(&mut self, rect: RectF, color: Color, outline: Option<(RoundedShape, f64)>) {
        if !self.valid() || rect.is_empty() {
            return;
        }
        let Some(bounds) = self.covered_rect(rect) else {
            return;
        };
        if bounds.is_empty() {
            return;
        }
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
        if !self.update_clip_run(outline) {
            return;
        }
        self.paint_started = true;
        self.list
            .as_mut()
            .unwrap()
            .push_quad(Quad::new(bounds, color).with_clip(clip));
    }

    fn color(&mut self, color: Color) -> Option<BlikColor> {
        let converted = BlikColor::rgba(color.r, color.g, color.b, color.a);
        if converted.validate().is_err() {
            self.fail("invalid Blik color");
            return None;
        }
        Some(converted)
    }

    fn content_mapping(&self, texture: &dyn Texture) -> AffineTransform {
        let Some(local) = texture.downcast_ref::<BlikTexture>() else {
            return AffineTransform::default();
        };
        let Some(content) = local.content else {
            return AffineTransform::default();
        };
        let w = f64::from(local.size.width);
        let h = f64::from(local.size.height);
        AffineTransform::new(
            content.width() / w,
            0.,
            0.,
            content.height() / h,
            content.x() / w,
            content.y() / h,
        )
    }

    fn texture_for_draw(&mut self, texture: &dyn Texture, alpha: f32) -> Option<GpuTexture> {
        let gpu = if let Some(local) = texture.downcast_ref::<BlikTexture>() {
            if !self.can_reuse_texture(texture) {
                self.fail("stale or foreign Blik texture owner");
                return None;
            }
            local.gpu.clone()
        } else if let Some(imported) = texture.downcast_ref::<BlikImportedTexture>() {
            let Some(gpu) = self.samples.texture(imported) else {
                self.fail("imported texture without exact prepared sample lease");
                return None;
            };
            gpu
        } else {
            self.fail("foreign or unqualified sample texture");
            return None;
        };
        if !self.factory.owns(&gpu)
            || !alpha.is_finite()
            || !(0.0..=1.0).contains(&alpha)
            || (texture.format().has_alpha() && texture.metadata().content_opaque.get())
        {
            self.fail("unsupported Blik texture/alpha semantics");
            return None;
        }
        Some(gpu)
    }

    fn raster_geometry(&self) -> Option<RasterGeometry> {
        let c = self.context.as_ref()?;
        Some(RasterGeometry {
            origin: self.paint_origin,
            scale: c.scale,
            transform: c.transform,
            size: self.paint_size,
            precision_bits: self.factory.device().raster_subpixel_precision_bits(),
        })
    }

    fn record_mesh(&mut self, texture: &dyn Texture, vertices: &[Vertex], alpha: f32) {
        if !self.valid() || vertices.is_empty() {
            return;
        }
        let Some(total) = self
            .mesh_vertices
            .checked_add(vertices.len())
            .filter(|n| *n <= TextureMesh::MAX_VERTICES)
        else {
            self.fail("Blik recording mesh vertex budget");
            return;
        };
        let Some(gpu) = self.texture_for_draw(texture, alpha) else {
            return;
        };
        let Some(clip) = self.device_clip() else {
            return;
        };
        let size = self.viewport_size();
        let vertices = vertices
            .iter()
            .map(|v| {
                MeshVertex::new(
                    [
                        (f64::from(v[0]) + 1.) * f64::from(size.width) * 0.5,
                        (f64::from(v[1]) + 1.) * f64::from(size.height) * 0.5,
                    ],
                    [v[2], v[3]],
                )
            })
            .collect();
        let Ok(mesh) = TextureMesh::new(gpu, vertices) else {
            self.fail("invalid Blik texture mesh");
            return;
        };
        if self.list.as_ref().unwrap().draws.len() >= MAX_RECORDED_DRAWS {
            self.fail("Blik recording draw budget");
            return;
        }
        if !self.update_clip_run(None) {
            return;
        }
        self.paint_started = true;
        self.mesh_vertices = total;
        self.list.as_mut().unwrap().push_texture_mesh(
            mesh.with_clip(clip)
                .with_tint(BlikColor::rgba(1., 1., 1., alpha)),
        );
        if let Some(imported) = texture.downcast_ref::<BlikImportedTexture>() {
            self.draw_samples.mark_drawn(imported);
        }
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
        let Some(gpu) = self.texture_for_draw(texture, alpha) else {
            return;
        };
        // A Wayland buffer transform and viewport crop define an axis
        // permutation in normalized texture coordinates. Sample the *whole*
        // image, not a clamped atlas tile, preserving linear filter neighbors.
        let diagonal = mapping.m12() == 0.
            && mapping.m21() == 0.
            && mapping.m11() != 0.
            && mapping.m22() != 0.;
        let swapped = mapping.m11() == 0.
            && mapping.m22() == 0.
            && mapping.m12() != 0.
            && mapping.m21() != 0.;
        if !diagonal && !swapped {
            let Some(vertices) = self
                .raster_geometry()
                .and_then(|g| g.quad(target, &AffineTransform::default(), mapping))
            else {
                self.fail("invalid Blik mapped geometry");
                return;
            };
            self.record_mesh(texture, &vertices, alpha);
            return;
        }
        let w = f64::from(texture.size().width);
        let h = f64::from(texture.size().height);
        let texel = |x, y| {
            let p = mapping.map(PointF::new(x, y));
            PointF::new(p.x * w, p.y * h)
        };
        let [s0, s1, s2, s3] = [texel(0., 0.), texel(1., 0.), texel(0., 1.), texel(1., 1.)];
        if [s0, s1, s2, s3]
            .iter()
            .any(|p| !p.x.is_finite() || !p.y.is_finite())
        {
            self.fail("invalid Blik texture crop");
            return;
        }
        let Some(coverage) = self.covered_rect(target) else {
            return;
        };
        if coverage.is_empty() {
            return;
        }
        let Some(clip) = self
            .device_clip()
            .and_then(|clip| clip.intersection(coverage))
        else {
            return;
        };
        let context = self.context.as_ref().unwrap();
        let d0 = Self::device_point(
            context,
            self.paint_origin,
            self.paint_size,
            target.top_left(),
        );
        let d1 = Self::device_point(
            context,
            self.paint_origin,
            self.paint_size,
            target.top_right(),
        );
        let d2 = Self::device_point(
            context,
            self.paint_origin,
            self.paint_size,
            target.bottom_left(),
        );
        let sx = s1 - s0;
        let sy = s2 - s0;
        let dx = d1 - d0;
        let dy = d2 - d0;
        let det = sx.x * sy.y - sx.y * sy.x;
        let a = (dx.x * sy.y - dy.x * sx.y) / det;
        let b = (dy.x * sx.x - dx.x * sy.x) / det;
        let c = (dx.y * sy.y - dy.y * sx.y) / det;
        let d = (dy.y * sx.x - dx.y * sy.x) / det;
        let tx = d0.x - a * s0.x - b * s0.y;
        let ty = d0.y - c * s0.x - d * s0.y;
        // The geometry may extend to enclosing integer pixel cells, but
        // sampling remains the original affine plane. Pad is the full-image
        // sampler's edge behavior, including an expanded crop outside [0,1].
        let determinant = a * d - b * c;
        let inverse = |x: f64, y: f64| {
            let x = x - tx;
            let y = y - ty;
            PointF::new((d * x - b * y) / determinant, (a * y - c * x) / determinant)
        };
        let first = inverse(f64::from(clip.x), f64::from(clip.y));
        let last = inverse(
            f64::from(clip.x) + f64::from(clip.width),
            f64::from(clip.y) + f64::from(clip.height),
        );
        let texel_bounds = BlikRect::new(
            first.x.min(last.x) as f32,
            first.y.min(last.y) as f32,
            (first.x - last.x).abs() as f32,
            (first.y - last.y).abs() as f32,
        );
        let sprite = ImageBrushSprite::new(
            gpu,
            texel_bounds,
            SpriteTransform::new(
                [[a as f32, b as f32], [c as f32, d as f32]],
                [tx as f32, ty as f32],
            ),
        )
        .with_clip(clip)
        .with_tint(BlikColor::rgba(1., 1., 1., alpha));
        if sprite.validate().is_err() {
            self.fail("invalid Blik affine brush");
            return;
        }
        if self.list.as_ref().unwrap().draws.len() >= MAX_RECORDED_DRAWS {
            self.fail("Blik recording draw budget");
            return;
        }
        if !self.update_clip_run(None) {
            return;
        }
        self.paint_started = true;
        self.list.as_mut().unwrap().push_image_brush(sprite);
        if let Some(imported) = texture.downcast_ref::<BlikImportedTexture>() {
            self.draw_samples.mark_drawn(imported);
        }
    }

    fn stage_effect_layer(
        &mut self,
        list: DisplayList,
        size: Size,
        retained: bool,
    ) -> Option<GpuTexture> {
        if size.is_empty() {
            self.fail("invalid Blik effect extent");
            return None;
        }
        let result = if retained {
            self.layers
                .push_retained_on(&self.factory, list, size.width as u32, size.height as u32)
        } else {
            self.layers
                .push_on(&self.factory, list, size.width as u32, size.height as u32)
        };
        match result {
            Ok(gpu) => Some(gpu),
            Err(_) => {
                self.fail("Blik effect layer allocation or budget");
                None
            }
        }
    }

    fn shadow_graph(
        &mut self,
        size: Size,
        lobes: &[ShadowLobe],
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> Option<Box<dyn Texture>> {
        if !self.valid() || self.nested_depth >= 16 {
            self.fail("Blik shadow pass unavailable");
            return None;
        }
        let full = Rect::from(size);
        let geometry = NestedTextureGeometry::new(full, PointF::default(), 1.)?;
        let mut guard = NestedPaintGuard::new(self, &geometry, full, full, None, true);
        guard.renderer.clear(Color {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 0.,
        });
        paint(guard.renderer);
        let caster = guard.finish(&geometry, false);
        drop(guard);
        let caster = caster?;
        let caster = caster.downcast_ref::<BlikTexture>()?.gpu.clone();
        let mut levels = vec![caster.clone()];
        let mut blurred = Vec::new();
        for lobe in lobes {
            let (level, factor, sigma) = match lobe.raster_level() {
                Ok(Some(plan)) => plan,
                Ok(None) => continue,
                Err(reason) => {
                    self.fail(reason);
                    return None;
                }
            };
            if !(0.0..=1.0).contains(&lobe.opacity) {
                self.fail("invalid Blik shadow opacity");
                return None;
            }
            while levels.len() <= level {
                let source = levels.last().unwrap();
                let (w, h) = source.extent();
                let half = Size::new(w.div_ceil(2) as i32, h.div_ceil(2) as i32);
                let sx = 2. * half.width as f32 / w as f32;
                let sy = 2. * half.height as f32 / h as f32;
                // Match the old odd-extent downsample, including its
                // bottom-aligned source mapping and whole-image padding.
                let positions = [
                    [0., 0.],
                    [f64::from(half.width), 0.],
                    [0., f64::from(half.height)],
                    [f64::from(half.width), f64::from(half.height)],
                ];
                let uv = [[0., 1. - sy], [sx, 1. - sy], [0., 1.], [sx, 1.]];
                let mesh = TextureMesh::new(
                    source.clone(),
                    [0, 1, 2, 2, 1, 3]
                        .map(|i| MeshVertex::new(positions[i], uv[i]))
                        .to_vec(),
                )
                .ok()?;
                let mut list = DisplayList::new(BlikColor::TRANSPARENT);
                list.push_texture_mesh(mesh);
                levels.push(self.stage_effect_layer(list, half, false)?);
            }
            let source = &levels[level];
            let (w, h) = source.extent();
            // A zero-radius filter is an identity: avoid separate copies.
            let vertical = if sigma == 0. {
                source.clone()
            } else {
                let material = match self.layers.prepare_gaussian_on(
                    &self.factory,
                    source,
                    SourceRect::new(0, 0, w, h),
                    [0., 0.],
                    sigma,
                ) {
                    Ok(m) => m,
                    Err(_) => {
                        self.fail("Blik Gaussian shadow plan");
                        return None;
                    }
                };
                let mut list = DisplayList::new(BlikColor::TRANSPARENT);
                list.push_material(material);
                self.stage_effect_layer(list, Size::new(w as i32, h as i32), false)?
            };
            blurred.push((vertical, factor, *lobe));
        }
        let mut list = DisplayList::new(BlikColor::TRANSPARENT);
        for (texture, factor, lobe) in blurred {
            let (w, h) = texture.extent();
            let (width, height) = (
                f64::from(w) * f64::from(factor),
                f64::from(h) * f64::from(factor),
            );
            let rect = BlikRect::new(
                lobe.offset.x as f32,
                (f64::from(size.height) + f64::from(lobe.offset.y) - height) as f32,
                width as f32,
                height as f32,
            );
            list.push_texture(TextureSprite::new(texture, rect).with_tint(BlikColor::rgba(
                1.,
                1.,
                1.,
                lobe.opacity,
            )));
        }
        list.draws
            .push(blik_runtime::Draw::DestinationOutLayer(caster));
        let gpu = self.stage_effect_layer(list, size, true)?;
        self.paint_started = true;
        Some(Box::new(BlikTexture {
            gpu,
            size,
            format: PixelFormat::Rgba8888,
            metadata: TextureMetadata::default(),
            owner: self.state.identity(),
            produced_in: Some(Rc::downgrade(&self.graph_generation)),
            content: Some(RectF::from(full)),
        }))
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
            owner: self.state.identity(),
            produced_in: None,
            content: None,
        };
        texture.metadata.content_opaque.set(!format.has_alpha());
        Some(Box::new(texture))
    }
}

/// Scoped child paint: preserves the actual recorder/cache owner while
/// restoring the parent context, masks and ordered list even on unwind.
struct NestedPaintGuard<'a> {
    renderer: &'a mut BlikSceneRecorder,
    state: RenderPaintState,
    parent_list: Option<DisplayList>,
    parent_context: Option<OutputRenderContext>,
    parent_origin: PointF,
    parent_size: Size,
    parent_nested: Option<NestedPaint>,
    parent_depth: usize,
    parent_clips: Option<ClipRun>,
    parent_samples: DrawSamples,
    parent_mesh_vertices: usize,
    parent_painted: bool,
    physical: bool,
    completed: bool,
}
impl<'a> NestedPaintGuard<'a> {
    fn new(
        renderer: &'a mut BlikSceneRecorder,
        geometry: &NestedTextureGeometry,
        clip: Rect,
        scissor: Rect,
        previous: Option<GpuTexture>,
        physical: bool,
    ) -> Self {
        let state = RenderPaintState::take(&mut renderer.state);
        let parent_list = renderer.list.take();
        let parent_context = renderer.context.take();
        let parent_origin = renderer.paint_origin;
        let parent_size = renderer.paint_size;
        let parent_nested = renderer.nested.take();
        let parent_depth = renderer.nested_depth;
        let parent_clips = renderer.clip_run.take();
        let parent_samples = std::mem::take(&mut renderer.draw_samples);
        let parent_mesh_vertices = renderer.mesh_vertices;
        let parent_painted = renderer.paint_started;
        let mut output = parent_context.as_ref().expect("validated parent").clone();
        output.transform = 0;
        if physical {
            output.scale = 1.;
            output.logical_viewport = Rect::from(geometry.size);
            output.native_target_size = geometry.size;
            output.native_content_rect = Rect::from(geometry.size);
            renderer.state.replace_rounded_clips(Vec::new());
        }
        renderer.state.set_output_context(output.clone());
        renderer
            .state
            .set_source_color_description(ColorDescription::default());
        renderer.state.paint_clip = Some(clip);
        renderer.state.auth_ui_painted = false;
        renderer.context = Some(output);
        renderer.paint_origin = geometry.origin;
        renderer.paint_size = geometry.size;
        renderer.nested = Some(NestedPaint { scissor, previous });
        renderer.nested_depth = parent_depth + 1;
        renderer.list = Some(DisplayList::new(BlikColor::TRANSPARENT));
        renderer.mesh_vertices = 0;
        renderer.paint_started = false;
        Self {
            renderer,
            state,
            parent_list,
            parent_context,
            parent_origin,
            parent_size,
            parent_nested,
            parent_depth,
            parent_clips,
            parent_samples,
            parent_mesh_vertices,
            parent_painted,
            physical,
            completed: false,
        }
    }
    fn finish(
        &mut self,
        geometry: &NestedTextureGeometry,
        retain: bool,
    ) -> Option<Box<dyn Texture>> {
        let expected = if self.physical {
            &[][..]
        } else {
            self.state.rounded.as_slice()
        };
        if !self.renderer.valid()
            || self.renderer.state.auth_ui_painted
            || self.renderer.state.rounded_clips() != expected
        {
            self.renderer
                .fail("invalid or unbalanced Blik nested paint");
            return None;
        }
        self.renderer.flush_clip_run();
        if self.renderer.failure.is_some() {
            return None;
        }
        let Some(list) = self.renderer.list.take() else {
            self.renderer.fail("missing Blik child paint");
            return None;
        };
        let result = if retain {
            self.renderer.layers.push_retained_on(
                &self.renderer.factory,
                list,
                geometry.size.width as u32,
                geometry.size.height as u32,
            )
        } else {
            self.renderer.layers.push_on(
                &self.renderer.factory,
                list,
                geometry.size.width as u32,
                geometry.size.height as u32,
            )
        };
        let Ok(gpu) = result else {
            self.renderer.fail("Blik nested layer allocation or budget");
            return None;
        };
        self.renderer
            .layer_samples
            .append(std::mem::take(&mut self.renderer.draw_samples));
        self.completed = true;
        Some(Box::new(BlikTexture {
            gpu,
            size: geometry.size,
            format: PixelFormat::Rgba8888,
            metadata: TextureMetadata::default(),
            owner: self.renderer.state.identity(),
            produced_in: Some(Rc::downgrade(&self.renderer.graph_generation)),
            content: Some(geometry.content),
        }))
    }
}
impl Drop for NestedPaintGuard<'_> {
    fn drop(&mut self) {
        if !self.completed {
            self.renderer.fail("Blik nested pass aborted");
        }
        self.renderer.list = self.parent_list.take();
        self.renderer.context = self.parent_context.take();
        self.renderer.paint_origin = self.parent_origin;
        self.renderer.paint_size = self.parent_size;
        self.renderer.nested = self.parent_nested.take();
        self.renderer.nested_depth = self.parent_depth;
        self.renderer.clip_run = self.parent_clips.take();
        self.renderer.draw_samples = std::mem::take(&mut self.parent_samples);
        self.renderer.mesh_vertices = self.parent_mesh_vertices;
        self.renderer.paint_started = self.parent_painted || self.completed;
        self.state.restore(&mut self.renderer.state);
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
        if self.context.is_some() {
            self.paint_size
        } else {
            Size::default()
        }
    }
    fn fail_frame(&mut self) {
        self.fail("Lawn scene failed");
    }
    fn clear(&mut self, color: Color) {
        if !self.valid() {
            return;
        }
        if self.nested.is_none()
            && (!self.state.rounded_clips().is_empty() || self.state.paint_clip.is_some())
        {
            self.fail("clipped clear not qualified");
            return;
        }
        if let Some(color) = self.color(color) {
            self.paint_started = true;
            let mut list = DisplayList::new(color);
            if let Some(nested) = &self.nested {
                if let Some(previous) = &nested.previous {
                    // Exact unchanged pixels are copied by integer-nearest
                    // sprite draws into transparent backing. Only the repair
                    // scissor receives the clear and newly painted contents.
                    list = DisplayList::new(BlikColor::TRANSPARENT);
                    let r = nested.scissor;
                    let w = self.paint_size.width;
                    let h = self.paint_size.height;
                    for outside in [
                        Rect::from_edges(0, 0, w, r.top()),
                        Rect::from_edges(0, r.bottom(), w, h),
                        Rect::from_edges(0, r.top(), r.left(), r.bottom()),
                        Rect::from_edges(r.right(), r.top(), w, r.bottom()),
                    ] {
                        if !outside.is_empty() {
                            list.push_texture(
                                TextureSprite::new(
                                    previous.clone(),
                                    BlikRect::new(
                                        outside.x() as f32,
                                        outside.y() as f32,
                                        outside.width() as f32,
                                        outside.height() as f32,
                                    ),
                                )
                                .with_source(SourceRect::new(
                                    outside.x() as u32,
                                    outside.y() as u32,
                                    outside.width() as u32,
                                    outside.height() as u32,
                                ))
                                .with_sampling(Sampling::Nearest),
                            );
                        }
                    }
                    list.push_quad(Quad::new(
                        BlikRect::new(
                            r.x() as f32,
                            r.y() as f32,
                            r.width() as f32,
                            r.height() as f32,
                        ),
                        color,
                    ));
                }
            }
            self.list = Some(list);
            self.clip_run = None;
            self.mesh_vertices = 0;
            self.draw_samples = DrawSamples::default();
        }
    }
    fn fill_rect(&mut self, rect: Rect, color: Color) {
        self.fill_rect_f(RectF::from(rect), color);
    }
    fn fill_rect_f(&mut self, rect: RectF, color: Color) {
        self.record_fill(rect, color, None);
    }
    fn draw_texture(&mut self, texture: &dyn Texture, target: Rect, alpha: f32) {
        self.draw_texture_f(texture, RectF::from(target), alpha);
    }
    fn draw_texture_f(&mut self, texture: &dyn Texture, target: RectF, alpha: f32) {
        self.record_texture(texture, target, alpha, &self.content_mapping(texture));
    }
    fn draw_texture_mapped(
        &mut self,
        texture: &dyn Texture,
        target: Rect,
        alpha: f32,
        mapping: &AffineTransform,
    ) {
        let (target, mapping) =
            self.state
                .align_texture_draw(texture.size(), RectF::from(target), mapping);
        self.record_texture(texture, target, alpha, &mapping);
    }
    fn draw_texture_mapped_rects(
        &mut self,
        texture: &dyn Texture,
        rects: &[super::renderer::MappedRect],
        alpha: f32,
    ) {
        for rect in rects {
            let (target, mapping) =
                self.state
                    .align_texture_draw(texture.size(), rect.target, &rect.mapping);
            self.record_texture(texture, target, alpha, &mapping);
        }
    }
    fn draw_texture_transformed(
        &mut self,
        texture: &dyn Texture,
        target: RectF,
        transform: &AffineTransform,
        alpha: f32,
    ) {
        if !self.valid() || target.is_empty() {
            return;
        }
        if *transform == AffineTransform::default() {
            self.draw_texture_f(texture, target, alpha);
            return;
        }
        let Some(vertices) = self
            .raster_geometry()
            .and_then(|g| g.quad(target, transform, &self.content_mapping(texture)))
        else {
            self.fail("invalid Blik transformed geometry");
            return;
        };
        self.record_mesh(texture, &vertices, alpha);
    }
    fn draw_texture_grid(
        &mut self,
        texture: &dyn Texture,
        points: &[PointF],
        columns: i32,
        rows: i32,
        alpha: f32,
    ) {
        if !self.valid() || columns < 1 || rows < 1 {
            return;
        }
        let (columns, rows) = (columns as usize, rows as usize);
        let Some(count) = (columns + 1)
            .checked_mul(rows + 1)
            .filter(|n| *n == points.len())
        else {
            return;
        };
        if !alpha.is_finite() || points.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
            self.fail("nonfinite Blik texture grid");
            return;
        }
        if count > u16::MAX as usize {
            // Preserve the existing out-of-index-range source contract only.
            let (mut left, mut right, mut top, mut bottom) =
                (points[0].x, points[0].x, points[0].y, points[0].y);
            for p in points {
                left = left.min(p.x);
                right = right.max(p.x);
                top = top.min(p.y);
                bottom = bottom.max(p.y);
            }
            self.draw_texture_f(texture, RectF::from_edges(left, top, right, bottom), alpha);
            return;
        }
        if columns
            .checked_mul(rows)
            .and_then(|n| n.checked_mul(6))
            .and_then(|n| n.checked_add(self.mesh_vertices))
            .is_none_or(|n| n > TextureMesh::MAX_VERTICES)
        {
            self.fail("Blik grid vertex budget");
            return;
        }
        let Some(vertices) = self
            .raster_geometry()
            .and_then(|g| g.grid(points, columns, rows, &self.content_mapping(texture), false))
        else {
            self.fail("invalid Blik texture grid");
            return;
        };
        self.record_mesh(texture, &vertices, alpha);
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
    fn draw_rounded_outline(&mut self, shape: RoundedShape, color: Color, width: f64) {
        if !self.valid() || width <= 0. {
            return;
        }
        if !width.is_finite() || shape.bounds.is_empty() {
            self.fail("invalid Blik rounded outline");
            return;
        }
        for rect in
            super::rounded_shape::outline_fringe_rects(shape, width, self.state.raster_scale())
        {
            self.record_fill(rect, color, Some((shape, width)));
        }
    }
    fn render_to_texture(
        &mut self,
        texture: &mut Option<Box<dyn Texture>>,
        bounds: Rect,
        repaint: Rect,
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> bool {
        if !self.valid() || self.nested_depth >= 16 {
            self.fail("Blik nested paint unavailable or too deep");
            return false;
        }
        let origin = self.state.output_context().logical_viewport.top_left();
        let Some(geometry) = NestedTextureGeometry::new(
            bounds,
            PointF::new(f64::from(origin.x), f64::from(origin.y)),
            self.state.raster_scale(),
        ) else {
            self.fail("invalid Blik nested texture geometry");
            return false;
        };
        let mut scissor = Rect::from(geometry.size);
        let mut previous = None;
        if !repaint.is_empty()
            && let Some(old) = texture
                .as_deref()
                .and_then(|t| t.downcast_ref::<BlikTexture>())
            && old.content.is_some()
            && old.size == geometry.size
            && self.can_reuse_texture(old)
        {
            let partial = geometry.repaint_scissor(repaint);
            if !partial.is_empty() && partial != scissor {
                scissor = partial;
                previous = Some(old.gpu.clone());
            }
        }
        let clip = if previous.is_none() {
            bounds
        } else {
            bounds.intersected(repaint.adjusted(-1, -1, 1, 1))
        };
        let mut guard = NestedPaintGuard::new(self, &geometry, clip, scissor, previous, false);
        guard.renderer.clear(Color {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 0.,
        });
        paint(guard.renderer);
        let result = guard.finish(&geometry, true);
        drop(guard);
        if let Some(result) = result {
            *texture = Some(result);
            true
        } else {
            false
        }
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
        size: Size,
        lobes: &[ShadowLobe],
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> Option<Box<dyn Texture>> {
        if size.is_empty() {
            return None;
        }
        let result = self.shadow_graph(size, lobes, paint);
        if result.is_none() {
            self.fail("Blik shadow graph failed");
        }
        result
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
        self.failure.is_none()
            && texture.downcast_ref::<BlikTexture>().is_some_and(|t| {
                t.owner.ptr_eq(&self.state.identity())
                    && self.factory.owns(&t.gpu)
                    && (t.gpu.is_ready()
                        || (self.list.is_some()
                            && t.produced_in
                                .as_ref()
                                .is_some_and(|p| p.ptr_eq(&Rc::downgrade(&self.graph_generation)))))
            })
    }
    fn texture_cache_set_ready(&self, set: &super::renderer::TextureSet) -> bool {
        self.failure.is_none()
            && set
                .iter()
                .flatten()
                .all(|t| self.can_reuse_texture(t.as_ref()))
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

#[cfg(test)]
mod geometry_tests {
    use super::*;
    use crate::render::{
        renderer::MappedRect, vulkan_device::VulkanDevice, vulkan_image::VulkanTarget,
        vulkan_renderer::VulkanRenderer,
    };
    use blik_runtime::OffscreenRenderer;

    #[test]
    #[ignore = "requires Vulkan ICD; offscreen only"]
    fn rotated_scaled_cropped_brushes_match_legacy_vulkan() {
        let size = Size::new(24, 18);
        let mut blik = OffscreenRenderer::new(24, 18).unwrap();
        let atlas = blik.create_atlas(1, 1, 1).unwrap();
        let mut recorder = BlikSceneRecorder::new(blik.texture_factory());
        let device = VulkanDevice::open_offscreen().unwrap();
        let target = VulkanTarget::new(&device, size).unwrap();
        let mut legacy = VulkanRenderer::new(device).unwrap();
        let pixels: Vec<u8> = (0..4)
            .flat_map(|y| (0..4).flat_map(move |x| [x * 48 + 10, y * 48 + 20, (x + y) * 30, 255]))
            .collect();
        let source = Size::new(4, 4);
        let mappings = [
            AffineTransform::default(),
            AffineTransform::new(-1., 0., 0., 1., 1., 0.),
            AffineTransform::new(0., 1., -1., 0., 1., 0.),
            AffineTransform::new(0., -1., 1., 0., 0., 1.),
            // Fractional texel crop with asymmetric offsets.
            AffineTransform::new(0.625, 0., 0., 0.5, 0.125, 0.1875),
            AffineTransform::new(0., -0.5, -0.625, 0., 0.75, 0.6875),
        ];
        let black = Color {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 1.,
        };
        let white = Color {
            r: 1.,
            g: 1.,
            b: 1.,
            a: 1.,
        };
        let mut max_diff = 0u8;
        for scale in [1., 1.5] {
            for transform in 0..4 {
                let (w, h) = if transform % 2 == 0 {
                    (24., 18.)
                } else {
                    (18., 24.)
                };
                let context = OutputRenderContext {
                    logical_viewport: Rect::new(-12, 20, (w / scale) as i32, (h / scale) as i32),
                    native_target_size: size,
                    native_content_rect: Rect::from(size),
                    scale,
                    transform,
                    ..Default::default()
                };
                for mapping in &mappings {
                    for geometry in [
                        RectF::new(-10., 22., 8., 8.),
                        RectF::new(-10.5, 22.5, 7., 7.),
                        RectF::new(-10.25, 22.375, 4.3, 4.6),
                        RectF::new(-12.5, 19.5, 4.5, 3.5),
                        RectF::new(-9.5 + 0.001, 20.5 - 0.001, 4., 4.),
                        RectF::new(-9.5 - 0.001, 20.5 + 0.001, 4., 4.),
                    ] {
                        legacy.set_output_context(context.clone());
                        assert!(legacy.begin_frame(target.clone()));
                        recorder.begin(context.clone()).unwrap();
                        let a = recorder
                            .create_owned_texture(source, &pixels, 16, PixelFormat::Rgba8888)
                            .unwrap();
                        let b = legacy
                            .create_owned_texture(source, &pixels, 16, PixelFormat::Rgba8888)
                            .unwrap();
                        let mapped = MappedRect {
                            target: geometry,
                            mapping: mapping.clone(),
                        };
                        for (renderer, texture) in [
                            (&mut recorder as &mut dyn Renderer, a.as_ref()),
                            (&mut legacy as &mut dyn Renderer, b.as_ref()),
                        ] {
                            renderer.clear(black);
                            renderer.fill_rect(Rect::new(-12, 20, 2, 2), white);
                            renderer.fill_rect_f(geometry, white);
                            renderer.draw_texture_f(texture, RectF::new(-7.5, 24.5, 4., 4.), 1.);

                            renderer.draw_texture_mapped_rects(
                                texture,
                                std::slice::from_ref(&mapped),
                                1.,
                            );
                        }
                        let list = recorder.finish().unwrap();
                        let actual = blik.render_display_list(&list, &atlas).unwrap();
                        let expected = legacy.finish_frame_readback().unwrap();
                        for y in 0..18 {
                            for x in 0..24 {
                                let [a, r, g, b] = expected.pixel(x, y).to_be_bytes();
                                let offset = (y * 24 + x) as usize * 4;
                                for (channel, (p, q)) in actual[offset..offset + 4]
                                    .iter()
                                    .copied()
                                    .zip([r, g, b, a])
                                    .enumerate()
                                {
                                    let diff = p.abs_diff(q);
                                    max_diff = max_diff.max(diff);
                                    assert!(
                                        diff <= 1,
                                        "scale {scale}, rotation {transform}, {geometry:?}, {mapping:?}, {x},{y} channel {channel}: {p} vs {q}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        println!("288 offscreen comparisons, 124416 pixels, max channel delta {max_diff}");
    }
    #[test]
    #[ignore = "requires Vulkan ICD; offscreen only"]
    fn fractional_hard_fill_matches_source_sample_center_ties() {
        let size = Size::new(24, 18);
        let mut blik = OffscreenRenderer::new(24, 18).unwrap();
        let atlas = blik.create_atlas(1, 1, 1).unwrap();
        let mut recorder = BlikSceneRecorder::new(blik.texture_factory());
        let device = VulkanDevice::open_offscreen().unwrap();
        let target = VulkanTarget::new(&device, size).unwrap();
        let mut legacy = VulkanRenderer::new(device).unwrap();
        let white = Color {
            r: 1.,
            g: 1.,
            b: 1.,
            a: 1.,
        };
        let black = Color {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 1.,
        };
        let grid = 2f64.powi(
            blik.texture_factory()
                .device()
                .raster_subpixel_precision_bits()
                .clamp(4, 24) as i32,
        );
        let mut frames = 0;
        for scale in [1., 1.5] {
            for transform in 0..4 {
                let (w, h) = if transform % 2 == 0 {
                    (24., 18.)
                } else {
                    (18., 24.)
                };
                let context = OutputRenderContext {
                    logical_viewport: Rect::new(-12, 20, (w / scale) as i32, (h / scale) as i32),
                    native_target_size: size,
                    native_content_rect: Rect::from(size),
                    scale,
                    transform,
                    ..Default::default()
                };
                for offset in [-1.1, -0.51, -0.49, 0., 0.49, 0.51, 1.1] {
                    for extent in [0.25, 1., 4.5, 9.] {
                        let delta = offset / grid;
                        let rect = RectF::new(
                            -12. + (2.5 + delta) / scale,
                            20. + (1.5 - delta) / scale,
                            extent / scale,
                            (extent + 0.5) / scale,
                        );
                        legacy.set_output_context(context.clone());
                        assert!(legacy.begin_frame(target.clone()));
                        recorder.begin(context.clone()).unwrap();
                        for renderer in [
                            &mut recorder as &mut dyn Renderer,
                            &mut legacy as &mut dyn Renderer,
                        ] {
                            renderer.clear(black);
                            renderer.fill_rect_f(rect, white);
                        }
                        let actual = blik
                            .render_display_list(&recorder.finish().unwrap(), &atlas)
                            .unwrap();
                        let expected = legacy.finish_frame_readback().unwrap();
                        for y in 0..18 {
                            for x in 0..24 {
                                let [a, r, g, b] = expected.pixel(x, y).to_be_bytes();
                                let start = (y * 24 + x) as usize * 4;
                                assert_eq!(
                                    &actual[start..start + 4],
                                    &[r, g, b, a],
                                    "scale {scale}, transform {transform}, offset {offset}, extent {extent}, {x},{y}"
                                );
                            }
                        }
                        frames += 1;
                    }
                }
            }
        }
        println!(
            "{frames} hard-edge frames, {} exact pixels",
            frames * 24 * 18
        );
    }
    #[test]
    #[ignore = "requires Vulkan ICD; offscreen only"]
    fn rounded_and_excluded_masks_match_legacy_and_coalesce_runs() {
        use lawn_toolkit::base::geometry::SizeF;
        let size = Size::new(24, 18);
        let mut blik = OffscreenRenderer::new(24, 18).unwrap();
        let atlas = blik.create_atlas(1, 1, 1).unwrap();
        let mut recorder = BlikSceneRecorder::new(blik.texture_factory());
        let device = VulkanDevice::open_offscreen().unwrap();
        let target = VulkanTarget::new(&device, size).unwrap();
        let mut legacy = VulkanRenderer::new(device).unwrap();
        let mut max_diff = 0;
        let white = Color {
            r: 1.,
            g: 1.,
            b: 1.,
            a: 1.,
        };
        let red = Color {
            r: 1.,
            g: 0.,
            b: 0.,
            a: 0.65,
        };
        let black = Color {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 1.,
        };
        for scale in [1., 1.5] {
            for transform in 0..4 {
                let (w, h) = if transform % 2 == 0 {
                    (24., 18.)
                } else {
                    (18., 24.)
                };
                let context = OutputRenderContext {
                    logical_viewport: Rect::new(-12, 20, (w / scale) as i32, (h / scale) as i32),
                    native_target_size: size,
                    native_content_rect: Rect::from(size),
                    scale,
                    transform,
                    ..Default::default()
                };
                legacy.set_output_context(context.clone());
                assert!(legacy.begin_frame(target.clone()));
                recorder.begin(context.clone()).unwrap();
                let outer = RoundedShape {
                    bounds: RectF::new(-11.25, 20.75, 10.25, 10.5),
                    radius: 3.5,
                    radius_scale: SizeF::new(1., 0.7),
                    excluded: false,
                };
                let hole = RoundedShape {
                    bounds: RectF::new(-8.25, 24.25, 4.5, 3.75),
                    radius: 1.6,
                    radius_scale: SizeF::new(0.8, 1.),
                    excluded: true,
                };
                let full = RectF::from(context.logical_viewport);
                for r in [
                    &mut recorder as &mut dyn Renderer,
                    &mut legacy as &mut dyn Renderer,
                ] {
                    r.clear(black);
                    r.push_rounded_clip(outer);
                    r.fill_rect_f(full, white);
                    r.fill_rect_f(full, red);
                    r.push_rounded_clip(hole);
                    r.fill_rect_f(full, black);
                    r.pop_rounded_clip();
                    r.pop_rounded_clip();
                }
                let list = recorder.finish().unwrap();
                assert_eq!(list.clip_scopes().len(), 3);
                assert_eq!(list.clip_scopes()[0].range, 0..2);
                let actual = blik.render_display_list(&list, &atlas).unwrap();
                let expected = legacy.finish_frame_readback().unwrap();
                for y in 0..18 {
                    for x in 0..24 {
                        let [a, r, g, b] = expected.pixel(x, y).to_be_bytes();
                        let start = (y * 24 + x) as usize * 4;
                        for (p, q) in actual[start..start + 4].iter().copied().zip([r, g, b, a]) {
                            let diff = p.abs_diff(q);
                            max_diff = max_diff.max(diff);
                            assert!(
                                diff <= 2,
                                "scale {scale}, transform {transform}, {x},{y}: {p} vs {q}"
                            );
                        }
                    }
                }
            }
        }
        println!("8 rounded/excluded clip frames, 3456 pixels, max channel delta {max_diff}");
    }
    #[test]
    #[ignore = "requires Vulkan ICD; offscreen only"]
    fn rounded_outline_matches_legacy_fringe_and_nested_mask() {
        use lawn_toolkit::base::geometry::SizeF;
        let size = Size::new(24, 18);
        let mut blik = OffscreenRenderer::new(24, 18).unwrap();
        let atlas = blik.create_atlas(1, 1, 1).unwrap();
        let mut recorder = BlikSceneRecorder::new(blik.texture_factory());
        let device = VulkanDevice::open_offscreen().unwrap();
        let target = VulkanTarget::new(&device, size).unwrap();
        let mut legacy = VulkanRenderer::new(device).unwrap();
        let mut max_diff = 0;
        let color = Color {
            r: 1.,
            g: 0.4,
            b: 0.2,
            a: 0.7,
        };
        let black = Color {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 1.,
        };
        for scale in [1., 1.5] {
            for transform in 0..4 {
                let (w, h) = if transform % 2 == 0 {
                    (24., 18.)
                } else {
                    (18., 24.)
                };
                let context = OutputRenderContext {
                    logical_viewport: Rect::new(-12, 20, (w / scale) as i32, (h / scale) as i32),
                    native_target_size: size,
                    native_content_rect: Rect::from(size),
                    scale,
                    transform,
                    ..Default::default()
                };
                for radius in [0., 2.25, 5.] {
                    for width in [0.5, 1.25, 3.] {
                        legacy.set_output_context(context.clone());
                        assert!(legacy.begin_frame(target.clone()));
                        recorder.begin(context.clone()).unwrap();
                        let outline = RoundedShape {
                            bounds: RectF::new(-11.25, 20.75, 10.25, 10.5),
                            radius,
                            radius_scale: SizeF::new(1., 0.7),
                            excluded: false,
                        };
                        let hole = RoundedShape {
                            bounds: RectF::new(-8.25, 20.25, 4.5, 3.75),
                            radius: 1.6,
                            radius_scale: SizeF::new(0.8, 1.),
                            excluded: true,
                        };
                        for r in [
                            &mut recorder as &mut dyn Renderer,
                            &mut legacy as &mut dyn Renderer,
                        ] {
                            r.clear(black);
                            r.push_rounded_clip(hole);
                            r.draw_rounded_outline(outline, color, width);
                            r.pop_rounded_clip();
                        }
                        let list = recorder.finish().unwrap();
                        assert_eq!(list.clip_scopes().len(), 2);
                        let actual = blik.render_display_list(&list, &atlas).unwrap();
                        let expected = legacy.finish_frame_readback().unwrap();
                        for y in 0..18 {
                            for x in 0..24 {
                                let [a, r, g, b] = expected.pixel(x, y).to_be_bytes();
                                let start = (y * 24 + x) as usize * 4;
                                for (p, q) in
                                    actual[start..start + 4].iter().copied().zip([r, g, b, a])
                                {
                                    let diff = p.abs_diff(q);
                                    max_diff = max_diff.max(diff);
                                    assert!(
                                        diff <= 2,
                                        "scale {scale}, rotation {transform}, radius {radius}, width {width}, {x},{y}: {p} vs {q}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
        println!("72 rounded outline frames, 31104 pixels, max channel delta {max_diff}");
    }
    #[test]
    #[ignore = "requires Vulkan ICD; offscreen only"]
    fn transformed_texture_and_deformed_grid_use_shared_raster_geometry() {
        let size = Size::new(24, 18);
        let mut blik = OffscreenRenderer::new(24, 18).unwrap();
        let atlas = blik.create_atlas(1, 1, 1).unwrap();
        let mut recorder = BlikSceneRecorder::new(blik.texture_factory());
        let device = VulkanDevice::open_offscreen().unwrap();
        let target = VulkanTarget::new(&device, size).unwrap();
        let mut legacy = VulkanRenderer::new(device).unwrap();
        let pixels: Vec<u8> = (0..4)
            .flat_map(|y| (0..4).flat_map(move |x| [x * 40 + 20, y * 40 + 10, (x + y) * 25, 255]))
            .collect();
        let black = Color {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 1.,
        };
        let transforms = [
            AffineTransform::new(1., 0., 0.25, 1., -5.5, 0.5),
            AffineTransform::new(0.8, 0.6, -0.6, 0.8, 10., 10.),
            AffineTransform::new(-1., 0., 0., 1., -14.5, 0.5),
        ];
        let mut max_diff = 0;
        for scale in [1., 1.5] {
            for transform in 0..4 {
                let (w, h) = if transform % 2 == 0 {
                    (24., 18.)
                } else {
                    (18., 24.)
                };
                let context = OutputRenderContext {
                    logical_viewport: Rect::new(-12, 20, (w / scale) as i32, (h / scale) as i32),
                    native_target_size: size,
                    native_content_rect: Rect::from(size),
                    scale,
                    transform,
                    ..Default::default()
                };
                for geometry in &transforms {
                    legacy.set_output_context(context.clone());
                    assert!(legacy.begin_frame(target.clone()));
                    recorder.begin(context.clone()).unwrap();
                    let a = recorder
                        .create_owned_texture(Size::new(4, 4), &pixels, 16, PixelFormat::Rgba8888)
                        .unwrap();
                    let b = legacy
                        .create_owned_texture(Size::new(4, 4), &pixels, 16, PixelFormat::Rgba8888)
                        .unwrap();
                    let mesh: Vec<_> = (0..=2)
                        .flat_map(|y| {
                            (0..=3).map(move |x| {
                                PointF::new(
                                    -10. + x as f64 * 2.5 + y as f64 * 0.35,
                                    25.5 + y as f64 * 2. + (x % 2) as f64 * 0.45,
                                )
                            })
                        })
                        .collect();
                    let shape = RoundedShape {
                        bounds: RectF::new(-11.25, 21.25, 11., 11.),
                        radius: 2.5,
                        ..Default::default()
                    };
                    for (r, tex) in [
                        (&mut recorder as &mut dyn Renderer, a.as_ref()),
                        (&mut legacy as &mut dyn Renderer, b.as_ref()),
                    ] {
                        r.clear(black);
                        r.push_rounded_clip(shape);
                        r.draw_texture_transformed(
                            tex,
                            RectF::new(-10., 22., 5., 4.),
                            geometry,
                            0.7,
                        );
                        r.draw_texture_grid(tex, &mesh, 3, 2, 0.8);
                        r.pop_rounded_clip();
                        r.draw_texture_mapped_rects(
                            tex,
                            &[MappedRect {
                                target: RectF::new(-4.5, 21.5, 3., 3.),
                                mapping: AffineTransform::new(0.7, 0.2, 0.1, 0.7, 0.0, 0.0),
                            }],
                            1.,
                        );
                    }
                    let list = recorder.finish().unwrap();
                    assert_eq!(
                        list.draws
                            .iter()
                            .filter(|d| matches!(d, blik_runtime::Draw::TextureMesh(_)))
                            .count(),
                        3
                    );
                    let actual = blik.render_display_list(&list, &atlas).unwrap();
                    let expected = legacy.finish_frame_readback().unwrap();
                    for y in 0..18 {
                        for x in 0..24 {
                            let [a, r, g, b] = expected.pixel(x, y).to_be_bytes();
                            let start = (y * 24 + x) as usize * 4;
                            for (p, q) in actual[start..start + 4].iter().copied().zip([r, g, b, a])
                            {
                                let diff = p.abs_diff(q);
                                max_diff = max_diff.max(diff);
                                assert!(
                                    diff <= 1,
                                    "scale {scale}, rotation {transform}, {geometry:?}, {x},{y}: {p} vs {q}"
                                );
                            }
                        }
                    }
                }
            }
        }
        println!("24 transformed/grid frames, 10368 pixels, max channel delta {max_diff}");
    }
    #[test]
    #[ignore = "requires Vulkan ICD; offscreen only"]
    fn retained_nested_passes_and_partial_repair_match_legacy() {
        use blik_runtime::TargetFrameRenderer;
        let size = Size::new(24, 18);
        let mut blik = TargetFrameRenderer::new().unwrap();
        let factory = blik.texture_factory();
        let atlas = blik.create_atlas(1, 1, 1).unwrap();
        let mut recorder = BlikSceneRecorder::new(factory.clone());
        let other = BlikSceneRecorder::new(factory.clone());
        let device = VulkanDevice::open_offscreen().unwrap();
        let target = VulkanTarget::new(&device, size).unwrap();
        let mut legacy = VulkanRenderer::new(device).unwrap();
        let color = |r, g, b, a| Color { r, g, b, a };
        let mut max_diff = 0;
        for scale in [1., 1.5] {
            for transform in 0..4 {
                let (w, h) = if transform % 2 == 0 {
                    (24., 18.)
                } else {
                    (18., 24.)
                };
                let context = OutputRenderContext {
                    logical_viewport: Rect::new(-12, 20, (w / scale) as i32, (h / scale) as i32),
                    native_target_size: size,
                    native_content_rect: Rect::from(size),
                    scale,
                    transform,
                    ..Default::default()
                };
                let mut cached_a = None;
                let mut cached_b = None;
                let bounds = Rect::new(-11, 21, 8, 8);
                let inner = Rect::new(-10, 22, 3, 3);
                for frame in 0..2 {
                    legacy.set_output_context(context.clone());
                    assert!(legacy.begin_frame(target.clone()));
                    recorder.begin(context.clone()).unwrap();
                    let repair = if frame == 0 {
                        Rect::default()
                    } else {
                        Rect::new(-9, 24, 2, 2)
                    };
                    for (r, cached) in [
                        (&mut recorder as &mut dyn Renderer, &mut cached_a),
                        (&mut legacy as &mut dyn Renderer, &mut cached_b),
                    ] {
                        r.clear(color(0.1, 0.2, 0.3, 1.));
                        assert!(r.render_to_texture(cached, bounds, repair, &mut |r| {
                            r.fill_rect(
                                bounds,
                                if frame == 0 {
                                    color(1., 0., 0., 0.6)
                                } else {
                                    color(0., 1., 0., 0.5)
                                },
                            );
                            let mut child = None;
                            assert!(r.render_to_texture(
                                &mut child,
                                inner,
                                Rect::default(),
                                &mut |r| {
                                    r.fill_rect(inner, color(0., 0., 1., 0.8));
                                }
                            ));
                            r.draw_texture(child.as_deref().unwrap(), inner, 1.);
                        }));
                        assert!(r.can_reuse_texture(cached.as_deref().unwrap()));
                        r.draw_texture(cached.as_deref().unwrap(), bounds, 1.);
                    }
                    let a = cached_a
                        .as_deref()
                        .unwrap()
                        .downcast_ref::<BlikTexture>()
                        .unwrap();
                    assert!(!a.gpu.is_ready());
                    assert!(!other.can_reuse_texture(a));
                    let mut recorded = recorder.finish_recorded().unwrap();
                    let graph = recorded.take_graph().unwrap().unwrap();
                    assert_eq!(graph.intermediate_pass_count(), 2);
                    let mut receipt = blik
                        .submit_graph_target(
                            graph,
                            &atlas,
                            factory.create_render_target(24, 18).unwrap(),
                        )
                        .unwrap();
                    assert!(!a.gpu.is_ready());
                    let actual = blik
                        .wait_target(&mut receipt)
                        .unwrap()
                        .into_texture()
                        .unwrap()
                        .read_pixels()
                        .unwrap();
                    assert!(a.gpu.is_ready());
                    assert!(!other.can_reuse_texture(a));
                    let expected = legacy.finish_frame_readback().unwrap();
                    for y in 0..18 {
                        for x in 0..24 {
                            let [a, r, g, b] = expected.pixel(x, y).to_be_bytes();
                            let start = (y * 24 + x) as usize * 4;
                            for (p, q) in actual[start..start + 4].iter().copied().zip([r, g, b, a])
                            {
                                let diff = p.abs_diff(q);
                                max_diff = max_diff.max(diff);
                                assert!(
                                    diff <= 2,
                                    "frame {frame}, scale {scale}, rotation {transform}, {x},{y}: {p} vs {q}"
                                );
                            }
                        }
                    }
                }
            }
        }
        // Cached output from a canceled graph cannot be inherited by the
        // same renderer in a later attempt (nor by another same-device owner).
        let context = OutputRenderContext {
            native_target_size: size,
            logical_viewport: Rect::from(size),
            native_content_rect: Rect::from(size),
            ..Default::default()
        };
        recorder.begin(context.clone()).unwrap();
        let mut discarded = None;
        assert!(recorder.render_to_texture(
            &mut discarded,
            Rect::new(0, 0, 4, 4),
            Rect::default(),
            &mut |r| r.fill_rect(Rect::new(0, 0, 4, 4), color(1., 1., 1., 1.))
        ));
        recorder.cancel_recording();
        recorder.begin(context).unwrap();
        assert!(!recorder.can_reuse_texture(discarded.as_deref().unwrap()));
        recorder.cancel_recording();
        println!("16 nested/repair frames, 6912 pixels, max channel delta {max_diff}");
    }
    #[test]
    #[ignore = "requires Vulkan ICD; offscreen only"]
    fn physical_shadow_lobes_and_odd_downsample_match_legacy() {
        use blik_runtime::TargetFrameRenderer;
        use lawn_toolkit::base::geometry::Point;
        let size = Size::new(24, 18);
        let mut blik = TargetFrameRenderer::new().unwrap();
        let factory = blik.texture_factory();
        let atlas = blik.create_atlas(1, 1, 1).unwrap();
        let mut recorder = BlikSceneRecorder::new(factory.clone());
        let device = VulkanDevice::open_offscreen().unwrap();
        let target = VulkanTarget::new(&device, size).unwrap();
        let mut legacy = VulkanRenderer::new(device).unwrap();
        let caster_size = Size::new(17, 13);
        let white = Color {
            r: 1.,
            g: 1.,
            b: 1.,
            a: 1.,
        };
        let black = Color {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 0.85,
        };
        let mut max_diff = 0;
        let lobes = [
            ShadowLobe {
                sigma: 2.1,
                offset: Point::new(0, 1),
                opacity: 0.6,
            },
            ShadowLobe {
                sigma: 9.3,
                offset: Point::new(1, 2),
                opacity: 0.8,
            },
            ShadowLobe {
                sigma: 0.,
                offset: Point::new(-1, 0),
                opacity: 0.2,
            },
        ];
        for scale in [1., 1.5] {
            for transform in 0..4 {
                let (w, h) = if transform % 2 == 0 {
                    (24., 18.)
                } else {
                    (18., 24.)
                };
                let context = OutputRenderContext {
                    logical_viewport: Rect::new(-12, 20, (w / scale) as i32, (h / scale) as i32),
                    native_target_size: size,
                    native_content_rect: Rect::from(size),
                    scale,
                    transform,
                    ..Default::default()
                };
                legacy.set_output_context(context.clone());
                assert!(legacy.begin_frame(target.clone()));
                recorder.begin(context.clone()).unwrap();
                let bounds = Rect::new(-11, 21, 11, 8);
                let mut produced = None;
                for r in [
                    &mut recorder as &mut dyn Renderer,
                    &mut legacy as &mut dyn Renderer,
                ] {
                    r.clear(white);
                    r.push_rounded_clip(RoundedShape {
                        bounds: RectF::from(context.logical_viewport),
                        radius: 1.,
                        ..Default::default()
                    });
                    let shadow = r
                        .render_shadow(caster_size, &lobes, &mut |r| {
                            assert_eq!(r.state().raster_scale(), 1.);
                            assert!(r.state().rounded_clips().is_empty());
                            r.push_rounded_clip(RoundedShape {
                                bounds: RectF::new(4.25, 3.25, 8.5, 7.),
                                radius: 2.25,
                                ..Default::default()
                            });
                            r.fill_rect(Rect::new(4, 3, 9, 8), black);
                            r.pop_rounded_clip();
                        })
                        .expect("shadow graph");
                    r.draw_texture(shadow.as_ref(), bounds, 1.);
                    r.pop_rounded_clip();
                    if let Some(local) = shadow.downcast_ref::<BlikTexture>() {
                        produced = Some(local.gpu.clone());
                    }
                }
                let mut recorded = recorder.finish_recorded().unwrap();
                let graph = recorded.take_graph().unwrap().unwrap();
                assert_eq!(graph.intermediate_pass_count(), 7); // caster, one reduction, four Gaussian axes, final
                let mut receipt = blik
                    .submit_graph_target(
                        graph,
                        &atlas,
                        factory.create_render_target(24, 18).unwrap(),
                    )
                    .unwrap();
                assert!(!produced.as_ref().unwrap().is_ready());
                let actual = blik
                    .wait_target(&mut receipt)
                    .unwrap()
                    .into_texture()
                    .unwrap()
                    .read_pixels()
                    .unwrap();
                assert!(produced.as_ref().unwrap().is_ready());
                let expected = legacy.finish_frame_readback().unwrap();
                for y in 0..18 {
                    for x in 0..24 {
                        let [a, r, g, b] = expected.pixel(x, y).to_be_bytes();
                        let start = (y * 24 + x) as usize * 4;
                        for (p, q) in actual[start..start + 4].iter().copied().zip([r, g, b, a]) {
                            let diff = p.abs_diff(q);
                            max_diff = max_diff.max(diff);
                            assert!(
                                diff <= 2,
                                "scale {scale}, rotation {transform}, {x},{y}: {p} vs {q}"
                            );
                        }
                    }
                }
            }
        }
        println!("8 shadow frames, 3456 pixels, max channel delta {max_diff}");
    }
}
