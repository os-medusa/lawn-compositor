// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
#![allow(unsafe_code)]
use glow::HasContext;
use lawn_compositor::render::{
    egl_context::EglContext,
    egl_render_target::EglRenderTarget,
    egl_renderer::EglRenderer,
    output_render_context::OutputRenderContext,
    renderer::{Color, Renderer, ShadowLobe},
    rounded_shape::RoundedShape,
    texture::Texture,
};
use lawn_toolkit::{
    base::geometry::{Point, Rect, RectF, Size},
    ui::bitmap::Bitmap,
};
use std::{cell::RefCell, rc::Rc};
const BLACK: Color = Color {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 1.,
};
const RED: Color = Color {
    r: 1.,
    g: 0.,
    b: 0.,
    a: 1.,
};
const TRANSPARENT: Color = Color {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 0.,
};
struct Frame {
    context: Rc<EglContext>,
    renderer: EglRenderer,
}
impl Frame {
    fn new(size: Size) -> Self {
        let context = EglContext::create_surfaceless(8).unwrap();
        let target = Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&context, size).unwrap(),
        ));
        let mut renderer = EglRenderer::new(context.clone());
        renderer.set_output_context(OutputRenderContext {
            logical_viewport: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        });
        assert!(renderer.begin_frame(target));
        Self { context, renderer }
    }
    fn read(&mut self, texture: &dyn Texture, size: Size) -> Bitmap<'static> {
        self.renderer
            .render_to_image(size, |r| r.draw_texture(texture, Rect::from(size), 1.))
    }
}
#[link(name = "m")]
unsafe extern "C" {
    fn erfc(x: f64) -> f64;
}

#[test]
fn source_wide_lobes_follow_gaussian_across_straight_edge() {
    let mut f = Frame::new(Size::new(900, 650));
    for (sigma, scale) in [(24.0_f32, 1), (9., 2), (3.2, 1), (1.5, 2)] {
        // Source ShadowGeometry for a radius-zero centered lobe: exact
        // canonical straight-run dimensions (decoration slicing follows).
        let margin = (3. * sigma).ceil() as i32;
        let fixed = margin + 1;
        let canonical = Size::new(400.min(2 * fixed + 1), 300.min(2 * fixed + 1));
        let size = Size::new(
            (canonical.width + 2 * margin) * scale,
            (canonical.height + 2 * margin) * scale,
        );
        let edge = margin * scale;
        let caster = Rect::new(
            edge,
            edge,
            canonical.width * scale,
            canonical.height * scale,
        );
        let lobe = ShadowLobe {
            sigma: sigma * scale as f32,
            offset: Point::default(),
            opacity: 1.,
        };
        let texture = f
            .renderer
            .render_shadow(size, &[lobe], &mut |r| {
                assert_eq!(r.state().raster_scale(), 1.);
                r.fill_rect(caster, BLACK);
            })
            .expect("native shadow shader");
        let image = f.read(texture.as_ref(), size);
        assert_eq!(image.size(), size);
        let device_sigma = sigma as f64 * scale as f64;
        for x in (edge - (3. * device_sigma) as i32).max(0)..edge {
            let actual = (image.pixel(x, size.height / 2) >> 24) as f64;
            let expected = 255.
                * 0.5
                * unsafe {
                    erfc((edge as f64 - x as f64 - 0.5) / (device_sigma * std::f64::consts::SQRT_2))
                };
            assert!(
                (actual - expected).abs() <= 3.,
                "sigma {sigma} scale {scale} x {x}: {actual}, {expected}"
            );
        }
        for y in 0..size.height {
            for x in 0..size.width / 2 {
                let actual = (image.pixel(x, y) >> 24) as i32;
                let mirror = (image.pixel(size.width - 1 - x, y) >> 24) as i32;
                assert!(
                    (actual - mirror).abs() <= 2,
                    "sigma {sigma} scale {scale} x {x} y {y}: {actual}, {mirror}"
                );
            }
        }
        for y in caster.top()..caster.bottom() {
            for x in caster.left()..caster.right() {
                assert_eq!(image.pixel(x, y), 0, "caster aperture");
            }
        }
    }
}
#[test]
fn source_shadow_ignores_keeps_callers_clip_scale_and_output() {
    let mut f = Frame::new(Size::new(900, 650));
    let size = Size::new(192, 160);
    let caster = Rect::new(36, 36, 120, 88);
    let lobes = [
        ShadowLobe {
            sigma: 10.,
            offset: Point::new(1, 6),
            opacity: 0.6,
        },
        ShadowLobe {
            sigma: 3.,
            offset: Point::new(0, 1),
            opacity: 0.3,
        },
    ];
    let mut paint = |r: &mut dyn Renderer| {
        assert!(r.state().rounded_clips().is_empty());
        assert_eq!(r.state().raster_scale(), 1.);
        r.push_rounded_clip(RoundedShape {
            bounds: RectF::from(caster),
            radius: 14.,
            ..Default::default()
        });
        r.fill_rect(caster, BLACK);
        r.pop_rounded_clip();
    };
    let plain = f.renderer.render_shadow(size, &lobes, &mut paint).unwrap();
    let expected = f.read(plain.as_ref(), size);
    assert_eq!(expected.size(), size);
    assert!((expected.pixel(caster.x(), caster.y()) >> 24) > 0);
    assert_eq!(expected.pixel(caster.center().x, caster.center().y), 0);
    f.renderer.clear(TRANSPARENT);
    f.renderer.state_mut().set_raster_scale(1.5);
    f.renderer.push_rounded_clip(RoundedShape {
        bounds: RectF::new(0., 0., 10., 10.),
        radius: 5.,
        ..Default::default()
    });
    let texture = f.renderer.render_shadow(size, &lobes, &mut paint).unwrap();
    assert_eq!(f.renderer.state().raster_scale(), 1.5);
    assert_eq!(f.renderer.state().rounded_clips().len(), 1);
    f.renderer.fill_rect(Rect::new(0, 0, 40, 40), RED);
    f.renderer.pop_rounded_clip();
    f.renderer.state_mut().set_raster_scale(1.);
    assert_eq!(f.read(texture.as_ref(), size).bits(), expected.bits());
    let gl = f.context.gl().unwrap();
    for (x, y, expected) in [(7, 7, [255, 0, 0, 255]), (20, 20, [0, 0, 0, 0])] {
        let mut rgba = [0; 4];
        unsafe {
            gl.read_pixels(
                x,
                650 - y - 1,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut rgba)),
            );
            assert_eq!(gl.get_error(), glow::NO_ERROR);
        }
        assert_eq!(rgba, expected);
    }
    assert!(
        f.renderer
            .render_shadow(Size::default(), &lobes, &mut |_| panic!("empty shadow"))
            .is_none()
    );
}
#[test]
fn zero_sigma_offset_and_opacity_have_exact_outer_caster_aperture() {
    let mut f = Frame::new(Size::new(64, 64));
    let size = Size::new(40, 36);
    let caster = Rect::new(10, 10, 12, 12);
    let lobes = [
        ShadowLobe {
            sigma: 0.,
            offset: Point::new(0, 3),
            opacity: 0.5,
        },
        ShadowLobe {
            sigma: 0.,
            offset: Point::new(0, 3),
            opacity: 0.5,
        },
        ShadowLobe {
            sigma: 0.,
            offset: Point::new(-4, 0),
            opacity: 0.,
        },
    ];
    let tex = f
        .renderer
        .render_shadow(size, &lobes, &mut |r| r.fill_rect(caster, BLACK))
        .unwrap();
    let image = f.read(tex.as_ref(), size);
    for y in 0..size.height {
        for x in 0..size.width {
            let pixel = image.pixel(x, y);
            assert_eq!(pixel & 0xffffff, 0);
            let a = (pixel >> 24) as i32;
            let want = if (10..22).contains(&x) && (22..25).contains(&y) {
                191
            } else {
                0
            };
            assert!((a - want).abs() <= 1, "{x},{y}: {a}, {want}");
        }
    }
}
