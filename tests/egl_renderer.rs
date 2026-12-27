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
fn native_opaque_subsurface_preserves_parent_rounded_edges() {
    use lawn_compositor::scene::{
        node_behavior::NodeBehavior,
        surface_node::{SurfaceNode, SurfaceTexture},
    };

    let mut f = Frame::new(Size::new(160, 160));
    let bounds = Rect::new(4, 4, 72, 72);
    let parent = SurfaceNode::create("parent");
    parent.set_geometry(bounds);
    let child = SurfaceNode::create("opaque child");
    child.set_geometry(Rect::new(0, 0, 72, 72));

    let pixels = |side: usize| {
        (0..side * side)
            .flat_map(|i| [i as u8, 0, 255, 255])
            .collect::<Vec<_>>()
    };
    let parent_texture: Rc<dyn Texture> = Rc::from(
        f.renderer
            .uploader()
            .create(
                Size::new(144, 144),
                &pixels(144),
                144 * 4,
                PixelFormat::Rgba8888,
            )
            .unwrap() as Box<dyn Texture>,
    );
    let child_texture: Rc<dyn Texture> = Rc::from(
        f.renderer
            .uploader()
            .create(
                Size::new(72, 72),
                &pixels(72),
                72 * 4,
                PixelFormat::Rgba8888,
            )
            .unwrap() as Box<dyn Texture>,
    );
    SurfaceNode::set_texture(
        &parent,
        Some(SurfaceTexture::Texture(parent_texture.clone())),
    );
    SurfaceNode::set_texture(&child, Some(SurfaceTexture::Texture(child_texture.clone())));
    let child = parent.add_child(child).ok().unwrap();
    let opaque = |value| {
        child
            .with(|node| SurfaceNode::set_opaque(node, value))
            .unwrap();
    };
    let paint = |f: &mut Frame, value| {
        opaque(value);
        f.renderer.clear(GREEN);
        parent.render(&mut f.renderer);
        read_output(f)
    };
    let covered = |f: &mut Frame| {
        opaque(true);
        f.renderer.clear(GREEN);
        parent
            .behavior::<SurfaceNode>()
            .unwrap()
            .paint(&parent, &mut f.renderer, bounds);
        // Prove we actually skipped the hidden body, not just produced the
        // correct final image by drawing the full parent as before.
        assert_eq!(f.pixel(40, 40), [0, 255, 0, 255]);
    };

    for scale in [1., 1.25, 1.5, 2.] {
        f.renderer.set_output_context(OutputRenderContext {
            output_id: "opaque-subsurface".into(),
            logical_viewport: Rect::new(0, 0, 80, 80),
            native_target_size: f.size,
            scale,
            ..Default::default()
        });
        covered(&mut f);
        assert_eq!(
            paint(&mut f, false).bits(),
            paint(&mut f, true).bits(),
            "scale {scale}"
        );
        f.renderer.push_rounded_clip(RoundedShape {
            bounds: RectF::from(bounds),
            radius: 10.,
            ..Default::default()
        });
        covered(&mut f);
        assert_eq!(
            paint(&mut f, false).bits(),
            paint(&mut f, true).bits(),
            "round {scale}"
        );
        child
            .with(|node| SurfaceNode::set_alpha(node, 0.5))
            .unwrap();
        assert_eq!(
            paint(&mut f, false).bits(),
            paint(&mut f, true).bits(),
            "alpha {scale}"
        );
        child
            .with(|node| {
                SurfaceNode::set_alpha(node, 1.);
                node.set_geometry(Rect::new(1, 0, 72, 72));
            })
            .unwrap();
        assert_eq!(
            paint(&mut f, false).bits(),
            paint(&mut f, true).bits(),
            "offset {scale}"
        );
        child
            .with(|node| node.set_geometry(Rect::new(0, 0, 72, 72)))
            .unwrap();
        f.renderer.pop_rounded_clip();

        // A promoted or hidden child will not actually repaint the cover.
        for promoted in [true, false] {
            child
                .with(|node| {
                    node.set_promoted_to_overlay(promoted);
                    node.set_visible(promoted);
                })
                .unwrap();
            f.renderer.clear(GREEN);
            parent
                .behavior::<SurfaceNode>()
                .unwrap()
                .paint(&parent, &mut f.renderer, bounds);
            assert_ne!(f.pixel(40, 40), [0, 255, 0, 255]);
        }
        child.with(|node| node.set_visible(true)).unwrap();

        // Excluded clips may expose a curved hole; keep the original draw.
        f.renderer.push_excluded_rounded_clip(RoundedShape {
            bounds: RectF::new(20., 20., 20., 20.),
            radius: 5.,
            ..Default::default()
        });
        assert!(!f.renderer.draw_covered_texture(
            parent_texture.as_ref(),
            child_texture.as_ref(),
            bounds,
            1.,
            &AffineTransform::default(),
        ));
        assert_eq!(
            paint(&mut f, false).bits(),
            paint(&mut f, true).bits(),
            "excluded {scale}"
        );
        f.renderer.pop_rounded_clip();
    }
    assert!(!f.renderer.frame_failed());
    f.renderer.cancel_frame();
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

use lawn_compositor::{
    render::{
        gl_texture::GlTexture,
        presentation::{PresentationContent, PresentationSubmission},
        texture::Texture,
    },
    scene::damage_tracker::DamageTracker,
};
use lawn_toolkit::ui::bitmap::{Bitmap, Format};

fn read_output(frame: &Frame) -> Bitmap<'static> {
    let size = frame.size;
    let mut bitmap = Bitmap::new(size.width, size.height, Format::Rgba8888Premultiplied);
    let gl = frame.context.gl().unwrap();
    unsafe {
        gl.read_pixels(
            0,
            0,
            size.width,
            size.height,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(bitmap.bits_mut())),
        );
        assert_eq!(gl.get_error(), glow::NO_ERROR);
    }
    bitmap
        .mirrored(false, true)
        .converted(Format::Argb32Premultiplied)
}

#[test]
fn capture_pixels_independent_target_and_repeated_frames_source_case() {
    let mut f = Frame::new(Size::new(64, 48));
    let mut ctx = f.renderer.state().output_context().clone();
    ctx.logical_viewport = Rect::new(100, 50, 64, 48);
    ctx.frame = 1;
    f.renderer.set_output_context(ctx);
    f.renderer.clear(RED);
    let participant = Rc::new(PresentationContent::default());
    let excluded = Rc::new(PresentationContent::default());
    let mut submission = PresentationSubmission::default();
    submission.add(Some(&participant), false);
    f.renderer.state_mut().presentation_submission = Some(submission);
    let gl = f.context.gl().unwrap();
    let mut viewport = [0; 4];
    let framebuffer = unsafe {
        gl.get_parameter_i32_slice(glow::VIEWPORT, &mut viewport);
        gl.enable(glow::SCISSOR_TEST);
        gl.scissor(20, 20, 2, 2);
        gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING)
    };
    for frame in 0..20 {
        let image = f.renderer.capture_frame(|r| {
            assert!(r.state().presentation_submission.is_none());
            assert!(r.state().capturing);
            r.record_presentation(Some(&excluded), Rect::new(100, 50, 4, 4));
            r.clear(BLUE);
            r.fill_rect(Rect::new(100 + frame, 50, 4, 4), GREEN);
        });
        assert_eq!(image.size(), Size::new(64, 48));
        assert_eq!(image.pixel(frame, 0), 0xff00ff00);
        assert_eq!(image.pixel(frame, 47), 0xff0000ff);
        let submission = f.renderer.state().presentation_submission.as_ref().unwrap();
        assert!(submission.contains(Some(&participant)));
        assert!(!submission.contains(Some(&excluded)));
        assert!(!f.renderer.state().capturing);
        unsafe {
            let (mut v, mut scissor) = ([0; 4], [0; 4]);
            gl.get_parameter_i32_slice(glow::VIEWPORT, &mut v);
            gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut scissor);
            assert_eq!(v, viewport);
            assert_eq!(scissor, [20, 20, 2, 2]);
            assert_eq!(gl.get_parameter_i32(glow::FRAMEBUFFER_BINDING), framebuffer);
            assert!(gl.is_enabled(glow::SCISSOR_TEST));
        }
        assert_eq!(f.pixel(0, 47), [255, 0, 0, 255]);
    }
    f.renderer.cancel_frame();
}

#[test]
fn damage_pixels_partial_frames_match_complete_capture_source_case() {
    let size = Size::new(100, 100);
    let mut f = Frame::new(size);
    for scale in [1.0, 1.25, 1.5, 1.75] {
        for rotation in 0..4 {
            let scene = Scene::default();
            scene.set_size(Size::new(200, 200));
            let moving = scene
                .root()
                .add_child(ColorNode::create(RED, "moving"))
                .ok()
                .unwrap();
            let glass = ColorNode::create(Color { a: 0.5, ..GREEN }, "translucent");
            glass.set_geometry(Rect::new(-30, 20, 40, 40));
            scene.root().add_child(glass).ok().unwrap();
            let ctx = OutputRenderContext {
                output_id: "test".into(),
                logical_viewport: Rect::new(-40, 10, 100, 100),
                native_target_size: size,
                scale,
                transform: rotation,
                ..Default::default()
            };
            f.renderer.set_output_context(ctx.clone());
            assert!(f.renderer.begin_frame(f.target.clone()));
            let mut tracker = DamageTracker::default();
            for frame in 0..12 {
                moving
                    .with(|node| {
                        node.set_geometry(Rect::new(-35 + frame, 15 + frame, 10 + frame, 15));
                        if frame == 5 {
                            node.set_visible(false);
                        }
                        if frame == 6 {
                            node.set_visible(true);
                        }
                    })
                    .unwrap();
                let damage =
                    tracker.update(scene.root(), ctx.logical_viewport, scale, rotation, None);
                let physical = physical_damage(&damage, &ctx, size);
                f.renderer.apply_repaint(physical);
                f.renderer.clear(scene.background());
                scene.root().render(&mut f.renderer);
                let partial = read_output(&f);
                let complete = f.renderer.capture_frame(|r| scene.render(r));
                assert_eq!(
                    partial.bits(),
                    complete.bits(),
                    "scale={scale} rotation={rotation} frame={frame}"
                );
                assert!(unsafe { f.context.gl().unwrap().is_enabled(glow::SCISSOR_TEST) });
            }
            f.renderer.cancel_frame();
        }
    }
}

#[test]
fn capture_pixels_letterbox_transform_source_case() {
    let size = Size::new(64, 48);
    let mut f = Frame::new(size);
    for transform in 0..4 {
        let logical = if transform % 2 != 0 {
            Size::new(32, 48)
        } else {
            Size::new(48, 32)
        };
        f.renderer.set_output_context(OutputRenderContext {
            output_id: "test".into(),
            logical_viewport: Rect::from(logical),
            native_target_size: size,
            scale: 1.,
            transform,
            native_content_rect: Rect::new(8, 8, 48, 32),
            ..Default::default()
        });
        let image = f.renderer.capture_frame(|r| {
            r.clear(BLACK);
            r.fill_rect(Rect::from(logical), GREEN);
            r.fill_rect(Rect::new(0, 0, 3, 3), RED);
        });
        let turned = |x: i32, y: i32| match transform {
            1 => image.pixel(y, size.height - 1 - x),
            2 => image.pixel(size.width - 1 - x, size.height - 1 - y),
            3 => image.pixel(size.width - 1 - y, x),
            _ => image.pixel(x, y),
        };
        assert_eq!(image.size(), size);
        assert_eq!(image.pixel(0, 0), 0xff000000);
        assert_eq!(turned(8, 8), 0xffff0000);
        assert_eq!(turned(12, 12), 0xff00ff00);
        assert_eq!(image.pixel(56, 40), 0xff000000);
    }
}
#[test]
fn capture_pixels_delayed_readback_matches_waiting_capture_source_case() {
    let mut f = Frame::new(Size::new(64, 48));
    let mut ctx = f.renderer.state().output_context().clone();
    ctx.logical_viewport = Rect::new(100, 50, 64, 48);
    ctx.transform = 1;
    ctx.frame = 1;
    f.renderer.set_output_context(ctx);
    let paint = |r: &mut EglRenderer| {
        r.clear(BLACK);
        r.fill_rect(Rect::new(110, 55, 20, 6), GREEN);
        r.fill_rect(Rect::new(150, 80, 8, 12), RED);
    };
    let immediate = f.renderer.capture_frame(paint);
    if f.context.info().version.starts_with("OpenGL ES 3") {
        let pending = f
            .renderer
            .capture_frame_later(paint)
            .expect("GLES3 PBO readback");
        let other = EglContext::create_surfaceless(8).unwrap();
        assert!(other.is_current());
        let later = pending.take();
        assert_eq!(later.bits(), immediate.bits());
        assert!(other.is_current());
        assert_eq!(pending.take().bits(), immediate.bits());
        drop(pending);
        assert!(other.is_current());
        f.context
            .make_current(Some(f.target.borrow().surface()))
            .unwrap();
    }
}

#[test]
fn native_fractional_offscreen_texture_reuse_partial_and_nested_source() {
    let mut f = Frame::new(Size::new(40, 40));
    let mut ctx = f.renderer.state().output_context().clone();
    ctx.logical_viewport = Rect::new(100, 50, 40, 40);
    ctx.scale = 1.25;
    f.renderer.set_output_context(ctx.clone());
    f.renderer.clear(BLUE);
    let mut texture: Option<Box<dyn Texture>> = None;
    let bounds = Rect::new(101, 51, 4, 4);
    assert!(
        f.renderer
            .render_to_texture(&mut texture, bounds, Rect::default(), |r| {
                let sources = r.backdrop_sources();
                assert_eq!(sources.len(), 2);
                assert!(sources[0].texture.is_none());
                assert!(sources[1].texture.is_some());
                r.fill_rect(bounds, RED);
            })
    );
    let t = texture
        .as_deref()
        .unwrap()
        .downcast_ref::<GlTexture>()
        .unwrap();
    assert_eq!(t.size(), Size::new(6, 6));
    assert_eq!(
        t.properties().content_pixels.get(),
        RectF::new(0.25, 0.25, 5., 5.)
    );
    assert!(t.properties().inverted.get());
    let name = t.name();
    f.renderer.generate_mipmaps(t);
    assert!(t.properties().mipmapped.get());
    f.renderer.limit_mipmap_level(t, 1);
    assert!(
        f.renderer
            .render_to_texture(&mut texture, bounds, Rect::new(101, 51, 1, 1), |r| {
                assert!(r.state().paint_clip.is_some());
                r.fill_rect(bounds, GREEN);
            })
    );
    let t = texture
        .as_deref()
        .unwrap()
        .downcast_ref::<GlTexture>()
        .unwrap();
    assert_eq!(t.name(), name);
    assert!(!t.properties().mipmapped.get());
    assert_eq!(f.renderer.state().output_context(), &ctx);
    let captured = f.renderer.capture_frame(|r| {
        r.clear(BLACK);
        r.draw_texture(t, bounds, 1.);
    });
    let mut counts = [0, 0];
    for y in 0..captured.height() {
        for x in 0..captured.width() {
            let p = captured.pixel(x, y);
            if p == 0xffff0000 {
                counts[0] += 1;
            }
            if p == 0xff00ff00 {
                counts[1] += 1;
            }
        }
    }
    assert!(
        counts[0] > 0 && counts[1] > 0,
        "red/green counts {counts:?}"
    );
    assert_eq!(f.pixel(0, 39), [0, 0, 255, 255]);
}

#[test]
fn native_nested_render_to_image_and_capture_unwind_restore_source_state() {
    let mut f = Frame::new(Size::new(16, 16));
    f.renderer.clear(RED);
    let context = f.renderer.state().output_context().clone();
    let image = f.renderer.capture_frame(|r| {
        let nested = r.render_to_image(Size::new(4, 4), |r| {
            assert!(r.state().presentation_submission.is_none());
            r.clear(GREEN);
            r.fill_rect(Rect::new(0, 0, 1, 1), BLUE);
        });
        assert_eq!(nested.pixel(0, 0), 0xff0000ff);
        assert_eq!(nested.pixel(3, 3), 0xff00ff00);
        assert!(r.state().capturing);
        r.clear(BLUE);
    });
    assert_eq!(image.pixel(0, 0), 0xff0000ff);
    assert_eq!(f.pixel(0, 0), [255, 0, 0, 255]);
    let gl = f.context.gl().unwrap();
    unsafe {
        gl.enable(glow::SCISSOR_TEST);
        gl.scissor(2, 3, 4, 5);
    }
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        f.renderer.capture_frame(|r| {
            r.clear(GREEN);
            panic!("paint canceled");
        });
    }));
    assert!(result.is_err());
    assert_eq!(f.renderer.state().output_context(), &context);
    assert!(!f.renderer.state().capturing);
    let mut box_ = [0; 4];
    unsafe {
        gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut box_);
        assert!(gl.is_enabled(glow::SCISSOR_TEST));
    }
    assert_eq!(box_, [2, 3, 4, 5]);
    assert_eq!(f.pixel(0, 0), [255, 0, 0, 255]);
}

#[test]
fn native_renderer_drawn_mark_tracks_active_frame_only() {
    let mut f = Frame::new(Size::new(4, 4));
    f.renderer.clear(RED);
    let mark = f.renderer.mark_drawn();
    assert_eq!(mark.is_valid(), f.renderer.marks_drawn());
    assert!(f.renderer.end_frame(&f.target));
    assert!(!f.renderer.mark_drawn().is_valid());
    if mark.is_valid() {
        assert!(f.context.finish());
        // Native disjoint or unavailable result is deliberately allowed.
        let _actual = f.renderer.drawn_at(&mark);
    } else {
        assert_eq!(f.renderer.drawn_at(&mark), None);
    }
}

#[test]
fn capture_pixels_copied_output_frame_matches_painted_capture_source_case() {
    let size = Size::new(64, 48);
    let mut f = Frame::new(size);
    if !f.context.info().version.starts_with("OpenGL ES 3") {
        return;
    }
    for transform in 0..4 {
        let logical = if transform % 2 != 0 {
            Size::new(32, 48)
        } else {
            Size::new(48, 32)
        };
        f.renderer.set_output_context(OutputRenderContext {
            output_id: "test".into(),
            logical_viewport: Rect::from(logical),
            native_target_size: size,
            scale: 1.,
            transform,
            native_content_rect: Rect::new(8, 8, 48, 32),
            ..Default::default()
        });
        assert!(f.renderer.begin_frame(f.target.clone()));
        let paint = |r: &mut EglRenderer| {
            r.clear(BLACK);
            r.fill_rect(Rect::from(logical), GREEN);
            r.fill_rect(Rect::new(0, 0, 3, 5), RED);
        };
        paint(&mut f.renderer);
        assert!(!f.renderer.copy_output_frame(size));
        unsafe {
            let gl = f.context.gl().unwrap();
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(20, 20, 2, 2);
        }
        let expected = f.renderer.capture_frame(paint);
        let copied = f.renderer.capture_frame(|r| {
            assert!(!r.copy_output_frame(Size::new(32, 48)));
            assert!(r.copy_output_frame(size));
        });
        assert!(unsafe { f.context.gl().unwrap().is_enabled(glow::SCISSOR_TEST) });
        f.renderer.cancel_frame();
        assert!(!expected.is_null());
        assert_eq!(copied.bits(), expected.bits(), "transform {transform}");
    }
    assert_eq!(
        unsafe { f.context.gl().unwrap().get_error() },
        glow::NO_ERROR
    );
}

// Actual Mesa GLES pixels, with a controlled age-repair target. Pbuffer
// buffer age is ordinarily zero; the native target's real region declaration
// and history decisions are tested independently in egl_render_target.
#[test]
fn sparse_scene_draw_keeps_gap_pixels_and_falls_back_for_unknown_effect() {
    use lawn_compositor::{
        render::egl_renderer::SceneRenderTarget,
        scene::{
            node::{Node, NodeView},
            node_behavior::NodeBehavior,
        },
    };
    struct ControlledTarget {
        inner: EglRenderTarget,
        repair: Region,
        prepared: bool,
        sparse_requested: bool,
    }
    impl SceneRenderTarget for ControlledTarget {
        fn size(&self) -> Size {
            self.inner.size()
        }
        fn make_current_for_probe(&self, context: &EglContext) -> bool {
            context.make_current(Some(self.inner.surface())).is_ok()
        }
        fn begin_frame(&mut self, context: &EglContext) -> bool {
            self.prepared = false;
            self.inner.begin_frame(context).is_ok()
        }
        fn damage_prepared(&self) -> bool {
            self.prepared
        }
        fn prepare_damage(&mut self, _: &Region, _: &[Rect], _: &OutputRenderContext) -> Rect {
            self.prepared = true;
            Rect::from(self.inner.size())
        }
        fn prepare_damage_region(
            &mut self,
            _: &Region,
            _: &[Rect],
            _: &OutputRenderContext,
            sparse: bool,
        ) -> Region {
            self.prepared = true;
            self.sparse_requested = sparse;
            if sparse {
                self.repair.clone()
            } else {
                Region::from(Rect::from(self.inner.size()))
            }
        }
        fn invalidate(&mut self) {
            self.inner.invalidate();
        }
    }
    struct UnknownEffect;
    impl NodeBehavior for UnknownEffect {
        fn paint(&self, _: &NodeView, renderer: &mut dyn Renderer, bounds: Rect) {
            renderer.fill_rect(bounds, GREEN);
        }
    }
    let context = EglContext::create_surfaceless(8).unwrap();
    let size = Size::new(40, 20);
    let repair = Region::from(Rect::new(1, 2, 4, 5)).united(&Region::from(Rect::new(30, 12, 4, 5)));
    let target = Rc::new(RefCell::new(ControlledTarget {
        inner: EglRenderTarget::create_pbuffer(&context, size).unwrap(),
        repair: repair.clone(),
        prepared: false,
        sparse_requested: false,
    }));
    let scene = Scene::default();
    scene.set_size(size);
    let node = ColorNode::create(RED, "sparse-scene");
    node.set_geometry(Rect::from(size));
    scene.root().add_child(node).ok().unwrap();
    let mut renderer = EglRenderer::new(context.clone());
    renderer.set_output_context(OutputRenderContext {
        output_id: "sparse-scene".into(),
        logical_viewport: Rect::from(size),
        native_target_size: size,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(BLUE);
    scene.render(&mut renderer);
    assert!(target.borrow().sparse_requested);
    // The two real repair scissors are separated even though their logical
    // bounding clip spans this gap. Ordinary source bodies use draws_into.
    assert!(renderer.draws_into(Rect::new(2, 4, 1, 1)));
    assert!(renderer.draws_into(Rect::new(31, 14, 1, 1)));
    assert!(!renderer.draws_into(Rect::new(20, 10, 1, 1)));
    let gl = context.gl().unwrap();
    let mut pixels = vec![0u8; (size.width * size.height * 4) as usize];
    let pixel = |pixels: &[u8], x: i32, y: i32| {
        let i = ((size.height - y - 1) * size.width + x) as usize * 4;
        <[u8; 4]>::try_from(&pixels[i..i + 4]).unwrap()
    };
    let read = |pixels: &mut [u8]| unsafe {
        gl.read_pixels(
            0,
            0,
            size.width,
            size.height,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(pixels)),
        );
        assert_eq!(gl.get_error(), glow::NO_ERROR);
    };
    read(&mut pixels);
    for y in 0..size.height {
        for x in 0..size.width {
            let in_repair = repair.contains_rect(Rect::new(x, y, 1, 1));
            assert_eq!(
                pixel(&pixels, x, y),
                if in_repair {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 255, 255]
                }
            );
        }
    }
    // Capture uses a separate, unscissored target, never the output repair.
    let captured = renderer.capture_frame(|r| {
        assert!(r.draws_into(Rect::new(20, 10, 1, 1)));
        r.clear(GREEN);
    });
    assert_eq!(captured.pixel(20, 10), 0xff00ff00);
    assert!(!renderer.draws_into(Rect::new(20, 10, 1, 1)));
    read(&mut pixels);
    assert_eq!(pixel(&pixels, 20, 10), [0, 0, 255, 255]);
    renderer.cancel_frame();
    let unknown = Node::with_behavior("unknown-effect", Rc::new(UnknownEffect));
    unknown.set_geometry(Rect::from(size));
    scene.root().add_child(unknown).ok().unwrap();
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(BLUE);
    scene.render(&mut renderer);
    assert!(!target.borrow().sparse_requested);
    assert!(renderer.draws_into(Rect::new(20, 10, 1, 1)));
    read(&mut pixels);
    assert_eq!(pixel(&pixels, 20, 10), [0, 255, 0, 255]);
    renderer.cancel_frame();
}
