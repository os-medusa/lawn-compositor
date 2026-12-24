// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
#![allow(unsafe_code)]

use glow::HasContext;
use lawn_compositor::{
    render::{
        color_description::{ColorDescription, ColorTransfer, OutputColorMode},
        damage::physical_damage,
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext,
        renderer::{Color, Renderer},
        rounded_shape::RoundedShape,
        texture::PixelFormat,
    },
    scene::{node_behavior::ColorNode, scene::Scene},
};
use lawn_toolkit::base::{
    geometry::{PointF, Rect, RectF, Size, SizeF},
    region::Region,
    transform::AffineTransform,
};
use std::{cell::RefCell, rc::Rc};
const RED: Color = Color {
    r: 1.,
    g: 0.,
    b: 0.,
    a: 1.,
};
const BLUE: Color = Color {
    r: 0.,
    g: 0.,
    b: 1.,
    a: 1.,
};
const GREEN: Color = Color {
    r: 0.,
    g: 1.,
    b: 0.,
    a: 1.,
};
const BLACK: Color = Color {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 1.,
};

struct Frame {
    context: Rc<EglContext>,
    target: Rc<RefCell<EglRenderTarget>>,
    renderer: EglRenderer,
    size: Size,
}
impl Frame {
    fn new(size: Size) -> Self {
        let context = EglContext::create_surfaceless(8).unwrap();
        let target = Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&context, size).unwrap(),
        ));
        let mut renderer = EglRenderer::new(context.clone());
        renderer.set_output_context(OutputRenderContext {
            output_id: "test".into(),
            logical_viewport: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        });
        assert!(renderer.begin_frame(target.clone()));
        Self {
            context,
            target,
            renderer,
            size,
        }
    }
    fn pixel(&self, x: i32, y: i32) -> [u8; 4] {
        let mut pixel = [0; 4];
        let gl = self.context.gl().unwrap();
        unsafe {
            gl.read_pixels(
                x,
                self.size.height - y - 1,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixel)),
            );
            assert_eq!(gl.get_error(), glow::NO_ERROR);
        }
        pixel
    }
}
#[test]
fn native_output_geometry_all_rotations_exact_scene_rect_pixels() {
    let size = Size::new(24, 16);
    let mut f = Frame::new(size);
    for transform in 0..4 {
        let logical = if transform % 2 == 0 {
            Size::new(12, 8)
        } else {
            Size::new(8, 12)
        };
        let viewport = Rect::new(-40, 10, logical.width, logical.height);
        let ctx = OutputRenderContext {
            output_id: "test".into(),
            logical_viewport: viewport,
            native_target_size: size,
            scale: 2.,
            transform,
            ..Default::default()
        };
        f.renderer.set_output_context(ctx.clone());
        f.renderer.clear(BLACK);
        // Negative-origin geometry is exercised directly; Scene color nodes
        // also exercise the actual existing Render trait, not a fake drawer.
        let rect = Rect::new(-38, 12, 3, 2);
        f.renderer.fill_rect(rect, RED);
        let mapped = physical_damage(&Region::from(rect), &ctx, size);
        for y in 0..size.height {
            for x in 0..size.width {
                assert_eq!(
                    f.pixel(x, y),
                    if mapped.intersects(Rect::new(x, y, 1, 1)) {
                        [255, 0, 0, 255]
                    } else {
                        [0, 0, 0, 255]
                    },
                    "rotation {transform} pixel {x},{y}"
                );
            }
        }
    }
    assert!(f.renderer.end_frame(&f.target));
    assert_eq!(f.renderer.frames_ended(), 1);
}

#[test]
fn native_existing_scene_draw_and_premultiplied_blend() {
    let mut f = Frame::new(Size::new(16, 16));
    let mut scene = Scene::default();
    scene.set_size(Size::new(16, 16));
    scene.set_background(RED);
    let node = ColorNode::create(Color { a: 0.5, ..BLUE }, "translucent");
    node.set_geometry(Rect::new(2, 2, 8, 8));
    scene.root().add_child(node).ok().unwrap();
    scene.render(&mut f.renderer);
    assert_eq!(f.pixel(0, 0), [255, 0, 0, 255]);
    let p = f.pixel(4, 4);
    assert!((127..=128).contains(&p[0]) && (127..=128).contains(&p[2]));
    assert_eq!(p[1], 0);
    assert_eq!(p[3], 255);
    f.renderer.push_rounded_clip(RoundedShape {
        bounds: RectF::new(1., 1., 14., 14.),
        radius: 4.,
        radius_scale: SizeF::new(1., 1.),
        excluded: false,
    });
    f.renderer.fill_rect(Rect::new(0, 0, 16, 16), GREEN);
    assert_eq!(f.pixel(8, 8), [0, 255, 0, 255]);
    assert_eq!(f.pixel(0, 0), [255, 0, 0, 255]);
    f.renderer.pop_rounded_clip();
    // Original clip overflow fails closed.
    for _ in 0..17 {
        f.renderer.push_rounded_clip(RoundedShape {
            bounds: RectF::new(0., 0., 16., 16.),
            ..Default::default()
        });
    }
    f.renderer.fill_rect(Rect::new(0, 0, 16, 16), BLUE);
    assert_eq!(f.pixel(8, 8), [0, 255, 0, 255]);
    for _ in 0..17 {
        f.renderer.pop_rounded_clip();
    }
}

#[test]
fn native_texture_pixels_bgr_mapping_and_opaque_dimming() {
    let mut f = Frame::new(Size::new(8, 8));
    f.renderer.clear(BLACK);
    // Original GL storage is raw BGR; source texture shader swizzles it.
    let data = [
        0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255,
    ];
    let t = f
        .renderer
        .uploader()
        .create(Size::new(2, 2), &data, 8, PixelFormat::Bgrx8888)
        .unwrap();
    f.renderer.draw_texture_mapped(
        t.as_ref(),
        Rect::new(2, 2, 2, 2),
        1.,
        &AffineTransform::default(),
    );
    assert_eq!(f.pixel(2, 2), [255, 0, 0, 255]);
    assert_eq!(f.pixel(3, 2), [0, 255, 0, 255]);
    assert_eq!(f.pixel(2, 3), [0, 0, 255, 255]);
    assert_eq!(f.pixel(3, 3), [255, 255, 255, 255]);
    f.renderer.state_mut().overwrite_opaque = true;
    f.renderer
        .draw_texture(t.as_ref(), Rect::new(2, 2, 2, 2), 0.5);
    let pixel = f.pixel(2, 2);
    assert!((127..=128).contains(&pixel[0]));
    assert_eq!(pixel[1..], [0, 0, 255]);
}

#[test]
fn native_grid_and_crossfade_source_programs() {
    let mut f = Frame::new(Size::new(8, 8));
    let red = f
        .renderer
        .uploader()
        .create(Size::new(1, 1), &[255, 0, 0, 255], 4, PixelFormat::Rgba8888)
        .unwrap();
    let blue = f
        .renderer
        .uploader()
        .create(Size::new(1, 1), &[0, 0, 255, 255], 4, PixelFormat::Rgba8888)
        .unwrap();
    f.renderer.clear(BLACK);
    let points = [
        PointF::new(1., 1.),
        PointF::new(6., 1.),
        PointF::new(1., 6.),
        PointF::new(6., 6.),
    ];
    f.renderer
        .draw_texture_grid(red.as_ref(), &points, 1, 1, 1.);
    assert_eq!(f.pixel(3, 3), [255, 0, 0, 255]);
    assert_eq!(f.pixel(0, 0), [0, 0, 0, 255]);
    f.renderer.draw_cross_fade(
        red.as_ref(),
        RectF::new(1., 1., 5., 5.),
        blue.as_ref(),
        RectF::new(1., 1., 5., 5.),
        0.5,
        1.,
    );
    let p = f.pixel(3, 3);
    assert!((127..=128).contains(&p[0]) && (127..=128).contains(&p[2]));
    assert_eq!(p[1], 0);
    assert_eq!(p[3], 255);
}

#[test]
fn native_missing_buffer_age_forces_complete_repaint_and_cancel_restores_scissor() {
    let mut f = Frame::new(Size::new(20, 20));
    f.renderer
        .prepare_damage(&Region::from(Rect::new(2, 2, 1, 1)), &[]);
    f.renderer.clear(BLUE);
    assert_eq!(f.pixel(19, 0), [0, 0, 255, 255]);
    assert!(unsafe { f.context.gl().unwrap().is_enabled(glow::SCISSOR_TEST) });
    f.renderer.cancel_frame();
    assert!(!unsafe { f.context.gl().unwrap().is_enabled(glow::SCISSOR_TEST) });
    assert!(!f.renderer.in_frame());
}

#[test]
fn native_tagged_sdr_and_unavailable_hdr_fail_instead_of_rendering_wrong_colors() {
    let mut f = Frame::new(Size::new(8, 8));
    let texture = f
        .renderer
        .uploader()
        .create(Size::new(1, 1), &[255, 0, 0, 255], 4, PixelFormat::Rgba8888)
        .unwrap();
    f.renderer
        .state_mut()
        .set_source_color_description(ColorDescription {
            transfer: ColorTransfer::Pq,
            ..Default::default()
        });
    f.renderer
        .draw_texture(texture.as_ref(), Rect::new(0, 0, 8, 8), 1.);
    assert!(f.renderer.frame_failed());
    assert!(!f.renderer.end_frame(&f.target));
    let mut ctx = f.renderer.state().output_context().clone();
    ctx.color_mode = OutputColorMode::HdrPq;
    f.renderer.set_output_context(ctx);
    assert!(!f.renderer.begin_frame(f.target.clone()));
    assert!(!f.renderer.in_frame());
}
