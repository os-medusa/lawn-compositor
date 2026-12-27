// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original BackdropFilter::blitReduced/captureBackdrop, GPU only. The
//! captured textures are the inputs to the source separable blur pass.
#![allow(unsafe_code)]
use super::{
    egl_context::EglContext,
    egl_renderer::EglRenderer,
    gl_render_pass::BackdropSource,
    gl_texture::{GlTexture, owned_backdrop_bytes},
    renderer::Renderer,
    texture::{PixelFormat, Texture},
};
use glow::HasContext;
use lawn_toolkit::base::{
    geometry::{Point, Rect, RectF, Size},
    transform::AffineTransform,
};
use std::rc::Rc;

#[derive(Default)]
pub struct BackdropCapture {
    capture: Option<Box<dyn Texture>>,
    opaque_capture: Option<GlTexture>,
    pub source: Option<Box<dyn Texture>>,
}
fn source_rect(source: &BackdropSource) -> Rect {
    Rect::from_origin_size(
        Point::new(
            source.offset.x.round() as i32,
            source.offset.y.round() as i32,
        ),
        source.oriented(),
    )
}
fn blit_reduced(
    context: &EglContext,
    source: &BackdropSource,
    coverage: Rect,
    reduced: Size,
    destination: Option<glow::Framebuffer>,
) -> bool {
    if source.transform != 0
        || !context.info().version.starts_with("OpenGL ES 3")
        || !source_rect(source).contains_rect(coverage)
    {
        return false;
    }
    let Some(gl) = context.gl() else {
        return false;
    };
    let mut viewport = [0; 4];
    unsafe {
        gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
    }
    if viewport[2] < reduced.width || viewport[3] < reduced.height {
        return false;
    }
    let physical = source.framebuffer_rect(coverage);
    let top = viewport[1] + viewport[3];
    unsafe {
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, source.framebuffer);
        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, destination);
        gl.blit_framebuffer(
            physical.x(),
            physical.y(),
            physical.right(),
            physical.bottom(),
            viewport[0],
            top - reduced.height,
            viewport[0] + reduced.width,
            top,
            glow::COLOR_BUFFER_BIT,
            if reduced == coverage.size() {
                glow::NEAREST
            } else {
                glow::LINEAR
            },
        );
        gl.bind_framebuffer(glow::FRAMEBUFFER, destination);
        context.checked_gl_error() == glow::NO_ERROR
    }
}
fn opaque_capture(context: &Rc<EglContext>, size: Size) -> Option<GlTexture> {
    let gl = context.gl()?;
    let name = unsafe { gl.create_texture().ok()? };
    let texture = unsafe {
        GlTexture::from_owned_name(
            context.clone(),
            name,
            size,
            PixelFormat::Rgbx8888,
            glow::TEXTURE_2D,
        )
    };
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, Some(name));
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
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGB as i32,
            size.width,
            size.height,
            0,
            glow::RGB,
            glow::UNSIGNED_BYTE,
            glow::PixelUnpackData::Slice(None),
        );
        if context.checked_gl_error() != glow::NO_ERROR {
            return None;
        }
    }
    texture.properties().inverted.set(true);
    Some(texture)
}
impl BackdropCapture {
    pub(super) fn bytes(&self) -> u64 {
        owned_backdrop_bytes(self.capture.as_deref())
            + owned_backdrop_bytes(self.opaque_capture.as_ref().map(|t| t as &dyn Texture))
            + owned_backdrop_bytes(self.source.as_deref())
    }

    pub(super) fn label_textures(&self) {
        for texture in [
            self.capture.as_deref(),
            self.opaque_capture.as_ref().map(|t| t as &dyn Texture),
            self.source.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            texture.metadata().label.set(Some("glass"));
        }
    }

    /// Texels are the top-down partial damage in the reduced target. The
    /// rest of an existing same-sized source remains untouched. Like the
    /// original caller, enter with device raster scale one and rounded
    /// clips cleared (BackdropFilter restores them around this stage).
    pub fn capture_backdrop(
        &mut self,
        renderer: &mut EglRenderer,
        sources: &[BackdropSource],
        coverage: Rect,
        reduced: Size,
        allocated_bounds: Rect,
        texels: Rect,
    ) -> bool {
        if coverage.is_empty()
            || reduced.is_empty()
            || allocated_bounds.is_empty()
            || renderer.state().color_managed()
            || sources.is_empty()
        {
            return false;
        }
        let reduced_bounds = Rect::from(reduced);
        let copied = if texels.is_empty() {
            coverage
        } else {
            let sx = coverage.width() as f64 / reduced.width as f64;
            let sy = coverage.height() as f64 / reduced.height as f64;
            Rect::from_edges(
                coverage.left() + (texels.left() as f64 * sx).floor() as i32 - 1,
                coverage.top() + (texels.top() as f64 * sy).floor() as i32 - 1,
                coverage.left() + (texels.right() as f64 * sx).ceil() as i32 + 1,
                coverage.top() + (texels.bottom() as f64 * sy).ceil() as i32 + 1,
            )
            .intersected(coverage)
        };
        let context = renderer.context().clone();
        let Some(gl) = context.gl() else {
            return false;
        };
        let mut complete = true;
        let capture = &mut self.capture;
        let opaque = &mut self.opaque_capture;
        renderer.render_to_texture(&mut self.source, allocated_bounds, texels, |r| {
            let destination = unsafe { gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING) };
            let first = usize::from(blit_reduced(
                &context,
                &sources[0],
                coverage,
                reduced,
                destination,
            ));
            for source in &sources[first..] {
                let area = (if source.transform != 0 {
                    coverage
                } else {
                    copied
                })
                .intersected(source_rect(source));
                if area.is_empty() {
                    continue;
                }
                let sx = reduced.width as f64 / coverage.width() as f64;
                let sy = reduced.height as f64 / coverage.height() as f64;
                if let Some(texture) = source.texture.as_ref().filter(|_| source.transform == 0) {
                    let content = texture.properties().content_pixels.get();
                    let content = if content.is_empty() {
                        RectF::from(Rect::from(source.size))
                    } else {
                        content
                    };
                    r.draw_texture_f(
                        texture,
                        RectF::new(
                            (source.offset.x + content.x() - coverage.x() as f64) * sx,
                            (source.offset.y + content.y() - coverage.y() as f64) * sy,
                            content.width() * sx,
                            content.height() * sy,
                        ),
                        1.,
                    );
                    continue;
                }
                let physical = source.framebuffer_rect(area);
                let capture_size = if source.transform != 0 {
                    physical.size()
                } else {
                    coverage.size()
                };
                let alpha_bits = unsafe {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, source.framebuffer);
                    let alpha = gl.get_parameter_i32(glow::ALPHA_BITS);
                    gl.bind_framebuffer(glow::FRAMEBUFFER, destination);
                    alpha
                };
                let texture = if alpha_bits == 0 {
                    if opaque.as_ref().is_none_or(|t| t.size() != capture_size) {
                        *opaque = opaque_capture(&context, capture_size);
                    }
                    opaque.as_ref()
                } else {
                    let cleared = if source.transform != 0 {
                        Rect::default()
                    } else {
                        copied.translated(-coverage.x(), -coverage.y())
                    };
                    if !r.render_to_texture(capture, Rect::from(capture_size), cleared, |_| {}) {
                        complete = false;
                        break;
                    }
                    capture
                        .as_deref()
                        .and_then(|t| t.downcast_ref::<GlTexture>())
                };
                let Some(texture) = texture else {
                    complete = false;
                    break;
                };
                unsafe {
                    gl.bind_framebuffer(glow::FRAMEBUFFER, source.framebuffer);
                    gl.bind_texture(glow::TEXTURE_2D, Some(texture.name()));
                    let (x, y) = if source.transform != 0 {
                        (0, 0)
                    } else {
                        (
                            area.x() - coverage.x(),
                            coverage.height() - (area.y() - coverage.y()) - area.height(),
                        )
                    };
                    gl.copy_tex_sub_image_2d(
                        glow::TEXTURE_2D,
                        0,
                        x,
                        y,
                        physical.x(),
                        physical.y(),
                        physical.width(),
                        physical.height(),
                    );
                    gl.bind_framebuffer(glow::FRAMEBUFFER, destination);
                    if context.checked_gl_error() != glow::NO_ERROR {
                        complete = false;
                        break;
                    }
                }
                if source.transform == 0 {
                    r.draw_texture(texture, reduced_bounds, 1.);
                    continue;
                }
                let upright = RectF::new(
                    (area.x() - coverage.x()) as f64 * sx,
                    (area.y() - coverage.y()) as f64 * sy,
                    area.width() as f64 * sx,
                    area.height() as f64 * sy,
                );
                let (w, h) = if source.transform % 2 == 1 {
                    (upright.height(), upright.width())
                } else {
                    (upright.width(), upright.height())
                };
                let center = upright.center();
                let lying = RectF::new(center.x - w / 2., center.y - h / 2., w, h);
                let mut turn = AffineTransform::default();
                turn.translate(center.x, center.y);
                turn.rotate(if source.transform == 1 {
                    90.
                } else if source.transform == 2 {
                    180.
                } else {
                    -90.
                });
                turn.translate(-center.x, -center.y);
                r.draw_texture_transformed(texture, lying, &turn, 1.);
            }
        }) && complete
    }
}
