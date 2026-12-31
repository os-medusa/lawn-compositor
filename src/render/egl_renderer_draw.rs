//! Source EglRenderer SDR geometry, clips and draw calls. Keep original
//! shaders and blend semantics; use a small streaming VBO to give glow
//! bounded Rust-owned vertex slices rather than raw client array pointers.
#![allow(unsafe_code)]
use super::{
    color_description::ColorDescription,
    color_description::OutputColorMode,
    color_transform::ColorTransform,
    damage::backdrop_output_source,
    egl_renderer::{ClipState, EglRenderer, TextureUniformState},
    gl_hdr_color::{
        compatible_working_texture, layer_description, solid_color, working_reference_white,
    },
    gl_program::{GlProgram, POSITION_ATTRIBUTE, TEX_COORD_ATTRIBUTE},
    gl_render_pass::BlendMode,
    gl_texture::GlTexture,
    output_render_context::OutputRenderContext,
    renderer::{Color, MappedRect, OrdinaryOutputQuads, OrdinaryRaster, RenderState, Renderer},
    rounded_shape::{RoundedShape, continuous_corners, corner_extent},
    texture::Texture,
};
use glow::HasContext;
use lawn_toolkit::base::{
    geometry::{PointF, Rect, RectF, Size},
    region::Region,
    transform::AffineTransform,
};
use std::rc::Rc;

const QUAD_TRIANGLES: [usize; 6] = [0, 1, 2, 2, 1, 3];
const UV: [f32; 8] = [0., 0., 1., 0., 0., 1., 1., 1.];

impl EglRenderer {
    fn draw_backdrop_common(
        &mut self,
        bounds: Rect,
        radius: i32,
        clip: Rect,
        glass: &super::glass::GlassParams,
        shape: &lawn_toolkit::ui::path::Path,
        owner: u64,
        items: &[super::glass::BackdropItem],
    ) {
        if !self.current_draw() || self.state.color_managed() {
            return;
        }
        // A reentrant scene mutation may introduce a backdrop effect after
        // sparse eligibility was checked. Such sampling needs a fresh
        // conservative frame, never read stale pixels across sparse gaps.
        if self.sparse_output_repaint() {
            self.frame_failed = true;
            return;
        }
        let Some(backdrop) = self.backdrop.clone() else {
            return;
        };
        let scale = self.state.raster_scale();
        let offset = self.pass.offset();
        let origin = PointF::new(clip.x() as f64, clip.y() as f64);
        let snap = self.state.pixel_aligned(origin) - origin;
        let sources = self.backdrop_sources();
        let device_items: Vec<_> = items
            .iter()
            .map(|item| super::glass::BackdropItem {
                rect: item.rect.translated(snap.x, snap.y).scaled(scale),
                radius: item.radius * scale,
                opacity: item.opacity,
                circular: item.circular,
                glass: item.glass,
                clip: if item.clip.is_empty() {
                    RectF::default()
                } else {
                    item.clip.translated(snap.x, snap.y).scaled(scale)
                },
            })
            .collect();
        let original = self.state.rounded_clips().to_vec();
        let scaled = original
            .iter()
            .map(|shape| RoundedShape {
                bounds: shape.bounds.scaled(scale),
                radius: shape.radius * scale,
                ..*shape
            })
            .collect();
        self.state.replace_rounded_clips(scaled);
        self.pass.set_geometry(self.pass.viewport(), offset * scale);
        self.state.set_raster_scale(1.);
        struct Restore<'a> {
            r: &'a mut EglRenderer,
            offset: PointF,
            scale: f64,
            clips: Vec<RoundedShape>,
        }
        impl Drop for Restore<'_> {
            fn drop(&mut self) {
                self.r
                    .pass
                    .set_geometry(self.r.pass.viewport(), self.offset);
                self.r.state.set_raster_scale(self.scale);
                self.r
                    .state
                    .replace_rounded_clips(std::mem::take(&mut self.clips));
            }
        }
        let restore = Restore {
            r: self,
            offset,
            scale,
            clips: original,
        };
        let scope = restore.r.state.backdrop_scope;
        backdrop.borrow_mut().draw(
            restore.r,
            RectF::from(bounds).translated(snap.x, snap.y).scaled(scale),
            (radius as f64 * scale).round() as i32,
            RectF::from(clip).scaled(scale).to_enclosing_rect(),
            glass,
            scale,
            &shape.translated(snap.x, snap.y),
            &sources,
            scope,
            owner,
            &device_items,
        );
    }
    fn current_draw(&self) -> bool {
        self.current.is_some()
            && !self.frame_failed
            && self.context.is_current()
            && !self.context.observed_loss()
            && self.programs.is_some()
    }
    fn quad_for(&self, corners: [PointF; 4]) -> [f32; 8] {
        let mut out = [0.; 8];
        let size = self.pass.viewport();
        let turn = self.state.output_context().transform;
        let scale = self.state.raster_scale();
        let (w, h) = if turn == 1 || turn == 3 {
            (size.height, size.width)
        } else {
            (size.width, size.height)
        };
        let w = (w as f64 / scale) as f32;
        let h = (h as f64 / scale) as f32;
        if w <= 0. || h <= 0. || !w.is_finite() || !h.is_finite() {
            return out;
        }
        for (i, point) in corners.into_iter().enumerate() {
            let (x, y) = (point.x / f64::from(w), point.y / f64::from(h));
            let (x, y) = match turn {
                1 => (y, 1. - x),
                2 => (1. - x, 1. - y),
                3 => (1. - y, x),
                _ => (x, y),
            };
            out[2 * i] = (2. * x - 1.) as f32;
            out[2 * i + 1] = (1. - 2. * y) as f32;
        }
        out
    }
    pub(super) fn quad_rect(&self, rect: RectF) -> [f32; 8] {
        let offset = self.pass.offset();
        self.quad_for([
            rect.top_left() - offset,
            rect.top_right() - offset,
            rect.bottom_left() - offset,
            rect.bottom_right() - offset,
        ])
    }
    fn clip_state(&self, gl: &glow::Context) -> ClipState {
        let mut viewport = [0; 4];
        unsafe {
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
        }
        let mut state = ClipState {
            count: 0,
            viewport,
            transform: self.state.output_context().transform as i32,
            bounds: [0.; 64],
            radii: [0.; 32],
            outline: [0.; 4],
            outline_radii: [0.; 2],
            outline_width: self.outline_width as f32,
            continuous: f32::from(continuous_corners()),
        };
        let scale = self.state.raster_scale();
        let offset = self.pass.offset();
        let device = |shape: &RoundedShape| {
            [
                (shape.bounds.x() - offset.x) * scale,
                (shape.bounds.y() - offset.y) * scale,
                shape.bounds.width() * scale,
                shape.bounds.height() * scale,
            ]
        };
        let rounded = self.state.rounded_clips();
        let mut emitted = 0;
        for shape in rounded.iter().take(16) {
            let r = device(shape);
            if shape.excluded && (r[2] <= 0. || r[3] <= 0.) {
                continue;
            }
            state.bounds[emitted * 4..emitted * 4 + 4].copy_from_slice(&[
                r[0] as f32,
                r[1] as f32,
                if shape.excluded {
                    -r[2] as f32
                } else {
                    r[2] as f32
                },
                r[3] as f32,
            ]);
            state.radii[2 * emitted] = (shape.radius * shape.radius_scale.width * scale) as f32;
            state.radii[2 * emitted + 1] =
                (shape.radius * shape.radius_scale.height * scale) as f32;
            emitted += 1;
        }
        state.count = if rounded.len() > 16 {
            rounded.len().min(i32::MAX as usize) as i32
        } else {
            emitted as i32
        };
        state.outline = device(&self.outline_shape).map(|x| x as f32);
        state.outline_radii = [
            (self.outline_shape.radius * self.outline_shape.radius_scale.width * scale) as f32,
            (self.outline_shape.radius * self.outline_shape.radius_scale.height * scale) as f32,
        ];
        state
    }
    pub(super) fn apply_rounded_clip(&self, gl: &glow::Context, program: &GlProgram) {
        let state = self.clip_state(gl);
        let Some(name) = program.name() else {
            return;
        };
        let mut cache = self.clip_uniforms.borrow_mut();
        let previous = cache.get(&name);
        if previous == Some(&state) {
            return;
        }
        let clips_changed =
            previous.is_none_or(|p| p.bounds != state.bounds || p.radii != state.radii);
        unsafe {
            gl.uniform_1_i32(program.uniform("uClipCount").as_ref(), state.count);
            gl.uniform_4_f32_slice(
                program.uniform("uViewportRect").as_ref(),
                &state.viewport.map(|x| x as f32),
            );
            gl.uniform_1_i32(
                program.uniform("uOutputTransform").as_ref(),
                state.transform,
            );
            if clips_changed {
                gl.uniform_4_f32_slice(program.uniform("uClips").as_ref(), &state.bounds);
                gl.uniform_2_f32_slice(program.uniform("uClipRadii").as_ref(), &state.radii);
            }
            gl.uniform_4_f32_slice(program.uniform("uOutlineBounds").as_ref(), &state.outline);
            gl.uniform_2_f32_slice(
                program.uniform("uOutlineRadius").as_ref(),
                &state.outline_radii,
            );
            gl.uniform_1_f32(
                program.uniform("uOutlineWidth").as_ref(),
                state.outline_width,
            );
            gl.uniform_1_f32(
                program.uniform("uContinuousCorners").as_ref(),
                state.continuous,
            );
        }
        cache.insert(name, state);
    }
    pub(super) fn draw_arrays(
        &self,
        gl: &glow::Context,
        vertices: &[f32],
        uv: Option<&[f32]>,
        indices: Option<&[u16]>,
        mode: u32,
    ) {
        let Some(buffers) = &self.buffers else {
            return;
        };
        let mut scratch = buffers.scratch.borrow_mut();
        scratch.clear();
        scratch.extend(vertices.iter().flat_map(|v| v.to_ne_bytes()));
        let uv_offset = scratch.len();
        if let Some(uv) = uv {
            scratch.extend(uv.iter().flat_map(|v| v.to_ne_bytes()));
        }
        unsafe {
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffers.vertex));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, &scratch, glow::STREAM_DRAW);
            gl.vertex_attrib_pointer_f32(POSITION_ATTRIBUTE, 2, glow::FLOAT, false, 0, 0);
            gl.enable_vertex_attrib_array(POSITION_ATTRIBUTE);
            if uv.is_some() {
                gl.vertex_attrib_pointer_f32(
                    TEX_COORD_ATTRIBUTE,
                    2,
                    glow::FLOAT,
                    false,
                    0,
                    uv_offset as i32,
                );
                gl.enable_vertex_attrib_array(TEX_COORD_ATTRIBUTE);
            }
            if let Some(indices) = indices {
                scratch.clear();
                scratch.extend(indices.iter().flat_map(|v| v.to_ne_bytes()));
                gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, Some(buffers.indices));
                gl.buffer_data_u8_slice(glow::ELEMENT_ARRAY_BUFFER, &scratch, glow::STREAM_DRAW);
                self.with_output_scissors(gl, || {
                    gl.draw_elements(mode, indices.len() as i32, glow::UNSIGNED_SHORT, 0);
                });
                gl.bind_buffer(glow::ELEMENT_ARRAY_BUFFER, None);
            } else {
                self.with_output_scissors(gl, || {
                    gl.draw_arrays(mode, 0, (vertices.len() / 2) as i32);
                });
            }
            gl.disable_vertex_attrib_array(POSITION_ATTRIBUTE);
            if uv.is_some() {
                gl.disable_vertex_attrib_array(TEX_COORD_ATTRIBUTE);
            }
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
        }
    }
    fn fill_color_rects(&self, rects: &[RectF], color: Color) {
        if !self.current_draw() {
            return;
        }
        let mut vertices = Vec::with_capacity(rects.len() * 12);
        for &rect in rects {
            if rect.is_empty() {
                continue;
            }
            let quad = self.quad_rect(rect);
            for i in QUAD_TRIANGLES {
                vertices.extend_from_slice(&quad[2 * i..2 * i + 2]);
            }
        }
        if !vertices.is_empty() {
            self.draw_color_mesh(&vertices, glow::TRIANGLES, color);
        }
    }
    fn draw_color_mesh(&self, vertices: &[f32], mode: u32, color: Color) {
        let gl = self.context.gl().unwrap();
        let program = &self.programs.as_ref().unwrap().color;
        unsafe {
            gl.use_program(program.name());
            self.apply_rounded_clip(gl, program);
            let rgba = if self.state.color_managed() {
                solid_color(color, self.state.output_context())
            } else {
                [
                    color.r * color.a,
                    color.g * color.a,
                    color.b * color.a,
                    color.a,
                ]
            };
            gl.uniform_4_f32_slice(program.uniform("uColor").as_ref(), &rgba);
            if color.a < 1. || !self.state.rounded_clips().is_empty() || self.outline_width > 0. {
                gl.enable(glow::BLEND);
                gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            }
        }
        self.draw_arrays(gl, vertices, None, None, mode);
        unsafe {
            gl.disable(glow::BLEND);
        }
    }
    fn texture_mapping(texture: &GlTexture) -> AffineTransform {
        let mut mapping = AffineTransform::default();
        let content = texture.properties().content_pixels.get();
        if !content.is_empty() {
            let size = texture.size();
            mapping.translate(
                content.x() / size.width as f64,
                content.y() / size.height as f64,
            );
            mapping.scale(
                content.width() / size.width as f64,
                content.height() / size.height as f64,
            );
        }
        mapping
    }
    fn align_texture_draw(
        &self,
        texture: &GlTexture,
        target: RectF,
        mapping: &AffineTransform,
    ) -> (RectF, AffineTransform) {
        let scale = self.state.raster_scale();
        let mut aligned = target;
        let mut texel = mapping.clone();
        if scale > 0. {
            let size = texture.size();
            let point = |p| {
                let uv = mapping.map(p);
                PointF::new(uv.x * size.width as f64, uv.y * size.height as f64)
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
    fn texture_quad(
        &self,
        texture: &GlTexture,
        target: RectF,
        mapping: &AffineTransform,
        geometry: &AffineTransform,
    ) -> ([f32; 8], [f32; 8]) {
        let corner = |point| geometry.map(point) - self.pass.offset();
        let vertices = self.quad_for([
            corner(target.top_left()),
            corner(target.top_right()),
            corner(target.bottom_left()),
            corner(target.bottom_right()),
        ]);
        let mut coords = [0.; 8];
        for i in 0..4 {
            let uv = mapping.map(PointF::new((i % 2) as f64, (i / 2) as f64));
            coords[2 * i] = uv.x as f32;
            coords[2 * i + 1] = if texture.properties().inverted.get() {
                (1. - uv.y) as f32
            } else {
                uv.y as f32
            };
        }
        (vertices, coords)
    }
    fn draw_textured_mesh(
        &mut self,
        texture: &GlTexture,
        vertices: &[f32],
        coords: &[f32],
        mode: u32,
        indices: Option<&[u16]>,
        alpha: f32,
    ) {
        if !self.current_draw() || !Rc::ptr_eq(texture.context(), &self.context) {
            return;
        }
        let tagged = self.state.source_color_description() != ColorDescription::default();
        if !texture.properties().named_color_rgb.get() && tagged {
            texture.properties().warned_unsupported_color.set(true);
            return;
        }
        let managed = self.state.color_managed();
        if !managed && tagged {
            self.frame_failed = true;
            return;
        }
        let convert = managed || texture.properties().working_color.get().is_some();
        let gl = self.context.gl().unwrap();
        let external = texture.target() != glow::TEXTURE_2D;
        let program = if convert {
            let Some(programs) = &self.managed.programs else {
                return;
            };
            if external {
                let Some(p) = &programs.external else {
                    return;
                };
                p
            } else {
                &programs.texture
            }
        } else {
            let programs = self.programs.as_ref().unwrap();
            if external {
                let Some(p) = &programs.external else {
                    return;
                };
                p
            } else {
                &programs.texture
            }
        };
        let has_alpha = texture.format().has_alpha() && !texture.metadata().content_opaque.get();
        let opaque = !has_alpha
            && (alpha >= 1. || self.state.overwrite_opaque)
            && self.state.rounded_clips().is_empty()
            && self.outline_width <= 0.;
        let darkened = opaque && alpha < 1. && self.pass.blend_mode() != BlendMode::Copy;
        let uniforms = TextureUniformState {
            alpha: if darkened { 1. } else { alpha },
            swizzle: f32::from(!external && texture.format().is_bgr()),
            has_alpha: f32::from(has_alpha),
        };
        unsafe {
            gl.use_program(program.name());
            if convert {
                let ctx = self.state.output_context();
                let description =
                    layer_description(texture, self.state.source_color_description(), ctx);
                gl.uniform_4_f32_slice(program.uniform("uColorDescription").as_ref(), &description);
                gl.uniform_2_f32(
                    program.uniform("uTextureSize").as_ref(),
                    texture.size().width as f32,
                    texture.size().height as f32,
                );
                gl.uniform_1_f32(
                    program.uniform("uReferenceWhite").as_ref(),
                    working_reference_white(ctx),
                );
                gl.uniform_1_f32(
                    program.uniform("uDestinationPeak").as_ref(),
                    if ctx.color_mode == OutputColorMode::Sdr {
                        1.
                    } else {
                        ctx.peak_luminance / 100.
                    },
                );
                gl.uniform_1_f32(program.uniform("uEncodeSdr").as_ref(), f32::from(!managed));
            }

            self.apply_rounded_clip(gl, program);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(texture.target(), Some(texture.name()));
            let name = program.name().unwrap();
            let mut cache = self.texture_uniforms.borrow_mut();
            let previous = cache.get(&name);
            if previous.is_none_or(|v| v.alpha != uniforms.alpha) {
                gl.uniform_1_f32(program.uniform("uAlpha").as_ref(), uniforms.alpha);
            }
            if !external && previous.is_none_or(|v| v.swizzle != uniforms.swizzle) {
                gl.uniform_1_f32(program.uniform("uSwizzle").as_ref(), uniforms.swizzle);
            }
            if previous.is_none_or(|v| v.has_alpha != uniforms.has_alpha) {
                gl.uniform_1_f32(program.uniform("uHasAlpha").as_ref(), uniforms.has_alpha);
            }
            cache.insert(name, uniforms);
            if darkened {
                gl.enable(glow::BLEND);
                gl.blend_color(alpha, alpha, alpha, 1.);
                gl.blend_func_separate(glow::CONSTANT_COLOR, glow::ZERO, glow::ONE, glow::ZERO);
            } else if self.pass.blend_mode() == BlendMode::Copy || opaque {
                gl.disable(glow::BLEND);
            } else {
                gl.enable(glow::BLEND);
                gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            }
        }
        self.draw_arrays(gl, vertices, Some(coords), indices, mode);
        unsafe {
            gl.disable(glow::BLEND);
            gl.bind_texture(texture.target(), None);
        }
    }
    fn draw_texture_quad(
        &mut self,
        texture: &GlTexture,
        target: RectF,
        mapping: &AffineTransform,
        geometry: &AffineTransform,
        alpha: f32,
    ) {
        if target.is_empty() {
            return;
        }
        let (vertices, coords) = self.texture_quad(texture, target, mapping, geometry);
        self.draw_textured_mesh(
            texture,
            &vertices,
            &coords,
            glow::TRIANGLE_STRIP,
            None,
            alpha,
        );
    }
}
impl EglRenderer {
    pub(super) fn tint_sdr_frame(&mut self, transform: ColorTransform) {
        if !self.current_draw() {
            return;
        }
        if self.sparse_output_repaint() {
            // A tint needs a fully repainted untinted buffer and writes every
            // native pixel. Do not bypass an already declared sparse region.
            self.frame_failed = true;
            return;
        }
        let Some(size) = self.current.as_ref().map(|t| t.borrow().size()) else {
            return;
        };
        let gl = self.context.gl().unwrap();
        let program = &self.programs.as_ref().unwrap().color;
        let mut viewport = [0; 4];
        unsafe {
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
            gl.viewport(0, 0, size.width, size.height);
            gl.disable(glow::SCISSOR_TEST);
            gl.use_program(program.name());
            self.apply_rounded_clip(gl, program);
            gl.uniform_4_f32(
                program.uniform("uColor").as_ref(),
                transform.red,
                transform.green,
                transform.blue,
                1.,
            );
            gl.enable(glow::BLEND);
            gl.blend_func_separate(glow::ZERO, glow::SRC_COLOR, glow::ZERO, glow::ONE);
        }
        self.draw_arrays(
            gl,
            &[-1., -1., 1., -1., -1., 1., 1., 1.],
            None,
            None,
            glow::TRIANGLE_STRIP,
        );
        unsafe {
            gl.disable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.viewport(viewport[0], viewport[1], viewport[2], viewport[3]);
        }
        if let Some(repaint) = self.repaint {
            self.apply_repaint(repaint);
        }
    }
}

impl EglRenderer {
    fn ordinary_raster(&self, quad: [f32; 8]) -> Option<OrdinaryRaster> {
        // The pass rejects clipped vertices, non-source-over/offscreen paints
        // and multisampling. Read the very same f32 clip vertices that feed
        // the passthrough vertex shaders, not idealized logical endpoints.
        if !quad.iter().all(|v| v.is_finite()) {
            return None;
        }
        // Clipping trivially rejects triangles wholly beyond the same clip
        // plane; an unrelated monitor's quads need not disable this head.
        if [0, 1].into_iter().any(|i| {
            let coordinates = || (0..4).map(|k| quad[2 * k + i]);
            coordinates().all(|x| x < -1.) || coordinates().all(|x| x > 1.)
        }) {
            return Some(OrdinaryRaster {
                possible: Rect::default(),
                interior: Rect::default(),
            });
        }
        if !quad.iter().all(|v| (-1.0..=1.0).contains(v)) {
            return None;
        }
        let size = self.pass.viewport();
        let axis = |start: f64, end: f64, dim: i32| {
            let n = f64::from(dim);
            // ES 2/3 guarantees at least four subpixel bits. Leave one full
            // subpixel on either side of each endpoint, plus the highp
            // vertex conversion error (minimum relative precision 2^-16).
            // No assumption about which triangle owns an exact center tie.
            let margin = 1.0 / 16.0 + n / 65536.0;
            let clamp = |v: f64| v.clamp(0., n) as i32;
            let lo = (0.5 * start + 0.5) * n - 0.5;
            let hi = (0.5 * end + 0.5) * n - 0.5;
            (
                clamp((lo - margin).ceil()),
                clamp((hi + margin).floor() + 1.),
                clamp((lo + margin).floor() + 1.),
                clamp((hi - margin).ceil()),
            )
        };
        let (l, r, il, ir) = axis(f64::from(quad[0]), f64::from(quad[2]), size.width);
        let (t, b, it, ib) = axis(-f64::from(quad[1]), -f64::from(quad[5]), size.height);
        Some(OrdinaryRaster {
            possible: Rect::from_edges(l, t, r.max(l), b.max(t)),
            interior: Rect::from_edges(il, it, ir.max(il), ib.max(it)),
        })
    }
}

impl OrdinaryOutputQuads for EglRenderer {
    fn fill_coverage(&self, target: Rect) -> Option<OrdinaryRaster> {
        self.ordinary_raster(self.quad_rect(RectF::from(target)))
    }
    fn mapped_opaque_coverage(
        &self,
        target: Rect,
        texture: &dyn Texture,
        mapping: &AffineTransform,
    ) -> Option<OrdinaryRaster> {
        let texture = texture.downcast_ref::<GlTexture>()?;
        if !Rc::ptr_eq(texture.context(), &self.context)
            || texture.target() != glow::TEXTURE_2D
            || texture.properties().working_color.get().is_some()
            || (texture.format().has_alpha() && !texture.metadata().content_opaque.get())
        {
            return None;
        }
        let (target, texel) = self.align_texture_draw(texture, RectF::from(target), mapping);
        let (vertices, uvs) =
            self.texture_quad(texture, target, &texel, &AffineTransform::default());
        uvs.iter().all(|x| x.is_finite()).then_some(())?;
        self.ordinary_raster(vertices)
    }
}

impl Renderer for EglRenderer {
    fn state(&self) -> &RenderState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut RenderState {
        &mut self.state
    }
    fn viewport_size(&self) -> Size {
        self.pass.viewport()
    }
    fn ordinary_output_quads(&self) -> Option<&dyn OrdinaryOutputQuads> {
        let s = &self.state;
        let out = s.output_context();
        let vp = self.pass.viewport();
        if !self.current_draw()
            || !self.pass.is_output_pass()
            || s.capturing
            || out.transform != 0
            || out.scale.fract() == 0.
            || !(out.scale.is_finite() && out.scale > 0.)
            || s.raster_scale() != out.scale
            || vp != out.native_target_size
            || vp.is_empty()
            || vp.width.max(vp.height) > 8192
            || (!out.native_content_rect.is_empty() && out.native_content_rect != Rect::from(vp))
            || self.pass.offset() != PointF::from(out.logical_viewport.top_left())
            || self.pass.blend_mode() != BlendMode::SourceOver
            || s.color_managed()
            || s.opacity_scale != 1.
            || s.overwrite_opaque
            || s.window_corners.is_some()
            || !s.rounded_clips().is_empty()
            || self.outline_width != 0.
            || s.reveal_hidden_surfaces
            || s.suppress_background_blur
            || s.suppress_window_outlines
        {
            return None;
        }
        // Queried once per projection, not once per body. This property is
        // attachment-specific and is not guaranteed by EGL config minima.
        (unsafe { self.context.gl()?.get_parameter_i32(glow::SAMPLE_BUFFERS) } == 0).then_some(self)
    }
    fn output_backdrop_source(&self) -> Option<Rect> {
        let context = self.state.output_context();
        let viewport = context.logical_viewport;
        let pixels = self.pass.viewport();
        if self.current.is_none()
            || self.state.capturing
            || !self.pass.is_output_pass()
            || self.state.raster_scale() != context.scale
            || context.transform != 0
            || pixels != context.native_target_size
            || (!context.native_content_rect.is_empty()
                && context.native_content_rect != Rect::from(pixels))
            || self.pass.offset() != PointF::from(viewport.top_left())
        {
            return None;
        }
        // The current repair scissor clips writes, not the root capture.
        backdrop_output_source(viewport, pixels, context.scale)
    }
    fn fail_frame(&mut self) {
        self.frame_failed = true;
        self.invalidate_frame();
    }
    fn clear(&mut self, color: Color) {
        if let Some(gl) = self.context.gl().filter(|_| self.current_draw()) {
            unsafe {
                let rgba = if self.state.color_managed() {
                    solid_color(color, self.state.output_context())
                } else {
                    [color.r, color.g, color.b, color.a]
                };
                gl.clear_color(rgba[0], rgba[1], rgba[2], rgba[3]);
                self.with_output_scissors(gl, || gl.clear(glow::COLOR_BUFFER_BIT));
            }
        }
    }
    fn fill_rect(&mut self, rect: Rect, color: Color) {
        self.fill_rect_f(RectF::from(rect), color);
    }
    fn fill_rect_f(&mut self, rect: RectF, color: Color) {
        if self.current_draw() && !rect.is_empty() {
            self.draw_color_mesh(&self.quad_rect(rect), glow::TRIANGLE_STRIP, color);
        }
    }
    fn draw_rounded_outline(&mut self, shape: RoundedShape, color: Color, width: f64) {
        if width <= 0. || self.state.raster_scale() <= 0. {
            return;
        }
        self.outline_shape = shape;
        self.outline_width = width;
        let scale = self.state.raster_scale();
        let fringe = 0.5 / scale;
        let bounds = shape.bounds.adjusted(-fringe, -fringe, fringe, fringe);
        let bx = (bounds.width() / 2.)
            .min((shape.radius * shape.radius_scale.width).max(width / scale) + 2. * fringe);
        let by = (bounds.height() / 2.)
            .min((shape.radius * shape.radius_scale.height).max(width / scale) + 2. * fringe);
        self.fill_color_rects(
            &[
                RectF::new(bounds.x(), bounds.y(), bounds.width(), by),
                RectF::new(bounds.x(), bounds.bottom() - by, bounds.width(), by),
                RectF::new(bounds.x(), bounds.y() + by, bx, bounds.height() - 2. * by),
                RectF::new(
                    bounds.right() - bx,
                    bounds.y() + by,
                    bx,
                    bounds.height() - 2. * by,
                ),
            ],
            color,
        );
        self.outline_width = 0.;
    }
    fn draw_texture(&mut self, texture: &dyn Texture, target: Rect, alpha: f32) {
        self.draw_texture_f(texture, RectF::from(target), alpha);
    }
    fn draw_texture_f(&mut self, texture: &dyn Texture, target: RectF, alpha: f32) {
        self.draw_texture_transformed(texture, target, &AffineTransform::default(), alpha)
    }
    fn draw_texture_transformed(
        &mut self,
        texture: &dyn Texture,
        target: RectF,
        transform: &AffineTransform,
        alpha: f32,
    ) {
        let Some(texture) = texture.downcast_ref::<GlTexture>() else {
            return;
        };
        self.draw_texture_quad(
            texture,
            target,
            &Self::texture_mapping(texture),
            transform,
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
        let Some(texture) = texture.downcast_ref::<GlTexture>() else {
            return;
        };
        let (target, mapping) = self.align_texture_draw(texture, RectF::from(target), mapping);
        self.draw_texture_quad(
            texture,
            target,
            &mapping,
            &AffineTransform::default(),
            alpha,
        );
    }
    fn draw_covered_texture(
        &mut self,
        texture: &dyn Texture,
        covering: &dyn Texture,
        target: Rect,
        alpha: f32,
        mapping: &AffineTransform,
    ) -> bool {
        let Some((texture, covering)) = texture
            .downcast_ref::<GlTexture>()
            .zip(covering.downcast_ref::<GlTexture>())
        else {
            return false;
        };
        let scale = self.state.raster_scale();
        let clips = self.state.rounded_clips();
        if !self.current_draw()
            || !self.can_reuse_texture(texture)
            || !self.can_reuse_texture(covering)
            || texture.size().is_empty()
            || covering.size().is_empty()
            || self.outline_width > 0.
            || clips.len() > 16
            || !scale.is_finite()
            || scale <= 0.
            || self.state.output_context().transform != 0
            || self.state.overwrite_opaque
            || self.state.opacity_scale != 1.
            || self.state.capturing
            || self.state.color_managed()
            || self.state.source_color_description() != ColorDescription::default()
            || texture.properties().working_color.get().is_some()
            || covering.properties().working_color.get().is_some()
            || (covering.format().has_alpha() && !covering.metadata().content_opaque.get())
            || (covering.target() != glow::TEXTURE_2D
                && self.programs.as_ref().is_none_or(|p| p.external.is_none()))
        {
            return false;
        }

        // The two buffers may align differently despite identical logical
        // bounds. Only discard pixels inside both of their actual draws.
        let target = RectF::from(target);
        let (outer, uv) = self.align_texture_draw(texture, target, mapping);
        let (cover, _) = self.align_texture_draw(covering, target, &AffineTransform::default());
        if outer.is_empty() || cover.is_empty() {
            return false;
        }
        let mut hole = self
            .state
            .pixels_inside(target)
            .intersected(self.state.pixels_inside(cover));
        if clips.is_empty() {
            return hole == outer && hole == self.state.pixels_around(target);
        }

        // Both layers contribute to antialiased rounded edges. Keep a
        // conservative margin for corner coverage, filtering and alignment.
        for clip in clips {
            if clip.excluded {
                return false;
            }
            let x = corner_extent(
                clip.radius * clip.radius_scale.width,
                clip.bounds.width() / 2.,
            ) + 2. / scale;
            let y = corner_extent(
                clip.radius * clip.radius_scale.height,
                clip.bounds.height() / 2.,
            ) + 2. / scale;
            if !x.is_finite()
                || !y.is_finite()
                || clip.bounds.width() <= 2. * x
                || clip.bounds.height() <= 2. * y
            {
                return false;
            }
            hole = hole.intersected(clip.bounds.adjusted(x, y, -x, -y));
        }
        let inside = self.state.pixels_inside(hole).intersected(outer);
        if hole.is_empty() || inside.is_empty() {
            return false;
        }

        // Align once, so every strip samples the original mapping and its
        // neighbours agree on shared edges. Batch all four strips together.
        let mut vertices = [0.; 48];
        let mut coords = [0.; 48];
        let mut count = 0;
        for strip in [
            RectF::from_edges(outer.left(), outer.top(), outer.right(), inside.top()),
            RectF::from_edges(outer.left(), inside.bottom(), outer.right(), outer.bottom()),
            RectF::from_edges(outer.left(), inside.top(), inside.left(), inside.bottom()),
            RectF::from_edges(inside.right(), inside.top(), outer.right(), inside.bottom()),
        ] {
            if strip.is_empty() {
                continue;
            }
            let part = AffineTransform::new(
                strip.width() / outer.width(),
                0.,
                0.,
                strip.height() / outer.height(),
                (strip.left() - outer.left()) / outer.width(),
                (strip.top() - outer.top()) / outer.height(),
            );
            let (v, t) = self.texture_quad(
                texture,
                strip,
                &(part * uv.clone()),
                &AffineTransform::default(),
            );
            for i in QUAD_TRIANGLES {
                vertices[count..count + 2].copy_from_slice(&v[2 * i..2 * i + 2]);
                coords[count..count + 2].copy_from_slice(&t[2 * i..2 * i + 2]);
                count += 2;
            }
        }
        if count != 0 {
            self.draw_textured_mesh(
                texture,
                &vertices[..count],
                &coords[..count],
                glow::TRIANGLES,
                None,
                alpha,
            );
        }
        true
    }
    fn draw_texture_mapped_rects(
        &mut self,
        texture: &dyn Texture,
        rects: &[MappedRect],
        alpha: f32,
    ) {
        let Some(texture) = texture.downcast_ref::<GlTexture>() else {
            return;
        };
        for batch in rects.chunks(16) {
            let mut vertices = Vec::with_capacity(192);
            let mut coords = Vec::with_capacity(192);
            for rect in batch {
                let (target, mapping) =
                    self.align_texture_draw(texture, rect.target, &rect.mapping);
                if target.is_empty() {
                    continue;
                }
                let (v, t) =
                    self.texture_quad(texture, target, &mapping, &AffineTransform::default());
                for i in QUAD_TRIANGLES {
                    vertices.extend_from_slice(&v[2 * i..2 * i + 2]);
                    coords.extend_from_slice(&t[2 * i..2 * i + 2]);
                }
            }
            if !vertices.is_empty() {
                self.draw_textured_mesh(texture, &vertices, &coords, glow::TRIANGLES, None, alpha);
            }
        }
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
        let pair = from
            .downcast_ref::<GlTexture>()
            .zip(to.downcast_ref::<GlTexture>());
        let Some((from_gl, to_gl)) = pair.filter(|(from, to)| {
            from.target() == glow::TEXTURE_2D
                && to.target() == glow::TEXTURE_2D
                && !from_target.is_empty()
                && !to_target.is_empty()
                && Rc::ptr_eq(from.context(), &self.context)
                && Rc::ptr_eq(to.context(), &self.context)
        }) else {
            self.draw_texture_f(to, to_target, alpha);
            if blend < 1. {
                self.draw_texture_f(from, from_target, alpha * (1. - blend));
            }
            return;
        };
        if !self.current_draw() {
            return;
        }
        let managed = self.state.color_managed();
        if !managed && self.state.source_color_description() != ColorDescription::default() {
            self.frame_failed = true;
            return;
        }
        let convert = managed
            || from_gl.properties().working_color.get().is_some()
            || to_gl.properties().working_color.get().is_some();
        let bounds = from_target.united(to_target);
        if bounds.is_empty() {
            return;
        }
        let layer = |tex: &GlTexture, target: RectF| {
            let mut cx = 0.;
            let mut cy = 0.;
            let mut cw = 1.;
            let mut ch = 1.;
            let content = tex.properties().content_pixels.get();
            let size = tex.size();
            if !content.is_empty() {
                cx = (content.x() / size.width as f64) as f32;
                cy = (content.y() / size.height as f64) as f32;
                cw = (content.width() / size.width as f64) as f32;
                ch = (content.height() / size.height as f64) as f32;
            }
            let sx = (bounds.width() / target.width()) as f32 * cw;
            let ox = ((bounds.x() - target.x()) / target.width()) as f32 * cw + cx;
            let sy = (bounds.height() / target.height()) as f32 * ch;
            let oy = ((bounds.y() - target.y()) / target.height()) as f32 * ch + cy;
            if tex.properties().inverted.get() {
                (
                    [sx, -sy, ox, 1. - oy],
                    [cx, 1. - (cy + ch), cx + cw, 1. - cy],
                )
            } else {
                ([sx, sy, ox, oy], [cx, cy, cx + cw, cy + ch])
            }
        };
        let (ft, fb) = layer(from_gl, from_target);
        let (tt, tb) = layer(to_gl, to_target);
        let vertices = self.quad_rect(bounds);
        let gl = self.context.gl().unwrap();
        let program = if convert {
            let Some(programs) = &self.managed.programs else {
                return;
            };
            &programs.cross_fade
        } else {
            &self.programs.as_ref().unwrap().cross_fade
        };
        unsafe {
            gl.use_program(program.name());
            self.apply_rounded_clip(gl, program);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(from_gl.name()));
            gl.active_texture(glow::TEXTURE1);
            gl.bind_texture(glow::TEXTURE_2D, Some(to_gl.name()));
            gl.uniform_4_f32_slice(program.uniform("uFromTransform").as_ref(), &ft);
            gl.uniform_4_f32_slice(program.uniform("uToTransform").as_ref(), &tt);
            gl.uniform_4_f32_slice(program.uniform("uFromBounds").as_ref(), &fb);
            gl.uniform_4_f32_slice(program.uniform("uToBounds").as_ref(), &tb);
            gl.uniform_4_f32(
                program.uniform("uFlags").as_ref(),
                f32::from(from_gl.format().is_bgr()),
                f32::from(from_gl.format().has_alpha() && !from_gl.metadata().content_opaque.get()),
                f32::from(to_gl.format().is_bgr()),
                f32::from(to_gl.format().has_alpha() && !to_gl.metadata().content_opaque.get()),
            );
            gl.uniform_1_f32(program.uniform("uBlend").as_ref(), blend.clamp(0., 1.));
            gl.uniform_1_f32(program.uniform("uAlpha").as_ref(), alpha);
            if convert {
                let ctx = self.state.output_context();
                let from_color =
                    layer_description(from_gl, self.state.source_color_description(), ctx);
                let to_color = layer_description(to_gl, self.state.source_color_description(), ctx);
                gl.uniform_4_f32_slice(program.uniform("uFromDescription").as_ref(), &from_color);
                gl.uniform_4_f32_slice(program.uniform("uToDescription").as_ref(), &to_color);
                gl.uniform_4_f32(
                    program.uniform("uLayerSizes").as_ref(),
                    from_gl.size().width as f32,
                    from_gl.size().height as f32,
                    to_gl.size().width as f32,
                    to_gl.size().height as f32,
                );
                gl.uniform_1_f32(
                    program.uniform("uReferenceWhite").as_ref(),
                    working_reference_white(ctx),
                );
                gl.uniform_1_f32(
                    program.uniform("uDestinationPeak").as_ref(),
                    if ctx.color_mode == OutputColorMode::Sdr {
                        1.
                    } else {
                        ctx.peak_luminance / 100.
                    },
                );
                gl.uniform_1_f32(program.uniform("uEncodeSdr").as_ref(), f32::from(!managed));
            }
            if self.pass.blend_mode() == BlendMode::Copy {
                gl.disable(glow::BLEND);
            } else {
                gl.enable(glow::BLEND);
                gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            }
        }
        self.draw_arrays(gl, &vertices, Some(&UV), None, glow::TRIANGLE_STRIP);
        unsafe {
            gl.disable(glow::BLEND);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }
    fn draw_texture_grid(
        &mut self,
        texture: &dyn Texture,
        points: &[PointF],
        columns: i32,
        rows: i32,
        alpha: f32,
    ) {
        let Some(texture) = texture.downcast_ref::<GlTexture>() else {
            return;
        };
        if !self.current_draw() || columns < 1 || rows < 1 {
            return;
        }
        let Some(count) = (columns as usize + 1)
            .checked_mul(rows as usize + 1)
            .filter(|&n| n == points.len())
        else {
            return;
        };
        if count > u16::MAX as usize {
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
        let mapping = Self::texture_mapping(texture);
        let mut vertices = Vec::with_capacity(count * 2);
        for i in (0..count).step_by(4) {
            let corners =
                std::array::from_fn(|j| points[(i + j).min(count - 1)] - self.pass.offset());
            let quad = self.quad_for(corners);
            vertices.extend_from_slice(&quad[..8.min((count - i) * 2)]);
        }
        let mut coords = Vec::with_capacity(count * 2);
        for row in 0..=rows {
            for column in 0..=columns {
                let uv = mapping.map(PointF::new(
                    column as f64 / columns as f64,
                    row as f64 / rows as f64,
                ));
                coords.extend([
                    uv.x as f32,
                    if texture.properties().inverted.get() {
                        (1. - uv.y) as f32
                    } else {
                        uv.y as f32
                    },
                ]);
            }
        }
        if self.grid_dimensions != (columns, rows) {
            self.grid_dimensions = (columns, rows);
            self.grid_indices.clear();
            self.grid_indices
                .reserve(columns as usize * rows as usize * 6);
            for row in 0..rows {
                for column in 0..columns {
                    let at = |c, r| (r * (columns + 1) + c) as u16;
                    self.grid_indices.extend([
                        at(column, row),
                        at(column + 1, row),
                        at(column, row + 1),
                        at(column, row + 1),
                        at(column + 1, row),
                        at(column + 1, row + 1),
                    ]);
                }
            }
        }
        let indices = std::mem::take(&mut self.grid_indices);
        self.draw_textured_mesh(
            texture,
            &vertices,
            &coords,
            glow::TRIANGLES,
            Some(&indices),
            alpha,
        );
        self.grid_indices = indices;
    }
    fn keeps_backdrop(&self, scope: u64, owner: u64) -> bool {
        !self.state.color_managed()
            && self
                .backdrop
                .as_ref()
                .is_some_and(|b| b.borrow().keeps(scope, owner))
    }
    fn kept_backdrop_change(&self, scope: u64, owner: u64) -> Option<Rect> {
        if self.state.color_managed() {
            None
        } else {
            self.backdrop.as_ref()?.borrow().kept_change(scope, owner)
        }
    }
    fn begin_backdrop_pass(&mut self, scope: u64, kept: &[super::renderer::KeptBackdrop]) {
        if !self.state.color_managed() {
            if let Some(b) = &self.backdrop {
                b.borrow_mut().begin_pass(scope, kept);
            }
        }
    }
    fn draw_background_blur(
        &mut self,
        bounds: Rect,
        radius: i32,
        clip: Rect,
        glass: &super::glass::GlassParams,
        shape: &lawn_toolkit::ui::path::Path,
        owner: u64,
    ) {
        self.draw_backdrop_common(bounds, radius, clip, glass, shape, owner, &[]);
    }
    fn draw_background_blur_items(
        &mut self,
        bounds: Rect,
        items: &[super::glass::BackdropItem],
        clip: Rect,
        glass: &super::glass::GlassParams,
        owner: u64,
    ) {
        if items.is_empty() || bounds.is_empty() {
            return;
        }
        self.draw_backdrop_common(
            bounds,
            0,
            clip,
            glass,
            &lawn_toolkit::ui::path::Path::new(),
            owner,
            items,
        );
    }
    fn render_to_texture(
        &mut self,
        texture: &mut Option<Box<dyn Texture>>,
        bounds: Rect,
        repaint: Rect,
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> bool {
        EglRenderer::render_to_texture(self, texture, bounds, repaint, |r| paint(r))
    }
    fn render_to_image(
        &mut self,
        size: Size,
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> lawn_toolkit::ui::bitmap::Bitmap<'static> {
        EglRenderer::render_to_image(self, size, |r| paint(r))
    }
    fn enable_trilinear_filtering(&mut self, texture: &dyn Texture) {
        self.generate_mipmaps(texture);
    }
    fn limit_mipmap_level(&mut self, texture: &dyn Texture, level: i32) {
        EglRenderer::limit_mipmap_level(self, texture, level);
    }
    fn create_owned_texture(
        &mut self,
        size: Size,
        pixels: &[u8],
        stride: i32,
        format: super::texture::PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        self.current_draw().then_some(())?;
        self.uploader
            .create(size, pixels, stride, format)
            .map(|texture| texture as Box<dyn Texture>)
    }
    fn update_owned_texture(
        &mut self,
        texture: &dyn Texture,
        pixels: &[u8],
        stride: i32,
        format: super::texture::PixelFormat,
        damage: &Region,
    ) -> bool {
        self.current_draw()
            && self
                .uploader
                .update_damage(texture, pixels, stride, format, damage)
    }
    fn render_shadow(
        &mut self,
        size: Size,
        lobes: &[super::renderer::ShadowLobe],
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> Option<Box<dyn Texture>> {
        self.render_shadow_native(size, lobes, |renderer| paint(renderer))
    }
    fn wait_fence(&mut self, fence: &super::sync_fence::SyncFence) -> bool {
        let ready = !matches!(
            self.fences.wait(fence, self.current.is_some(), 500),
            super::egl_fence::FenceWait::Cpu(false)
        );
        if !ready {
            self.frame_failed = true;
        }
        ready
    }
    fn retain_gpu_sample(
        &mut self,
        sample: &Rc<crate::compositor::dmabuf_buffer::PreparedSample>,
    ) -> bool {
        if !self.current_draw() {
            self.frame_failed = true;
            return false;
        }
        self.gpu_reads.record(sample);
        true
    }
    fn set_output_context(&mut self, context: OutputRenderContext) {
        self.set_context(context);
    }
    fn prepare_damage(&mut self, damage: &Region, samples: &[Rect]) {
        self.prepare_frame_damage(damage, samples, false);
    }
    fn prepare_scene_damage(&mut self, damage: &Region, samples: &[Rect], allow_sparse: bool) {
        self.prepare_frame_damage(damage, samples, allow_sparse);
    }
    fn draws_into(&self, logical: Rect) -> bool {
        self.state.draws_into(logical) && self.sparse_output_intersects(logical)
    }
    fn repaints(&self, logical: Rect) -> bool {
        self.frame_repaints(logical)
    }
    fn can_reuse_texture(&self, texture: &dyn Texture) -> bool {
        texture.downcast_ref::<GlTexture>().is_some_and(|gl| {
            Rc::ptr_eq(gl.context(), &self.context)
                && compatible_working_texture(gl, self.state.output_context())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{
        egl_context::EglContext, egl_render_target::EglRenderTarget, texture::PixelFormat,
    };
    use std::cell::RefCell;

    #[test]
    fn independent_quads_stream_only_four_corners() {
        let context = EglContext::create_surfaceless(8).unwrap();
        let size = Size::new(8, 8);
        let target = Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&context, size).unwrap(),
        ));
        let mut renderer = EglRenderer::new(context.clone());
        renderer.set_output_context(OutputRenderContext {
            output_id: "quad".into(),
            logical_viewport: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        });
        assert!(renderer.begin_frame(target.clone()));
        let vertex_buffer = renderer.buffers.as_ref().unwrap().vertex;
        let gl = context.gl().unwrap();
        let buffer_size = || unsafe {
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vertex_buffer));
            let bytes = gl.get_buffer_parameter_i32(glow::ARRAY_BUFFER, glow::BUFFER_SIZE);
            gl.bind_buffer(glow::ARRAY_BUFFER, None);
            bytes
        };
        let texture = renderer
            .uploader()
            .create(Size::new(1, 1), &[255; 4], 4, PixelFormat::Bgrx8888)
            .unwrap();
        renderer.draw_texture(texture.as_ref(), Rect::from(size), 1.);
        let textured_bytes = buffer_size();
        renderer.fill_rect(
            Rect::from(size),
            Color {
                r: 1.,
                g: 0.,
                b: 0.,
                a: 1.,
            },
        );
        assert_eq!((textured_bytes, buffer_size()), (64, 32));
        assert!(renderer.end_frame(&target));
    }
}
