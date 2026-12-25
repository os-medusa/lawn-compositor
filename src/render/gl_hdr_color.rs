// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original GL HDR color helpers and per-output FP16 working framebuffer.
//! Source shaders perform layer decoding, premultiplied blending, and final
//! encoded resolve; no substitute color pipeline.
#![allow(unsafe_code)]
use super::{
    color_description::{ColorDescription, OutputColorMode},
    color_transform::ColorTransform,
    egl_context::EglContext,
    egl_renderer::EglRenderer,
    gl_program::{GlProgram, fragment_precision_defines, managed_fragment},
    gl_texture::GlTexture,
    hdr_color,
    output_render_context::OutputRenderContext,
    renderer::Color,
    shaders,
};
use glow::HasContext;
use lawn_toolkit::base::geometry::{Rect, Size};
use std::rc::Rc;

pub fn requires_color_management(context: &OutputRenderContext) -> bool {
    context.has_hdr_content || context.color_mode == OutputColorMode::HdrPq
}
pub fn working_reference_white(context: &OutputRenderContext) -> f32 {
    if context.color_mode != OutputColorMode::HdrPq {
        1.
    } else {
        context.reference_white.clamp(1., context.peak_luminance) / 100.
    }
}
pub fn layer_description(
    texture: &GlTexture,
    source: ColorDescription,
    context: &OutputRenderContext,
) -> [f32; 4] {
    if let Some(working) = texture.properties().working_color.get() {
        let transfer = match (working, context.color_mode) {
            (OutputColorMode::HdrPq, OutputColorMode::Sdr) => -2.,
            (OutputColorMode::Sdr, OutputColorMode::HdrPq) => -3.,
            _ => -1.,
        };
        return [texture.properties().working_white.get(), transfer, -1., 0.];
    }
    let hdr = context.color_mode == OutputColorMode::HdrPq;
    let curve = hdr_color::source_shoulder(
        source,
        if hdr {
            context.peak_luminance as f64
        } else {
            hdr_color::SDR_PEAK
        },
        if hdr {
            context.reference_white as f64
        } else {
            0.
        },
    );
    [
        source.primaries as u32 as f32,
        source.transfer as u32 as f32,
        curve.knee as f32,
        curve.inverse_span as f32,
    ]
}
pub fn compatible_working_texture(texture: &GlTexture, context: &OutputRenderContext) -> bool {
    match texture.properties().working_color.get() {
        None => !requires_color_management(context),
        Some(working) => {
            requires_color_management(context)
                && working == context.color_mode
                && texture.properties().working_white.get() == working_reference_white(context)
                && (context.color_mode == OutputColorMode::Sdr
                    || texture.properties().working_peak.get() == context.peak_luminance)
        }
    }
}
pub fn solid_color(color: Color, context: &OutputRenderContext) -> [f32; 4] {
    hdr_color::to_working(
        [
            f64::from(color.r * color.a),
            f64::from(color.g * color.a),
            f64::from(color.b * color.a),
            f64::from(color.a),
        ],
        ColorDescription::default(),
        context.color_mode,
        f64::from(working_reference_white(context) * 100.),
        1000.,
    )
    .map(|x| x as f32)
}
pub fn has_ten_bit_framebuffer(gl: &glow::Context) -> bool {
    [glow::RED_BITS, glow::GREEN_BITS, glow::BLUE_BITS]
        .into_iter()
        .all(|p| unsafe { gl.get_parameter_i32(p) >= 10 })
}

pub(super) struct ProbeBindings {
    context: Rc<EglContext>,
    split: bool,
    draw: Option<glow::Framebuffer>,
    read: Option<glow::Framebuffer>,
    texture: Option<glow::Texture>,
    unpack: Option<glow::Buffer>,
}
impl ProbeBindings {
    pub(super) fn new(context: &Rc<EglContext>) -> Option<Self> {
        let gl = context.gl()?;
        let split = context.info().version.starts_with("OpenGL ES 3");
        Some(unsafe {
            Self {
                context: context.clone(),
                split,
                draw: gl.get_parameter_framebuffer(if split {
                    glow::DRAW_FRAMEBUFFER_BINDING
                } else {
                    glow::FRAMEBUFFER_BINDING
                }),
                read: if split {
                    gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING)
                } else {
                    None
                },
                texture: gl.get_parameter_texture(glow::TEXTURE_BINDING_2D),
                unpack: if split {
                    gl.get_parameter_buffer(glow::PIXEL_UNPACK_BUFFER_BINDING)
                } else {
                    None
                },
            }
        })
    }
}
impl Drop for ProbeBindings {
    fn drop(&mut self) {
        if let Some(gl) = self.context.gl() {
            unsafe {
                gl.bind_framebuffer(
                    if self.split {
                        glow::DRAW_FRAMEBUFFER
                    } else {
                        glow::FRAMEBUFFER
                    },
                    self.draw,
                );
                if self.split {
                    gl.bind_framebuffer(glow::READ_FRAMEBUFFER, self.read);
                    gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, self.unpack);
                }
                gl.bind_texture(glow::TEXTURE_2D, self.texture);
            }
        }
    }
}
struct WorkingFrame {
    context: Rc<EglContext>,
    size: Size,
    texture: glow::Texture,
    framebuffer: glow::Framebuffer,
}
impl WorkingFrame {
    fn new(context: &Rc<EglContext>, size: Size) -> Option<Self> {
        let gl = context.gl()?;
        let limit = unsafe { gl.get_parameter_i32(glow::MAX_TEXTURE_SIZE) };
        if size.is_empty() || size.width > limit || size.height > limit {
            return None;
        }
        let _restore = ProbeBindings::new(context)?;
        unsafe {
            gl.bind_buffer(glow::PIXEL_UNPACK_BUFFER, None);
            let texture = gl.create_texture().ok()?;
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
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
                glow::RGBA16F as i32,
                size.width,
                size.height,
                0,
                glow::RGBA,
                glow::HALF_FLOAT,
                glow::PixelUnpackData::Slice(None),
            );
            let framebuffer = match gl.create_framebuffer() {
                Ok(fb) => fb,
                Err(_) => {
                    gl.delete_texture(texture);
                    return None;
                }
            };
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(framebuffer));
            gl.framebuffer_texture_2d(
                glow::FRAMEBUFFER,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(texture),
                0,
            );
            if gl.check_framebuffer_status(glow::FRAMEBUFFER) != glow::FRAMEBUFFER_COMPLETE
                || context.checked_gl_error() != glow::NO_ERROR
            {
                gl.delete_framebuffer(framebuffer);
                gl.delete_texture(texture);
                return None;
            }
            Some(Self {
                context: context.clone(),
                size,
                texture,
                framebuffer,
            })
        }
    }
}
impl Drop for WorkingFrame {
    fn drop(&mut self) {
        if let Ok(_scope) = self.context.scoped_current() {
            if let Some(gl) = self.context.gl() {
                unsafe {
                    gl.delete_framebuffer(self.framebuffer);
                    gl.delete_texture(self.texture);
                }
            }
        }
    }
}
pub(super) struct ManagedPrograms {
    pub texture: GlProgram,
    pub cross_fade: GlProgram,
    pub external: Option<GlProgram>,
    pub resolve: GlProgram,
}
impl ManagedPrograms {
    fn new(context: &Rc<EglContext>, has_external: bool) -> Option<Self> {
        let create = |body, extensions| {
            GlProgram::create(
                context.clone(),
                shaders::TEXTURE_VERTEX_SHADER,
                &managed_fragment(body, extensions),
            )
            .ok()
        };
        let texture = create(shaders::TEXTURE_FRAGMENT_SHADER, "")?;
        let cross_fade = create(shaders::CROSSFADE_FRAGMENT_SHADER, "")?;
        let external = if has_external {
            Some(create(
                shaders::EXTERNAL_FRAGMENT_SHADER,
                shaders::EXTERNAL_EXTENSION,
            )?)
        } else {
            None
        };
        let resolve = GlProgram::create(
            context.clone(),
            shaders::TEXTURE_VERTEX_SHADER,
            &[
                "precision highp float;\n",
                shaders::HDR_COLOR,
                shaders::HDR_RESOLVE_FRAGMENT_SHADER,
            ]
            .concat(),
        )
        .ok()?;
        let gl = context.gl()?;
        unsafe {
            for p in std::iter::once(&texture).chain(external.iter()) {
                gl.use_program(p.name());
                gl.uniform_1_i32(p.uniform("uTexture").as_ref(), 0);
            }
            gl.use_program(cross_fade.name());
            gl.uniform_1_i32(cross_fade.uniform("uFromTexture").as_ref(), 0);
            gl.uniform_1_i32(cross_fade.uniform("uToTexture").as_ref(), 1);
        }
        Some(Self {
            texture,
            cross_fade,
            external,
            resolve,
        })
    }
}
#[derive(Default)]
pub(super) struct ManagedColor {
    supported: Option<bool>,
    pub programs: Option<ManagedPrograms>,
    working: Option<WorkingFrame>,
    spares: Vec<WorkingFrame>,
}
impl ManagedColor {
    pub fn initialize(&mut self, context: &Rc<EglContext>, external: bool) -> bool {
        if let Some(supported) = self.supported {
            return supported;
        }
        self.supported = Some(false);
        if !context.info().version.starts_with("OpenGL ES 3")
            || (!context.supports_gl("GL_EXT_color_buffer_float")
                && !context.supports_gl("GL_EXT_color_buffer_half_float"))
            || fragment_precision_defines(context).is_empty()
            || !self.ensure_working(context, Size::new(1, 1))
        {
            return false;
        }
        let Some(programs) = ManagedPrograms::new(context, external) else {
            return false;
        };
        self.programs = Some(programs);
        self.supported = Some(true);
        true
    }
    pub fn ensure_working(&mut self, context: &Rc<EglContext>, size: Size) -> bool {
        if self.working.as_ref().is_some_and(|f| f.size == size) {
            return true;
        }
        let frame = if let Some(index) = self.spares.iter().position(|f| f.size == size) {
            self.spares.remove(index)
        } else {
            let Some(frame) = WorkingFrame::new(context, size) else {
                return false;
            };
            frame
        };
        if let Some(old) = self.working.replace(frame) {
            self.spares.insert(0, old);
        }
        let mut bytes = 0u64;
        let mut keep = 0;
        for frame in &self.spares {
            bytes = bytes.saturating_add((frame.size.area() as u64).saturating_mul(8));
            if keep > 0 && (bytes > 128 * 1024 * 1024 || keep >= 3) {
                break;
            }
            keep += 1;
        }
        self.spares.truncate(keep);
        true
    }
    pub fn bind_working(&self, gl: &glow::Context) -> bool {
        let Some(frame) = &self.working else {
            return false;
        };
        unsafe {
            gl.bind_framebuffer(glow::FRAMEBUFFER, Some(frame.framebuffer));
        }
        true
    }
    pub fn texture(&self) -> Option<glow::Texture> {
        self.working.as_ref().map(|f| f.texture)
    }
}
impl EglRenderer {
    pub fn supports_hdr_output<T: super::egl_renderer::SceneRenderTarget + 'static>(
        &mut self,
        target: &Rc<std::cell::RefCell<T>>,
    ) -> bool {
        if self.current.is_some() && !self.same_target(target) {
            return false;
        }
        let context = self.context.clone();
        let previous = context.current_binding();
        let size = {
            let guard = target.borrow();
            if !guard.make_current_for_probe(&context) {
                return false;
            }
            guard.size()
        };
        let result = (|| {
            let Some(_bindings) = ProbeBindings::new(&context) else {
                return false;
            };
            let Some(gl) = context.gl() else {
                return false;
            };
            unsafe {
                gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            }
            has_ten_bit_framebuffer(gl)
                && self.initialize_managed_color()
                && self.managed.ensure_working(&context, size)
        })();
        context.restore_binding(previous);
        result
    }
    pub(super) fn resolve_working_color(
        &self,
        texture: glow::Texture,
        size: Size,
        context: &OutputRenderContext,
        gains: ColorTransform,
        repaint: Option<Rect>,
    ) -> bool {
        let Some(program) = self.managed.programs.as_ref().map(|p| &p.resolve) else {
            return false;
        };
        let Some(gl) = self.context.gl() else {
            return false;
        };
        if size.is_empty() {
            return false;
        }
        let pq = context.color_mode == OutputColorMode::HdrPq;
        let peak = if pq {
            context.peak_luminance / 100.
        } else {
            1.
        };
        unsafe {
            gl.viewport(0, 0, size.width, size.height);
            if let Some(rect) = repaint {
                let r = rect.intersected(Rect::from(size));
                gl.enable(glow::SCISSOR_TEST);
                gl.scissor(
                    r.x(),
                    size.height - r.y() - r.height(),
                    r.width(),
                    r.height(),
                );
            } else {
                gl.disable(glow::SCISSOR_TEST);
            }
            gl.disable(glow::BLEND);
            gl.use_program(program.name());
            gl.uniform_1_i32(program.uniform("uTexture").as_ref(), 0);
            gl.uniform_1_f32(program.uniform("uPqOutput").as_ref(), f32::from(pq));
            gl.uniform_1_f32(program.uniform("uPeak").as_ref(), peak);
            gl.uniform_3_f32(
                program.uniform("uOutputGains").as_ref(),
                gains.red,
                gains.green,
                gains.blue,
            );
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        }
        self.draw_arrays(
            gl,
            &[-1., -1., 1., -1., -1., 1., 1., 1.],
            Some(&[0., 0., 1., 0., 0., 1., 1., 1.]),
            None,
            glow::TRIANGLE_STRIP,
        );
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, None);
            if repaint.is_some() {
                gl.disable(glow::SCISSOR_TEST);
            }
            self.context.checked_gl_error() == glow::NO_ERROR
        }
    }
}
