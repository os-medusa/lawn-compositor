// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Actual first Vulkan SDR scene renderer. Recorded scene operations are
//! executed by Vulkan graphics pipelines, not a CPU rasterizer or EGL.
//! Full repaint only until buffer-age/effect paths are ported. Native KMS,
//! foreign samples, HDR and unimplemented effects must never publish a
//! deceptively successful frame. The existing GLES renderer remains default.
#![allow(unsafe_code)]
use super::{
    color_description::ColorDescription,
    glass::{BackdropItem, GlassParams},
    renderer::{Color, MappedRect, RenderState, Renderer, ShadowLobe, TextureUploader},
    rounded_shape::{RoundedShape, continuous_corners},
    texture::{PixelFormat, Texture},
    vulkan_device::{Result, VulkanDevice, VulkanError, VulkanSubmission},
    vulkan_image::{
        LocalImageBarrier, VulkanBuffer, VulkanTarget, VulkanTexture, bitmap_from_rgba, byte_len,
        record_readback, transition_image,
    },
    vulkan_pipeline::{Blend, DescriptorPool, Pipelines},
    vulkan_shaders as shader,
};
use ash::vk;
use lawn_toolkit::{
    base::{
        geometry::{PointF, Rect, RectF, Size},
        region::Region,
        transform::AffineTransform,
    },
    ui::{bitmap::Bitmap, path::Path},
};
use std::{any::Any, rc::Rc};

type Vertex = [f32; 4];
const TRIANGLES: [usize; 6] = [0, 1, 2, 2, 1, 3];
const MAX_DRAWS: usize = 16384;

struct Draw {
    vertices: [Vertex; 6],
    uniforms: [u8; shader::DRAW_UNIFORM_SIZE],
    // VulkanTexture's owned image remains alive across submission. The
    // trait-object wrapper's caller is free to drop it after recording.
    texture: Option<Rc<super::vulkan_image::VulkanImage>>,
    blend: Blend,
    factor: f32,
}
enum Operation {
    Clear(Color),
    Draw(Box<Draw>),
}
struct Recording {
    target: Rc<VulkanTarget>,
    content: Rect,
    operations: Vec<Operation>,
    draws: usize,
}

/// Records scene draw commands using the existing Renderer and TextureUploader
/// interfaces. No window-system ownership or KMS success is implied.
pub struct VulkanRenderer {
    device: Rc<VulkanDevice>,
    pipelines: Rc<Pipelines>,
    state: RenderState,
    recording: Option<Recording>,
    failure: Option<VulkanError>,
    outline: RoundedShape,
    outline_width: f64,
}
impl VulkanRenderer {
    pub fn new(device: Rc<VulkanDevice>) -> Result<Self> {
        let pipelines = Pipelines::new(&device)?;
        Ok(Self {
            device,
            pipelines,
            state: Default::default(),
            recording: None,
            failure: None,
            outline: Default::default(),
            outline_width: 0.,
        })
    }
    pub fn device(&self) -> &Rc<VulkanDevice> {
        &self.device
    }
    pub fn in_frame(&self) -> bool {
        self.recording.is_some()
    }
    pub fn frame_failed(&self) -> bool {
        self.failure.is_some() || self.device.is_poisoned()
    }
    pub fn tint_frame(&mut self, transform: super::color_transform::ColorTransform) {
        if !transform.is_identity() {
            self.unsupported("output color tint");
        }
    }
    pub fn invalidate_frame(&mut self) {
        // NativeFrameRenderer's existing invalidate means the target must
        // receive a full repaint, not that GPU execution failed. This first
        // renderer always repaints the complete local target.
        self.state.paint_clip = None;
    }
    pub fn cancel_frame(&mut self) {
        // Nothing in a Recording has been submitted; owned texture uploads
        // have their own checked completion, so cancelling it is safe.
        if let Some(recording) = self.recording.take() {
            recording.target.busy.set(false);
        }
        self.state.paint_clip = None;
        self.state.replace_rounded_clips(Vec::new());
        self.outline_width = 0.;
    }
    fn fail(&mut self, error: VulkanError) {
        if self.failure.is_none() {
            self.failure = Some(error);
        }
    }
    fn unsupported(&mut self, reason: &'static str) {
        self.fail(VulkanError::Unsupported(reason));
    }
    pub fn begin_frame(&mut self, target: Rc<VulkanTarget>) -> bool {
        if self.in_frame() {
            self.fail(VulkanError::Invalid("nested begin_frame"));
            return false;
        }
        self.failure = None;
        let ctx = self.state.output_context();
        let size = target.size();
        let content = if ctx.native_content_rect.is_empty() {
            Rect::from(size)
        } else {
            ctx.native_content_rect
        };
        if self.device.is_poisoned() || !target.image.belongs_to(&self.device) || target.busy.get()
        {
            self.fail(VulkanError::Invalid(
                "target unavailable or device poisoned",
            ));
            return false;
        }
        if content.is_empty()
            || !Rect::from(size).contains_rect(content)
            || (!ctx.native_target_size.is_empty() && ctx.native_target_size != size)
            || !self.state.raster_scale().is_finite()
            || self.state.raster_scale() <= 0.
            || ctx.transform > 3
        {
            self.fail(VulkanError::Invalid("output context"));
            return false;
        }
        if self.state.color_managed() {
            self.unsupported("managed/HDR output");
            return false;
        }
        self.state.auth_ui_painted = false;
        self.state.paint_clip = None;
        self.state.replace_rounded_clips(Vec::new());
        self.outline_width = 0.;
        target.busy.set(true);
        self.recording = Some(Recording {
            target,
            content,
            operations: Vec::new(),
            draws: 0,
        });
        true
    }
    /// Submit without CPU readback. This is actual asynchronous GPU work; a
    /// caller must await/check the returned completion before reuse. It is
    /// not a DRM framebuffer or presentation event.
    pub fn finish_frame(&mut self) -> Result<VulkanRenderedFrame> {
        self.submit(false)
    }
    /// Qualification/screenshot-like local readback, not an output commit.
    pub fn finish_frame_readback(&mut self) -> Result<Bitmap<'static>> {
        let mut submitted = self.submit(true)?;
        submitted.wait_for_completion()?;
        let buffer = submitted
            .readback
            .as_ref()
            .ok_or(VulkanError::Invalid("missing readback"))?;
        // SAFETY: wait_for_completion proved this exact GPU submission's
        // final transfer. The readback buffer is private to this submission.
        let bytes = unsafe { buffer.read_after_proof() }?;
        let bitmap = bitmap_from_rgba(submitted.target.size(), &bytes);
        if bitmap.is_null() {
            Err(VulkanError::Invalid("readback bitmap"))
        } else {
            Ok(bitmap)
        }
    }
    fn submit(&mut self, readback: bool) -> Result<VulkanRenderedFrame> {
        let Some(recording) = self.recording.take() else {
            return Err(VulkanError::Invalid("no active frame"));
        };
        let target = recording.target.clone();
        self.state.paint_clip = None;
        // Unbalanced clips indicate an invalid scene owner, not permission to
        // present an unmodified or incompletely clipped desktop.
        if !self.state.rounded_clips().is_empty() {
            self.state.replace_rounded_clips(Vec::new());
            self.fail(VulkanError::Invalid("unbalanced rounded clips"));
        }
        if self.frame_failed() {
            // No commands from this Recording have been queued.
            target.busy.set(false);
            return Err(self.failure.clone().unwrap_or(VulkanError::Poisoned));
        }
        match execute(&self.device, &self.pipelines, recording, readback) {
            Ok(frame) => Ok(frame),
            Err(error) => {
                // A failed queue submission poisons the device and
                // quarantines target and resources instead of reusing them.
                if !self.device.is_poisoned() {
                    target.busy.set(false);
                }
                self.fail(VulkanError::Invalid("Vulkan frame submission failed"));
                Err(error)
            }
        }
    }
    fn reject_if_invalid(&mut self) -> bool {
        if self.frame_failed() {
            return true;
        }
        if !self.in_frame() {
            self.fail(VulkanError::Invalid("draw outside frame"));
            return true;
        }
        if self.state.color_managed() {
            self.unsupported("managed/HDR draw");
            return true;
        }
        false
    }
    fn origin(&self) -> PointF {
        let p = self.state.output_context().logical_viewport.top_left();
        PointF::new(f64::from(p.x), f64::from(p.y))
    }
    fn quad(
        &self,
        rect: RectF,
        geometry: &AffineTransform,
        mapping: &AffineTransform,
    ) -> Option<[Vertex; 6]> {
        let recording = self.recording.as_ref()?;
        let scale = self.state.raster_scale();
        let transform = self.state.output_context().transform;
        let size = recording.content.size();
        let (w, h) = if transform == 1 || transform == 3 {
            (size.height, size.width)
        } else {
            (size.width, size.height)
        };
        let origin = self.origin();
        let corners = [
            rect.top_left(),
            rect.top_right(),
            rect.bottom_left(),
            rect.bottom_right(),
        ];
        let mut verts = [[0.; 4]; 4];
        for (i, p) in corners.into_iter().enumerate() {
            let point = geometry.map(p) - origin;
            let (x, y) = (
                point.x * scale / f64::from(w),
                point.y * scale / f64::from(h),
            );
            let (x, y) = match transform {
                1 => (y, 1. - x),
                2 => (1. - x, 1. - y),
                3 => (1. - y, x),
                _ => (x, y),
            };
            let uv = mapping.map(PointF::new((i % 2) as f64, (i / 2) as f64));
            // Preserve EGL logical geometry; Vulkan's positive-height
            // top-left viewport needs y=-1 at the upper edge, not GLES +1.
            verts[i] = [
                (2. * x - 1.) as f32,
                (2. * y - 1.) as f32,
                uv.x as f32,
                uv.y as f32,
            ];
            if !verts[i].iter().all(|v| v.is_finite()) {
                return None;
            }
        }
        Some(TRIANGLES.map(|i| verts[i]))
    }
    fn uniforms(&self) -> Option<[u8; shader::DRAW_UNIFORM_SIZE]> {
        let recording = self.recording.as_ref()?;
        let clips = self.state.rounded_clips();
        if clips.len() > 16 {
            return None;
        }
        let mut out = [0; shader::DRAW_UNIFORM_SIZE];
        let scale = self.state.raster_scale();
        let origin = self.origin();
        let device = |shape: &RoundedShape| -> [f32; 4] {
            [
                ((shape.bounds.x() - origin.x) * scale) as f32,
                ((shape.bounds.y() - origin.y) * scale) as f32,
                (shape.bounds.width() * scale) as f32,
                (shape.bounds.height() * scale) as f32,
            ]
        };
        let radii = |shape: &RoundedShape| -> [f32; 2] {
            [
                (shape.radius * shape.radius_scale.width * scale) as f32,
                (shape.radius * shape.radius_scale.height * scale) as f32,
            ]
        };
        i32_at(
            &mut out,
            shader::OUTPUT_TRANSFORM,
            self.state.output_context().transform as i32,
        );
        f32_at(
            &mut out,
            shader::CONTINUOUS_CORNERS,
            f32::from(continuous_corners()),
        );
        f32_at(&mut out, shader::OUTLINE_WIDTH, self.outline_width as f32);
        floats_at(
            &mut out,
            shader::VIEWPORT_RECT,
            &[
                recording.content.x() as f32,
                recording.content.y() as f32,
                recording.content.width() as f32,
                recording.content.height() as f32,
            ],
        );
        let mut count = 0i32;
        for shape in clips {
            let mut bounds = device(shape);
            let radius = radii(shape);
            if bounds.iter().chain(radius.iter()).any(|f| !f.is_finite()) {
                return None;
            }
            if shape.excluded {
                if bounds[2] <= 0. || bounds[3] <= 0. {
                    continue;
                }
                bounds[2] = -bounds[2];
            }
            floats_at(
                &mut out,
                shader::CLIPS + count as usize * shader::CLIP_ARRAY_STRIDE,
                &bounds,
            );
            floats_at(
                &mut out,
                shader::CLIP_RADII + count as usize * shader::CLIP_ARRAY_STRIDE,
                &radius,
            );
            count += 1;
        }
        i32_at(&mut out, shader::CLIP_COUNT, count);
        floats_at(&mut out, shader::OUTLINE_BOUNDS, &device(&self.outline));
        floats_at(&mut out, shader::OUTLINE_RADIUS, &radii(&self.outline));
        Some(out)
    }
    fn record_draw(&mut self, draw: Draw) {
        if let Some(recording) = &mut self.recording {
            if recording.draws >= MAX_DRAWS {
                self.fail(VulkanError::Invalid(
                    "too many draws in a single unsubmitted frame",
                ));
                return;
            }
            recording.draws += 1;
            recording.operations.push(Operation::Draw(Box::new(draw)));
        }
    }
    fn fill_color(&mut self, rect: RectF, color: Color) {
        if self.reject_if_invalid() || rect.is_empty() {
            return;
        }
        if ![color.r, color.g, color.b, color.a]
            .iter()
            .all(|v| v.is_finite())
        {
            self.fail(VulkanError::Invalid("non-finite color"));
            return;
        }
        let Some(vertices) = self.quad(
            rect,
            &AffineTransform::default(),
            &AffineTransform::default(),
        ) else {
            self.fail(VulkanError::Invalid("geometry"));
            return;
        };
        let Some(mut uniforms) = self.uniforms() else {
            self.fail(VulkanError::Invalid("rounded clip uniforms"));
            return;
        };
        floats_at(
            &mut uniforms,
            shader::COLOR,
            &[
                color.r * color.a,
                color.g * color.a,
                color.b * color.a,
                color.a,
            ],
        );
        let blend =
            if color.a < 1. || !self.state.rounded_clips().is_empty() || self.outline_width > 0. {
                Blend::SourceOver
            } else {
                Blend::Copy
            };
        self.record_draw(Draw {
            vertices,
            uniforms,
            texture: None,
            blend,
            factor: 1.,
        });
    }
    fn texture_quad(
        &mut self,
        texture: &dyn Texture,
        target: RectF,
        geometry: &AffineTransform,
        mapping: &AffineTransform,
        alpha: f32,
    ) {
        if self.reject_if_invalid() || target.is_empty() {
            return;
        }
        if self.state.source_color_description() != ColorDescription::default() {
            self.unsupported("tagged color-managed texture");
            return;
        }
        let Some(texture) = texture.downcast_ref::<VulkanTexture>() else {
            self.unsupported("texture not owned by local Vulkan backend");
            return;
        };
        let image = texture.image();
        if !image.belongs_to(&self.device)
            || image.layout() != vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        {
            self.fail(VulkanError::Invalid(
                "texture owner or shader-readable layout",
            ));
            return;
        }
        if !alpha.is_finite() {
            self.fail(VulkanError::Invalid("non-finite texture alpha"));
            return;
        }
        let Some(vertices) = self.quad(target, geometry, mapping) else {
            self.fail(VulkanError::Invalid("texture geometry"));
            return;
        };
        let Some(mut uniforms) = self.uniforms() else {
            self.fail(VulkanError::Invalid("rounded clip uniforms"));
            return;
        };
        let has_alpha = texture.format().has_alpha() && !texture.metadata().content_opaque.get();
        let opaque = !has_alpha
            && (alpha >= 1. || self.state.overwrite_opaque)
            && self.state.rounded_clips().is_empty()
            && self.outline_width <= 0.;
        let darken = opaque && alpha < 1.;
        f32_at(
            &mut uniforms,
            shader::ALPHA,
            if darken { 1. } else { alpha },
        );
        // Local uploads have already converted source byte ordering to
        // Vulkan's canonical RGBA8. No second GL-style channel swizzle.
        f32_at(&mut uniforms, shader::SWIZZLE, 0.);
        f32_at(&mut uniforms, shader::HAS_ALPHA, f32::from(has_alpha));
        let blend = if darken {
            Blend::Darken
        } else if opaque {
            Blend::Copy
        } else {
            Blend::SourceOver
        };
        self.record_draw(Draw {
            vertices,
            uniforms,
            texture: Some(image),
            blend,
            factor: alpha,
        });
    }
    fn align_texture_draw(
        &self,
        size: Size,
        target: RectF,
        mapping: &AffineTransform,
    ) -> (RectF, AffineTransform) {
        // Source egl_renderer_draw::align_texture_draw: same texel geometry
        // for client-buffer mapping at fractional output scales.
        let scale = self.state.raster_scale();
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
                let top = self.state.pixel_aligned(target.top_left());
                return (RectF::new(top.x, top.y, dw / scale, dh / scale), texel);
            }
            if mapping.m12() == 0.
                && mapping.m21() == 0.
                && target.width() > 0.
                && target.height() > 0.
            {
                let outer = self.state.pixels_around(target);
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
}
impl Drop for VulkanRenderer {
    fn drop(&mut self) {
        self.cancel_frame();
    }
}
fn f32_at(bytes: &mut [u8], offset: usize, value: f32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
}
fn i32_at(bytes: &mut [u8], offset: usize, value: i32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
}
fn floats_at(bytes: &mut [u8], offset: usize, values: &[f32]) {
    for (i, value) in values.iter().enumerate() {
        f32_at(bytes, offset + i * 4, *value);
    }
}
impl Renderer for VulkanRenderer {
    fn state(&self) -> &RenderState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut RenderState {
        &mut self.state
    }
    fn viewport_size(&self) -> Size {
        self.recording
            .as_ref()
            .map_or(Size::default(), |frame| frame.content.size())
    }
    fn fail_frame(&mut self) {
        self.fail(VulkanError::Invalid("frame failed"));
    }
    fn clear(&mut self, color: Color) {
        if self.reject_if_invalid() {
            return;
        }
        if ![color.r, color.g, color.b, color.a]
            .iter()
            .all(|v| v.is_finite())
        {
            self.fail(VulkanError::Invalid("non-finite clear color"));
            return;
        }
        if let Some(recording) = &mut self.recording {
            recording.operations.push(Operation::Clear(color));
        }
    }
    fn fill_rect(&mut self, rect: Rect, color: Color) {
        self.fill_color(RectF::from(rect), color);
    }
    fn fill_rect_f(&mut self, rect: RectF, color: Color) {
        self.fill_color(rect, color);
    }
    fn draw_texture(&mut self, texture: &dyn Texture, target: Rect, alpha: f32) {
        self.draw_texture_f(texture, RectF::from(target), alpha);
    }
    fn draw_texture_f(&mut self, texture: &dyn Texture, target: RectF, alpha: f32) {
        self.draw_texture_transformed(texture, target, &AffineTransform::default(), alpha);
    }
    fn draw_texture_transformed(
        &mut self,
        texture: &dyn Texture,
        target: RectF,
        geometry: &AffineTransform,
        alpha: f32,
    ) {
        self.texture_quad(
            texture,
            target,
            geometry,
            &AffineTransform::default(),
            alpha,
        );
    }
    fn draw_texture_mapped(
        &mut self,
        texture: &dyn Texture,
        target: Rect,
        alpha: f32,
        mapping: &AffineTransform,
    ) {
        let (target, mapping) =
            self.align_texture_draw(texture.size(), RectF::from(target), mapping);
        self.texture_quad(
            texture,
            target,
            &AffineTransform::default(),
            &mapping,
            alpha,
        );
    }
    fn draw_texture_mapped_rects(
        &mut self,
        texture: &dyn Texture,
        rects: &[MappedRect],
        alpha: f32,
    ) {
        for rect in rects {
            let (target, mapping) =
                self.align_texture_draw(texture.size(), rect.target, &rect.mapping);
            self.texture_quad(
                texture,
                target,
                &AffineTransform::default(),
                &mapping,
                alpha,
            );
        }
    }
    fn draw_rounded_outline(&mut self, shape: RoundedShape, color: Color, width: f64) {
        if width <= 0. || self.state.raster_scale() <= 0. {
            return;
        }
        self.outline = shape;
        self.outline_width = width;
        let scale = self.state.raster_scale();
        let fringe = 0.5 / scale;
        let bounds = shape.bounds.adjusted(-fringe, -fringe, fringe, fringe);
        let bx = (bounds.width() / 2.)
            .min((shape.radius * shape.radius_scale.width).max(width / scale) + 2. * fringe);
        let by = (bounds.height() / 2.)
            .min((shape.radius * shape.radius_scale.height).max(width / scale) + 2. * fringe);
        for rect in [
            RectF::new(bounds.x(), bounds.y(), bounds.width(), by),
            RectF::new(bounds.x(), bounds.bottom() - by, bounds.width(), by),
            RectF::new(bounds.x(), bounds.y() + by, bx, bounds.height() - 2. * by),
            RectF::new(
                bounds.right() - bx,
                bounds.y() + by,
                bx,
                bounds.height() - 2. * by,
            ),
        ] {
            self.fill_color(rect, color);
        }
        self.outline_width = 0.;
    }
    fn prepare_scene_damage(&mut self, _: &Region, _: &[Rect], _: bool) {
        // First slice repaints every local target; no prior target contents
        // or logical damage fragments are assumed preserved.
        self.state.paint_clip = None;
    }
    fn prepare_damage(&mut self, _: &Region, _: &[Rect]) {
        self.state.paint_clip = None;
    }
    fn can_reuse_texture(&self, texture: &dyn Texture) -> bool {
        texture
            .downcast_ref::<VulkanTexture>()
            .is_some_and(|texture| texture.image().belongs_to(&self.device))
    }
    fn create_owned_texture(
        &mut self,
        size: Size,
        pixels: &[u8],
        stride: i32,
        format: PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        match VulkanTexture::upload(&self.device, size, pixels, stride, format) {
            Ok(texture) => Some(texture),
            Err(error) => {
                self.fail(error);
                None
            }
        }
    }
    fn update_owned_texture(
        &mut self,
        texture: &dyn Texture,
        pixels: &[u8],
        stride: i32,
        format: PixelFormat,
        damage: &Region,
    ) -> bool {
        if damage.is_empty() {
            return true;
        }
        let Some(texture) = texture.downcast_ref::<VulkanTexture>() else {
            return false;
        };
        if texture.format() != format || !texture.image().belongs_to(&self.device) {
            return false;
        }
        match texture.replace(&self.device, pixels, stride, format) {
            Ok(()) => true,
            Err(error) => {
                self.fail(error);
                false
            }
        }
    }
    fn draw_texture_grid(&mut self, _: &dyn Texture, _: &[PointF], _: i32, _: i32, _: f32) {
        self.unsupported("texture mesh effect");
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
        self.unsupported("crossfade effect");
    }
    fn render_to_texture(
        &mut self,
        _: &mut Option<Box<dyn Texture>>,
        _: Rect,
        _: Rect,
        _: &mut dyn FnMut(&mut dyn Renderer),
    ) -> bool {
        self.unsupported("nested render target");
        false
    }
    fn render_to_image(
        &mut self,
        _: Size,
        _: &mut dyn FnMut(&mut dyn Renderer),
    ) -> Bitmap<'static> {
        self.unsupported("nested image capture");
        Bitmap::default()
    }
    fn render_shadow(
        &mut self,
        _: Size,
        _: &[ShadowLobe],
        _: &mut dyn FnMut(&mut dyn Renderer),
    ) -> Option<Box<dyn Texture>> {
        self.unsupported("shadow effect");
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
        self.unsupported("backdrop blur/glass");
    }
    fn draw_background_blur_items(
        &mut self,
        _: Rect,
        _: &[BackdropItem],
        _: Rect,
        _: &GlassParams,
        _: u64,
    ) {
        self.unsupported("backdrop items");
    }
    fn wait_fence(&mut self, fence: &super::sync_fence::SyncFence) -> bool {
        // Local surfaces use the empty already-proven fence. An unknown or
        // pending imported acquire must not silently skip its surface and
        // let the renderer publish the rest of the scene as successful.
        if fence.is_signaled() {
            true
        } else {
            self.unsupported("unproven external acquire fence");
            false
        }
    }
    fn retain_gpu_sample(
        &mut self,
        _: &Rc<crate::compositor::dmabuf_buffer::PreparedSample>,
    ) -> bool {
        self.unsupported("external DMA-BUF sample ownership");
        false
    }
    fn enable_trilinear_filtering(&mut self, _: &dyn Texture) {
        self.unsupported("mipmap generation");
    }
    fn limit_mipmap_level(&mut self, _: &dyn Texture, level: i32) {
        if level != 0 {
            self.unsupported("mipmap levels");
        }
    }
}

/// Copy volatile producer data synchronously, never form a Rust slice into a
/// concurrently mutable client mapping or retain the client pointer.
unsafe fn copy_client_pixels(
    size: Size,
    pixels: *const u8,
    len: usize,
    stride: i32,
) -> Result<Vec<u8>> {
    let bytes = byte_len(size)?;
    let row = size.width as usize * 4;
    let stride = usize::try_from(stride).map_err(|_| VulkanError::Invalid("client stride"))?;
    let height = size.height as usize;
    let end = (height - 1)
        .checked_mul(stride)
        .and_then(|n| n.checked_add(row))
        .ok_or(VulkanError::Invalid("client byte range"))?;
    if pixels.is_null() || stride < row || len < end || end > isize::MAX as usize {
        return Err(VulkanError::Invalid("client byte range"));
    }
    let mut copied = Vec::with_capacity(bytes);
    for y in 0..height {
        for x in 0..row {
            // SAFETY: TextureUploader caller keeps the native readable
            // client mapping and SIGBUS guard alive. Reads are volatile and
            // the checked row range stays within len.
            copied.push(unsafe { ptr_read_volatile(pixels.add(y * stride + x)) });
        }
    }
    Ok(copied)
}
unsafe fn ptr_read_volatile(p: *const u8) -> u8 {
    unsafe { std::ptr::read_volatile(p) }
}
impl TextureUploader for VulkanRenderer {
    unsafe fn create_texture(
        &mut self,
        size: Size,
        pixels: *const u8,
        len: usize,
        stride: i32,
        format: PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        let packed = match unsafe { copy_client_pixels(size, pixels, len, stride) } {
            Ok(packed) => packed,
            Err(error) => {
                self.fail(error);
                return None;
            }
        };
        self.create_owned_texture(size, &packed, size.width * 4, format)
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
        if damage.is_empty() {
            return true;
        }
        let size = texture.size();
        let packed = match unsafe { copy_client_pixels(size, pixels, len, stride) } {
            Ok(packed) => packed,
            Err(error) => {
                self.fail(error);
                return false;
            }
        };
        self.update_owned_texture(texture, &packed, size.width * 4, format, damage)
    }
}

/// Real Vulkan completion, not a presentation timestamp. Target storage is
/// unavailable for reuse through this handle until the actual fence signals.
pub struct VulkanRenderedFrame {
    target: Rc<VulkanTarget>,
    submission: VulkanSubmission,
    readback: Option<Rc<VulkanBuffer>>,
    complete: bool,
}
impl VulkanRenderedFrame {
    pub fn poll(&mut self) -> Result<bool> {
        if self.complete {
            return Ok(true);
        }
        if self.submission.poll()? {
            self.complete = true;
            self.target.busy.set(false);
        }
        Ok(self.complete)
    }
    pub fn wait(&mut self, timeout_ns: u64) -> Result<bool> {
        if self.complete {
            return Ok(true);
        }
        if self.submission.wait(timeout_ns)? {
            self.complete = true;
            self.target.busy.set(false);
        }
        Ok(self.complete)
    }
    pub fn wait_for_completion(&mut self) -> Result<()> {
        if self.wait(5_000_000_000)? {
            Ok(())
        } else {
            Err(VulkanError::Timeout)
        }
    }
}
impl Drop for VulkanRenderedFrame {
    fn drop(&mut self) {
        // If callers retire this handle before proof, the submission's Drop
        // quarantines the GPU resources. Do not advertise target reuse then.
        let _ = self.poll();
    }
}
fn rect2d(rect: Rect) -> vk::Rect2D {
    vk::Rect2D {
        offset: vk::Offset2D {
            x: rect.x(),
            y: rect.y(),
        },
        extent: vk::Extent2D {
            width: rect.width() as u32,
            height: rect.height() as u32,
        },
    }
}
fn execute(
    device: &Rc<VulkanDevice>,
    pipelines: &Rc<Pipelines>,
    recording: Recording,
    readback: bool,
) -> Result<VulkanRenderedFrame> {
    let target = recording.target;
    let size = target.size();
    let count = recording.draws;
    let command = device.command()?;
    let mut retained: Vec<Rc<dyn Any>> = vec![target.clone(), pipelines.clone()];
    let mut vertices = None;
    let mut sets = Vec::new();
    if count > 0 {
        let align = (device
            .physical()
            .limits()
            .min_uniform_buffer_offset_alignment as usize)
            .max(1);
        let uniform_stride = shader::DRAW_UNIFORM_SIZE.div_ceil(align) * align;
        let mut vertex_data = Vec::with_capacity(count * 6 * 16);
        let mut uniform_data = vec![0; count * uniform_stride];
        let mut layouts = Vec::with_capacity(count);
        let mut textured = 0;
        for (i, draw) in recording
            .operations
            .iter()
            .filter_map(|op| match op {
                Operation::Draw(draw) => Some(draw),
                _ => None,
            })
            .enumerate()
        {
            for vertex in draw.vertices {
                for value in vertex {
                    vertex_data.extend_from_slice(&value.to_ne_bytes());
                }
            }
            uniform_data[i * uniform_stride..i * uniform_stride + shader::DRAW_UNIFORM_SIZE]
                .copy_from_slice(&draw.uniforms);
            let is_texture = draw.texture.is_some();
            layouts.push(pipelines.pipeline(is_texture, draw.blend).descriptors);
            textured += u32::from(is_texture);
        }
        let vertex = VulkanBuffer::host(
            device,
            vertex_data.len(),
            vk::BufferUsageFlags::VERTEX_BUFFER,
        )?;
        vertex.write(&vertex_data)?;
        let uniform = VulkanBuffer::host(
            device,
            uniform_data.len(),
            vk::BufferUsageFlags::UNIFORM_BUFFER,
        )?;
        uniform.write(&uniform_data)?;
        let pool = DescriptorPool::new(device, count as u32, textured)?;
        sets = pool.allocate(&layouts)?;
        for (i, draw) in recording
            .operations
            .iter()
            .filter_map(|op| match op {
                Operation::Draw(draw) => Some(draw),
                _ => None,
            })
            .enumerate()
        {
            let buffers = [vk::DescriptorBufferInfo::default()
                .buffer(uniform.raw())
                .offset((i * uniform_stride) as u64)
                .range(shader::DRAW_UNIFORM_SIZE as u64)];
            let ubo = vk::WriteDescriptorSet::default()
                .dst_set(sets[i])
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .buffer_info(&buffers);
            if let Some(texture) = &draw.texture {
                let images = [vk::DescriptorImageInfo::default()
                    .sampler(pipelines.sampler())
                    .image_view(texture.view())
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                let sampler = vk::WriteDescriptorSet::default()
                    .dst_set(sets[i])
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&images);
                unsafe { device.device().update_descriptor_sets(&[ubo, sampler], &[]) };
                retained.push(texture.clone());
            } else {
                unsafe { device.device().update_descriptor_sets(&[ubo], &[]) };
            }
        }
        vertices = Some(vertex.clone());
        retained.extend([vertex as Rc<dyn Any>, uniform, pool]);
    }
    let old = target.image.layout();
    let (src_stage, src_access) = match old {
        vk::ImageLayout::UNDEFINED => (vk::PipelineStageFlags2::NONE, vk::AccessFlags2::NONE),
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL => (
            vk::PipelineStageFlags2::TRANSFER,
            vk::AccessFlags2::TRANSFER_READ,
        ),
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => (
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
        ),
        _ => return Err(VulkanError::Invalid("unexpected render target layout")),
    };
    let raw = device.device();
    // SAFETY: All descriptors, shaders, vertices, and images were allocated
    // on this device and are retained in the exact submission. This command
    // owns the local target, transitions its known preceding queued layout,
    // and uses no foreign queue-family or external ownership assumptions.
    unsafe {
        transition_image(
            device,
            &command,
            &target.image,
            LocalImageBarrier {
                old,
                new: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                src_stage,
                src_access,
                dst_stage: vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                dst_access: vk::AccessFlags2::COLOR_ATTACHMENT_READ
                    | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            },
        );
        let clear = vk::ClearValue {
            color: vk::ClearColorValue {
                float32: [0., 0., 0., 0.],
            },
        };
        let attachment = [vk::RenderingAttachmentInfo::default()
            .image_view(target.image.view())
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::CLEAR)
            .store_op(vk::AttachmentStoreOp::STORE)
            .clear_value(clear)];
        let rendering = vk::RenderingInfo::default()
            .render_area(rect2d(Rect::from(size)))
            .layer_count(1)
            .color_attachments(&attachment);
        raw.cmd_begin_rendering(command.handle(), &rendering);
        let content = recording.content;
        let view = [vk::Viewport::default()
            .x(content.x() as f32)
            .y(content.y() as f32)
            .width(content.width() as f32)
            .height(content.height() as f32)
            .min_depth(0.)
            .max_depth(1.)];
        raw.cmd_set_viewport(command.handle(), 0, &view);
        raw.cmd_set_scissor(command.handle(), 0, &[rect2d(content)]);
        if let Some(vertex) = &vertices {
            raw.cmd_bind_vertex_buffers(command.handle(), 0, &[vertex.raw()], &[0]);
        }
        let mut index = 0usize;
        for operation in recording.operations {
            match operation {
                Operation::Clear(color) => {
                    let attachment = [vk::ClearAttachment::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .color_attachment(0)
                        .clear_value(vk::ClearValue {
                            color: vk::ClearColorValue {
                                float32: [color.r, color.g, color.b, color.a],
                            },
                        })];
                    let rectangles = [vk::ClearRect::default()
                        .rect(rect2d(Rect::from(size)))
                        .layer_count(1)];
                    raw.cmd_clear_attachments(command.handle(), &attachment, &rectangles);
                }
                Operation::Draw(draw) => {
                    let pipeline = pipelines.pipeline(draw.texture.is_some(), draw.blend);
                    raw.cmd_bind_pipeline(
                        command.handle(),
                        vk::PipelineBindPoint::GRAPHICS,
                        pipeline.handle,
                    );
                    raw.cmd_bind_descriptor_sets(
                        command.handle(),
                        vk::PipelineBindPoint::GRAPHICS,
                        pipeline.layout,
                        0,
                        &[sets[index]],
                        &[],
                    );
                    raw.cmd_set_blend_constants(
                        command.handle(),
                        &[draw.factor, draw.factor, draw.factor, 1.],
                    );
                    raw.cmd_draw(command.handle(), 6, 1, (index * 6) as u32, 0);
                    index += 1;
                }
            }
        }
        raw.cmd_end_rendering(command.handle());
    }
    let buffer = if readback {
        let buffer =
            VulkanBuffer::host(device, byte_len(size)?, vk::BufferUsageFlags::TRANSFER_DST)?;
        unsafe {
            transition_image(
                device,
                &command,
                &target.image,
                LocalImageBarrier {
                    old: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    new: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    src_stage: vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                    src_access: vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                    dst_stage: vk::PipelineStageFlags2::TRANSFER,
                    dst_access: vk::AccessFlags2::TRANSFER_READ,
                },
            );
            record_readback(device, &command, &target.image, &buffer);
        }
        retained.push(buffer.clone());
        Some(buffer)
    } else {
        None
    };
    let submission = command.submit(retained)?;
    target.image.set_submitted_layout(if readback {
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL
    } else {
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    });
    Ok(VulkanRenderedFrame {
        target,
        submission,
        readback: buffer,
        complete: false,
    })
}
