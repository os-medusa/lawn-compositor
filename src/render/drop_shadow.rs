// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original DropShadow, GPU half-size levels and separable Gaussian lobes.
#![allow(unsafe_code)]
use super::{
    damage::K_GAUSSIAN_MAX_REACH, egl_context::EglContext, egl_renderer::EglRenderer,
    gaussian_kernel::set_gaussian_kernel, gl_program::GlProgram, gl_texture::GlTexture,
    renderer::ShadowLobe, shaders, texture::Texture,
};
use glow::HasContext;
use lawn_toolkit::base::geometry::{Point, PointF, Rect, RectF, Size};
use std::rc::Rc;

const MAX_SIGMA: f32 = 8.;
pub(super) struct DropShadow {
    program: GlProgram,
}
struct Blurred {
    texture: Box<dyn Texture>,
    factor: i32,
    offset: Point,
    opacity: f32,
}
impl DropShadow {
    pub(super) fn initialize(context: &Rc<EglContext>) -> Option<Self> {
        Some(Self {
            program: GlProgram::create(
                context.clone(),
                shaders::TEXTURE_VERTEX_SHADER,
                shaders::BLUR_FRAGMENT_SHADER,
            )
            .ok()?,
        })
    }
    pub(super) fn render(
        &self,
        renderer: &mut EglRenderer,
        size: Size,
        lobes: &[ShadowLobe],
        paint_caster: impl FnOnce(&mut EglRenderer),
    ) -> Option<Box<dyn Texture>> {
        if size.is_empty() {
            return None;
        }
        let mut caster = None;
        if !renderer.render_to_texture(&mut caster, Rect::from(size), Rect::default(), paint_caster)
        {
            return None;
        }
        let mut levels = vec![caster?];
        let context = renderer.context().clone();
        let gl = context.gl()?;
        let mut blurred = Vec::new();
        for lobe in lobes {
            if lobe.opacity <= 0. {
                continue;
            }
            let mut level = 0usize;
            let mut sigma = lobe.sigma.max(0.);
            if !sigma.is_finite() {
                return None;
            }
            while sigma > MAX_SIGMA {
                sigma /= 2.;
                level += 1;
            }
            let factor = 1i32.checked_shl(level as u32).filter(|&f| f > 0)?;
            while levels.len() <= level {
                let source = levels.last()?;
                let half = Size::new(
                    (source.size().width + 1) / 2,
                    (source.size().height + 1) / 2,
                );
                let mut reduced = None;
                if !renderer.render_to_texture(
                    &mut reduced,
                    Rect::from(half),
                    Rect::default(),
                    |r| {
                        unsafe {
                            gl.use_program(self.program.name());
                            gl.disable(glow::BLEND);
                        }
                        set_gaussian_kernel(gl, &self.program, 0., 0., 0., K_GAUSSIAN_MAX_REACH);
                        self.draw(
                            r,
                            source.as_ref(),
                            RectF::from(Rect::from(half)),
                            half,
                            PointF::new(
                                2. * half.width as f64 / source.size().width as f64,
                                2. * half.height as f64 / source.size().height as f64,
                            ),
                        );
                    },
                ) {
                    return None;
                }
                levels.push(reduced?);
            }
            let source = &levels[level];
            let reduced = source.size();
            let reach = (3. * sigma).ceil() as i32;
            let pass = |renderer: &mut EglRenderer,
                        input: &dyn Texture,
                        output: &mut Option<Box<dyn Texture>>,
                        step_x: f32,
                        step_y: f32| {
                renderer.render_to_texture(output, Rect::from(reduced), Rect::default(), |r| {
                    unsafe {
                        gl.use_program(self.program.name());
                        gl.disable(glow::BLEND);
                    }
                    set_gaussian_kernel(gl, &self.program, sigma, step_x, step_y, reach);
                    self.draw(
                        r,
                        input,
                        RectF::from(Rect::from(reduced)),
                        reduced,
                        PointF::new(1., 1.),
                    );
                })
            };
            let mut horizontal = None;
            let mut vertical = None;
            if !pass(
                renderer,
                source.as_ref(),
                &mut horizontal,
                1. / reduced.width as f32,
                0.,
            ) || !pass(
                renderer,
                horizontal.as_deref()?,
                &mut vertical,
                0.,
                1. / reduced.height as f32,
            ) {
                return None;
            }
            blurred.push(Blurred {
                texture: vertical?,
                factor,
                offset: lobe.offset,
                opacity: lobe.opacity,
            });
        }
        let mut result = None;
        if !renderer.render_to_texture(&mut result, Rect::from(size), Rect::default(), |r| {
            unsafe {
                gl.use_program(self.program.name());
                gl.enable(glow::BLEND);
                gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            }
            set_gaussian_kernel(gl, &self.program, 0., 0., 0., K_GAUSSIAN_MAX_REACH);
            for lobe in &blurred {
                unsafe {
                    gl.uniform_1_f32(self.program.uniform("uCenterWeight").as_ref(), lobe.opacity);
                }
                let covered = lobe.texture.size();
                self.draw(
                    r,
                    lobe.texture.as_ref(),
                    RectF::new(
                        lobe.offset.x as f64,
                        -(lobe.offset.y as f64),
                        covered.width as f64 * lobe.factor as f64,
                        covered.height as f64 * lobe.factor as f64,
                    ),
                    size,
                    PointF::new(1., 1.),
                );
            }
            // Outer blur style: subtract original caster's coverage.
            unsafe {
                gl.uniform_1_f32(self.program.uniform("uCenterWeight").as_ref(), 1.);
                gl.blend_func(glow::ZERO, glow::ONE_MINUS_SRC_ALPHA);
            }
            self.draw(
                r,
                levels[0].as_ref(),
                RectF::from(Rect::from(size)),
                size,
                PointF::new(1., 1.),
            );
            unsafe {
                gl.disable(glow::BLEND);
            }
        }) {
            return None;
        }
        result
    }
    fn draw(
        &self,
        renderer: &EglRenderer,
        texture: &dyn Texture,
        rect: RectF,
        viewport: Size,
        extent: PointF,
    ) {
        let Some(texture) = texture.downcast_ref::<GlTexture>() else {
            return;
        };
        let Some(gl) = renderer.context().gl() else {
            return;
        };
        let x0 = (rect.left() / viewport.width as f64 * 2. - 1.) as f32;
        let x1 = (rect.right() / viewport.width as f64 * 2. - 1.) as f32;
        let y0 = (rect.top() / viewport.height as f64 * 2. - 1.) as f32;
        let y1 = (rect.bottom() / viewport.height as f64 * 2. - 1.) as f32;
        let s = extent.x as f32;
        let t = extent.y as f32;
        unsafe {
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture.name()));
            gl.uniform_1_i32(self.program.uniform("uTexture").as_ref(), 0);
        }
        renderer.draw_arrays(
            gl,
            &[x0, y0, x1, y0, x0, y1, x1, y1],
            Some(&[0., 0., s, 0., 0., t, s, t]),
            None,
            glow::TRIANGLE_STRIP,
        );
        unsafe {
            gl.bind_texture(glow::TEXTURE_2D, None);
        }
    }
}
