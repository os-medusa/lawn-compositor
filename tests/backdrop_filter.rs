// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
#![allow(unsafe_code)]
use glow::HasContext;
use lawn_compositor::{
    render::{
        damage::{cover_samples_physical, physical_damage},
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        glass::GlassParams,
        output_render_context::OutputRenderContext,
        renderer::{BackdropPass, Color, Renderer, set_opaque_backdrop},
        texture::{PixelFormat, Texture},
    },
    scene::{
        damage_tracker::DamageTracker,
        node::NodeRef,
        node_behavior::ColorNode,
        scene::Scene,
        surface_node::{Blur, SurfaceNode, SurfaceTexture},
    },
};
use lawn_toolkit::{
    base::geometry::{Rect, Size},
    ui::{
        bitmap::{Bitmap, Format},
        path::Path,
    },
};
use std::{cell::RefCell, rc::Rc, sync::Mutex};
static LOCK: Mutex<()> = Mutex::new(());
const BLACK: Color = Color {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 1.,
};
const WHITE: Color = Color {
    r: 1.,
    g: 1.,
    b: 1.,
    a: 1.,
};
const RED: Color = Color {
    r: 1.,
    g: 0.,
    b: 0.,
    a: 1.,
};
const GREEN: Color = Color {
    r: 0.,
    g: 1.,
    b: 0.,
    a: 1.,
};
const BLUE: Color = Color {
    r: 0.,
    g: 0.,
    b: 1.,
    a: 1.,
};
struct Frame {
    context: Rc<EglContext>,
    renderer: EglRenderer,
    target: Rc<RefCell<EglRenderTarget>>,
    size: Size,
}
impl Frame {
    fn new(size: Size, alpha: i32) -> Self {
        let context = EglContext::create_surfaceless(alpha).unwrap();
        let target = Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&context, size).unwrap(),
        ));
        let mut renderer = EglRenderer::new(context.clone());
        renderer.set_output_context(OutputRenderContext {
            logical_viewport: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        });
        assert!(renderer.begin_frame(target.clone()));
        Self {
            context,
            renderer,
            target,
            size,
        }
    }
    fn pixels(&self) -> Bitmap<'static> {
        let mut b = Bitmap::new(
            self.size.width,
            self.size.height,
            Format::Rgba8888Premultiplied,
        );
        let gl = self.context.gl().unwrap();
        unsafe {
            gl.read_pixels(
                0,
                0,
                self.size.width,
                self.size.height,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(b.bits_mut())),
            );
            assert_eq!(gl.get_error(), glow::NO_ERROR);
        }
        b.mirrored(false, true)
            .converted(Format::Argb32Premultiplied)
    }
    fn split(&mut self) {
        self.renderer.clear(BLACK);
        self.renderer.fill_rect(
            Rect::new(
                self.size.width / 2,
                0,
                self.size.width / 2,
                self.size.height,
            ),
            WHITE,
        );
    }
    fn blur(&mut self, rect: Rect, radius: i32, glass: &GlassParams) {
        self.renderer
            .draw_background_blur(rect, radius, rect, glass, &Path::new(), 0);
    }
}
fn channel(b: &Bitmap<'_>, x: i32, y: i32, c: i32) -> i32 {
    ((b.pixel(x, y) >> (16 - 8 * c)) & 255) as i32
}
fn near(actual: i32, expected: i32, tolerance: i32) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{actual} != {expected} +- {tolerance}"
    );
}
fn bare_glass() -> GlassParams {
    GlassParams {
        enabled: true,
        blur_sigma: 0.,
        profile: 1.,
        chroma: 0.,
        specular_intensity: 0.,
        sheen: 0.,
        ambient_occlusion: 0.,
        tint_alpha: 0.,
        ..Default::default()
    }
}
#[test]
fn source_background_blur_gaussian_leaves_outside_untouched_on_rgb_and_rgba() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for alpha in [8, 0] {
        let mut f = Frame::new(Size::new(900, 650), alpha);
        f.split();
        f.blur(Rect::new(300, 100, 300, 400), 24, &GlassParams::default());
        let actual = f.pixels();
        assert_eq!(channel(&actual, 299, 300, 0), 0);
        assert_eq!(channel(&actual, 601, 300, 0), 255);
        near(channel(&actual, 450, 300, 0), 128, 5);
        near(channel(&actual, 420, 300, 0), 40, 5);
        near(channel(&actual, 480, 300, 0), 215, 5);
        assert_eq!(channel(&actual, 450, 99, 0), 255);
    }
}
#[test]
fn source_opaque_backdrop_and_glass_refraction_tint() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_opaque_backdrop(None);
        }
    }
    let _reset = Reset;
    let mut f = Frame::new(Size::new(900, 650), 8);
    let bounds = Rect::new(300, 100, 300, 400);
    let opaque = Color {
        r: 0.2,
        g: 0.4,
        b: 0.6,
        a: 1.,
    };
    set_opaque_backdrop(Some(opaque));
    let plain = GlassParams {
        opacity: 0.5,
        ..Default::default()
    };
    let mut glass = bare_glass();
    glass.tint_red = 0.;
    glass.tint_green = 0.;
    glass.tint_blue = 0.;
    glass.tint_alpha = 0.5;
    f.split();
    f.blur(bounds, 24, &GlassParams::default());
    f.blur(Rect::new(0, 520, 300, 100), 24, &plain);
    f.blur(Rect::new(600, 520, 300, 100), 24, &glass);
    let image = f.pixels();
    for x in [310, 445, 455, 590] {
        assert_eq!(channel(&image, x, 300, 0), 51);
        assert_eq!(channel(&image, x, 300, 1), 102);
        assert_eq!(channel(&image, x, 300, 2), 153);
    }
    assert_eq!(channel(&image, 299, 300, 0), 0);
    assert_eq!(channel(&image, 601, 300, 0), 255);
    assert_eq!(channel(&image, 301, 101, 0), 0);
    near(channel(&image, 150, 570, 2), 77, 2);
    near(channel(&image, 750, 570, 2), 77, 2);
    near(channel(&image, 750, 570, 0), 26, 2);
    let exempt = GlassParams {
        ignores_opaque_backdrop: true,
        ..Default::default()
    };
    f.split();
    f.blur(bounds, 24, &exempt);
    near(channel(&f.pixels(), 450, 300, 0), 128, 5);
    set_opaque_backdrop(None);
    let mut glass = bare_glass();
    glass.bevel = 0.;
    glass.depth = 200.;
    glass.displacement = 0.;
    f.split();
    f.blur(bounds, 150, &glass);
    let image = f.pixels();
    assert_eq!(channel(&image, 445, 300, 0), 0);
    assert_eq!(channel(&image, 455, 300, 0), 255);
    glass.displacement = 80.;
    f.split();
    f.blur(bounds, 150, &glass);
    let image = f.pixels();
    assert_eq!(channel(&image, 445, 300, 0), 255);
    assert_eq!(channel(&image, 455, 300, 0), 0);
    assert_eq!(channel(&image, 299, 300, 0), 0);
    glass.depth = 0.05;
    f.split();
    f.blur(bounds, 150, &glass);
    let image = f.pixels();
    assert_eq!(channel(&image, 445, 300, 0), 0);
    assert_eq!(channel(&image, 455, 300, 0), 255);
}
#[test]
fn source_glass_softening_matches_discrete_gaussian() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = Frame::new(Size::new(900, 650), 8);
    let bounds = Rect::new(300, 100, 300, 400);
    let mut glass = bare_glass();
    glass.displacement = 0.;
    for sigma in [0f32, 1.2, 2.4, 10.] {
        glass.blur_sigma = sigma;
        let effective = sigma.max(0.05) as f64;
        let weights: Vec<f64> = (-30..=30)
            .map(|i| (-((i * i) as f64) / (2. * effective * effective)).exp())
            .collect();
        let total = weights.iter().sum::<f64>();
        for horizontal in [false, true] {
            f.renderer.clear(BLACK);
            f.renderer.fill_rect(
                if horizontal {
                    Rect::new(450, 0, 450, 650)
                } else {
                    Rect::new(0, 300, 900, 350)
                },
                WHITE,
            );
            f.blur(bounds, 24, &glass);
            let image = f.pixels();
            for offset in -32..=32 {
                let expected = weights
                    .iter()
                    .zip(-30..=30)
                    .map(|(weight, i)| {
                        weight
                            * match offset + i {
                                x if x < -1 => 0.,
                                -1 => 0.09375,
                                0 => 0.90625,
                                _ => 1.,
                            }
                    })
                    .sum::<f64>()
                    * 255.
                    / total;
                let actual = channel(
                    &image,
                    if horizontal { 450 + offset } else { 450 },
                    if horizontal { 300 } else { 300 + offset },
                    0,
                );
                near(
                    actual,
                    expected.round() as i32,
                    if sigma > 4. { 3 } else { 2 },
                );
            }
        }
    }
}
#[test]
fn source_blur_snapshot_reads_parent_and_restores_scissor() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = Frame::new(Size::new(900, 650), 8);
    let bounds = Rect::new(250, 150, 400, 350);
    let background = |r: &mut EglRenderer| {
        r.clear(BLACK);
        r.fill_rect(Rect::new(450, 0, 450, 650), RED);
        r.fill_rect(Rect::new(0, 325, 900, 325), GREEN);
    };
    background(&mut f.renderer);
    f.blur(bounds, 20, &GlassParams::default());
    let direct = f.pixels();
    background(&mut f.renderer);
    let mut snapshot: Option<Box<dyn Texture>> = None;
    let expanded = bounds.adjusted(-64, -64, 64, 64);
    assert!(
        f.renderer
            .render_to_texture(&mut snapshot, expanded, Rect::default(), |r| r
                .draw_background_blur(
                    bounds,
                    20,
                    bounds,
                    &GlassParams::default(),
                    &Path::new(),
                    0
                ))
    );
    f.renderer
        .draw_texture(snapshot.as_deref().unwrap(), expanded, 1.);
    let offscreen = f.pixels();
    for (x, y) in [(450, 250), (350, 325), (450, 325), (500, 450)] {
        for c in 0..3 {
            near(channel(&direct, x, y, c), channel(&offscreen, x, y, c), 3);
        }
    }
    assert!(channel(&offscreen, 450, 250, 0) > 100);
    assert!(channel(&offscreen, 350, 325, 1) > 100);
    f.renderer.clear(RED);
    let context = f.context.clone();
    let gl = context.gl().unwrap();
    unsafe {
        gl.enable(glow::SCISSOR_TEST);
        gl.scissor(0, 550, 100, 100);
    }
    let before = unsafe { gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING) };
    f.blur(Rect::new(-20, -20, 150, 150), 0, &GlassParams::default());
    assert_eq!(
        unsafe { gl.get_parameter_framebuffer(glow::FRAMEBUFFER_BINDING) },
        before
    );
    assert!(unsafe { gl.is_enabled(glow::SCISSOR_TEST) });
    let mut scissor = [0; 4];
    unsafe {
        gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut scissor);
        gl.disable(glow::SCISSOR_TEST);
    }
    assert_eq!(scissor, [0, 550, 100, 100]);
    let actual = f.pixels();
    assert_eq!(channel(&actual, 0, 0, 0), 255);
    assert_eq!(channel(&actual, 99, 99, 0), 255);
    f.renderer.fill_rect(Rect::new(700, 500, 10, 10), GREEN);
    assert_eq!(channel(&f.pixels(), 705, 505, 1), 255);
}
fn add_color(scene: &Scene, color: Color, rect: Rect) -> NodeRef {
    let node = ColorNode::create(color, "color");
    node.set_geometry(rect);
    scene.root().add_child(node).unwrap()
}
fn add_blur(f: &mut Frame, scene: &Scene, rect: Rect, glass: GlassParams) -> NodeRef {
    let node = SurfaceNode::create("blur");
    node.set_geometry(rect);
    SurfaceNode::set_background_blur(
        &node,
        Blur {
            rect: Rect::from(rect.size()),
            radius: 12,
            glass,
            ..Default::default()
        },
    );
    let pixels = vec![0; (rect.width() * rect.height() * 4) as usize];
    let texture = f
        .renderer
        .uploader()
        .create(
            rect.size(),
            &pixels,
            rect.width() * 4,
            PixelFormat::Rgba8888,
        )
        .unwrap();
    SurfaceNode::set_texture(
        &node,
        Some(SurfaceTexture::Texture(Rc::from(
            texture as Box<dyn Texture>,
        ))),
    );
    scene.root().add_child(node).unwrap()
}
fn frame_difference_matches(
    worst: u8,
    glass: bool,
    scale: f64,
    first_full_frame_worst: u8,
) -> bool {
    // The full reference is drawn into a texture FBO, while the tested
    // output is an EGL pbuffer. Fractional filtering and UNORM conversion
    // may round differently by one code even before any kept blur is reused.
    // Calibrate only on that first full draw: an exact baseline stays exact,
    // and no later cache update (or the baseline itself) may exceed one LSB.
    let tolerance = if glass {
        1
    } else if scale.fract() != 0. {
        first_full_frame_worst.min(1)
    } else {
        0
    };
    worst <= tolerance
}

#[test]
fn fractional_blur_rounding_remains_bounded_by_first_full_frame() {
    assert!(frame_difference_matches(0, false, 1.25, 0));
    assert!(!frame_difference_matches(1, false, 1.25, 0));
    assert!(frame_difference_matches(1, false, 1.25, 1));
    assert!(!frame_difference_matches(2, false, 1.25, 1));
    assert!(!frame_difference_matches(2, false, 1.25, 2));
    assert!(!frame_difference_matches(1, false, 1., 1));
    assert!(frame_difference_matches(1, true, 1., 0));
    assert!(!frame_difference_matches(2, true, 1.25, 2));
}

fn compare_frame(
    partial: &Bitmap<'_>,
    complete: &Bitmap<'_>,
    glass: bool,
    scale: f64,
    frame: i32,
    first_full_frame_worst: &mut u8,
) {
    assert_eq!(partial.size(), complete.size());
    let worst = partial
        .bits()
        .iter()
        .zip(complete.bits())
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap();
    if frame == 0 {
        *first_full_frame_worst = worst;
    }
    assert!(
        frame_difference_matches(worst, glass, scale, *first_full_frame_worst),
        "scale {scale} glass {glass} frame {frame}: worst {worst}, first full frame {first_full_frame_worst}"
    );
}
#[test]
fn source_kept_blur_matches_complete_frame_across_fractional_scale() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let size = Size::new(400, 400);
    let mut f = Frame::new(size, 8);
    for scale in [1., 1.5] {
        for glassy in [false, true] {
            let mut scene = Scene::default();
            scene.set_background(BLACK);
            scene.set_size(size);
            let strip = add_color(&scene, WHITE, Rect::default());
            let context = OutputRenderContext {
                output_id: "test".into(),
                logical_viewport: Rect::from(size),
                native_target_size: size,
                scale,
                ..Default::default()
            };
            f.renderer.set_output_context(context.clone());
            assert!(f.renderer.begin_frame(f.target.clone()));
            let _blur = add_blur(
                &mut f,
                &scene,
                Rect::new(150, 150, 64, 48),
                GlassParams {
                    enabled: glassy,
                    ..Default::default()
                },
            );
            let above = add_color(&scene, RED, Rect::default());
            let mut tracker = DamageTracker::default();
            let scope = tracker.scope();
            let mut first_full_frame_worst = 0;
            for frame in 0..6 {
                strip.with(|n| {
                    n.set_geometry(Rect::new(if frame == 3 { 170 } else { 160 }, 110, 12, 100))
                });
                above.with(|n| n.set_geometry(Rect::new(155 + frame * 6, 160, 8, 8)));
                let damage = tracker.update(scene.root(), context.logical_viewport, scale, 0, None);
                let physical = physical_damage(&damage, &context, size);
                let (samples, kept) = {
                    let keeps = |owner| f.renderer.keeps_backdrop(scope, owner);
                    (
                        tracker.samples(Some(&keeps)),
                        tracker.kept_backdrops(&keeps),
                    )
                };
                let repaint = cover_samples_physical(physical, &samples, &context, size);
                if frame == 2 || frame == 5 {
                    assert_eq!(repaint, physical, "{scale} {frame}");
                }
                if frame == 3 || frame == 4 {
                    assert_ne!(repaint, physical, "{scale} {frame}");
                }
                f.renderer.apply_repaint(repaint);
                {
                    let mut pass = BackdropPass::new(&mut f.renderer, scope, &kept);
                    pass.renderer().clear(scene.background());
                    scene.root().render(pass.renderer());
                }
                let partial = f.pixels();
                let complete = f.renderer.capture_frame(|r| scene.render(r));
                compare_frame(
                    &partial,
                    &complete,
                    glassy,
                    scale,
                    frame,
                    &mut first_full_frame_worst,
                );
            }
            f.renderer.cancel_frame();
        }
    }
}
#[test]
fn source_partly_redone_blur_matches_complete_frame() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let size = Size::new(400, 400);
    let mut f = Frame::new(size, 8);
    for scale in [1., 1.25, 1.5] {
        for glassy in [false, true] {
            let mut scene = Scene::default();
            scene.set_size(size);
            scene.set_background(BLACK);
            add_color(&scene, RED, Rect::new(50, 50, 40, 40));
            add_color(&scene, GREEN, Rect::new(120, 80, 70, 60));
            add_color(&scene, BLUE, Rect::new(70, 150, 60, 50));
            let right = add_color(&scene, WHITE, Rect::new(252, 60, 12, 30));
            let bottom = add_color(
                &scene,
                Color {
                    r: 1.,
                    g: 1.,
                    b: 0.,
                    a: 1.,
                },
                Rect::new(60, 232, 30, 12),
            );
            let inside = add_color(
                &scene,
                Color {
                    r: 0.,
                    g: 1.,
                    b: 1.,
                    a: 1.,
                },
                Rect::new(186, 60, 10, 30),
            );
            let context = OutputRenderContext {
                output_id: "test".into(),
                logical_viewport: Rect::from(size),
                native_target_size: size,
                scale,
                ..Default::default()
            };
            f.renderer.set_output_context(context.clone());
            assert!(f.renderer.begin_frame(f.target.clone()));
            let _blur = add_blur(
                &mut f,
                &scene,
                Rect::new(40, 40, 200, 180),
                GlassParams {
                    enabled: glassy,
                    ..Default::default()
                },
            );
            let mut tracker = DamageTracker::default();
            let scope = tracker.scope();
            let mut first_full_frame_worst = 0;
            for frame in 0..9 {
                if frame % 3 == 0 {
                    bottom.with(|n| n.set_geometry(Rect::new(60 + frame * 10, 232, 30, 12)));
                } else if frame % 3 == 1 {
                    right.with(|n| n.set_geometry(Rect::new(252, 60 + frame * 9, 12, 30)));
                } else {
                    inside.with(|n| n.set_geometry(Rect::new(186, 60 + frame * 9, 10, 30)));
                }
                let damage = tracker.update(scene.root(), context.logical_viewport, scale, 0, None);
                let physical = physical_damage(&damage, &context, size);
                let (samples, kept) = {
                    let keeps = |owner| f.renderer.keeps_backdrop(scope, owner);
                    (
                        tracker.samples(Some(&keeps)),
                        tracker.kept_backdrops(&keeps),
                    )
                };
                let repaint = cover_samples_physical(physical, &samples, &context, size);
                if frame > 1 {
                    assert!(
                        kept.len() == 1 && !kept[0].changed.is_empty(),
                        "scale {scale} glass {glassy} frame {frame}"
                    );
                }
                if frame > 1 && (glassy || frame % 3 != 2) {
                    assert_ne!(
                        repaint,
                        cover_samples_physical(physical, &tracker.samples(None), &context, size)
                    );
                }
                f.renderer.apply_repaint(repaint);
                {
                    let mut pass = BackdropPass::new(&mut f.renderer, scope, &kept);
                    pass.renderer().clear(scene.background());
                    scene.root().render(pass.renderer());
                }
                let partial = f.pixels();
                let complete = f.renderer.capture_frame(|r| scene.render(r));
                compare_frame(
                    &partial,
                    &complete,
                    glassy,
                    scale,
                    frame,
                    &mut first_full_frame_worst,
                );
            }
            f.renderer.cancel_frame();
        }
    }
}

use lawn_compositor::core::main_loop::MainLoop;
use std::time::{Duration, Instant};
fn release_frame(f: &mut Frame, scope: u64, blurs: &[(u64, Rect)], glass: GlassParams) {
    assert!(f.renderer.begin_frame(f.target.clone()));
    let kept = blurs
        .iter()
        .filter(|(owner, _)| *owner != 0)
        .map(
            |(owner, _)| lawn_compositor::render::renderer::KeptBackdrop {
                owner: *owner,
                changed: Rect::default(),
                stale: false,
            },
        )
        .collect::<Vec<_>>();
    {
        let mut pass = BackdropPass::new(&mut f.renderer, scope, &kept);
        let renderer = pass.renderer();
        renderer.clear(BLACK);
        renderer.fill_rect(Rect::new(0, 0, 128, 256), RED);
        for &(owner, lens) in blurs {
            let mut ellipse = Path::new();
            ellipse.add_ellipse(lawn_toolkit::ui::geometry::RectF {
                x: lens.x() as f64,
                y: lens.y() as f64,
                width: lens.width() as f64,
                height: lens.height() as f64,
            });
            renderer.draw_background_blur(
                lens,
                0,
                Rect::new(0, 0, 256, 256),
                &glass,
                &ellipse,
                owner,
            );
        }
    }
    assert!(f.renderer.end_frame(&f.target));
}
fn idle(loop_: &MainLoop, duration: Duration) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        loop_.event_loop().dispatch().unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    loop_.event_loop().dispatch().unwrap();
}
fn wait_holding(loop_: &MainLoop, f: &Frame, scratch: usize, masks: usize) {
    let deadline = Instant::now() + Duration::from_millis(1000);
    while Instant::now() < deadline {
        let h = f.renderer.backdrop_holding();
        if h.scratch == scratch && h.masks == masks {
            return;
        }
        loop_.event_loop().dispatch().unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!(
        "expected {scratch}, {masks}; got {:?}",
        f.renderer.backdrop_holding()
    );
}
#[test]
fn source_backdrop_release_actual_toolkit_timer_keeps_shown_and_retires_removed() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let loop_ = MainLoop::new().unwrap();
    let mut f = Frame::new(Size::new(256, 256), 8);
    assert!(f.renderer.end_frame(&f.target));
    f.renderer
        .set_backdrop_release_delay_for_tests(Duration::from_millis(20));
    let glass = GlassParams {
        enabled: true,
        ..Default::default()
    };
    release_frame(&mut f, 1, &[(7, Rect::new(10, 10, 40, 24))], glass);
    let h = f.renderer.backdrop_holding();
    assert_eq!((h.scratch, h.masks, h.kept), (1, 1, 1));
    assert!(f.renderer.backdrop_release_deadline().is_none());
    for _ in 0..3 {
        release_frame(&mut f, 1, &[(7, Rect::new(10, 10, 40, 24))], glass);
    }
    idle(&loop_, Duration::from_millis(80));
    assert_eq!(f.renderer.backdrop_holding(), h);
    release_frame(&mut f, 2, &[(8, Rect::new(150, 180, 60, 40))], glass);
    let h = f.renderer.backdrop_holding();
    assert_eq!((h.scratch, h.masks, h.kept), (2, 2, 2));
    release_frame(&mut f, 1, &[], glass);
    assert!(f.renderer.backdrop_release_deadline().is_some());
    let other = EglContext::create_surfaceless(8).unwrap();
    assert!(other.is_current() && !f.context.is_current());
    wait_holding(&loop_, &f, 1, 1);
    assert!(other.is_current() && !f.context.is_current());
    assert_eq!(f.renderer.backdrop_holding().kept, 1);
    release_frame(&mut f, 2, &[], glass);
    wait_holding(&loop_, &f, 0, 0);
    assert_eq!(f.renderer.backdrop_holding().kept, 0);
}
#[test]
fn source_backdrop_release_stale_sizes_shared_masks_and_anonymous_cache() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let loop_ = MainLoop::new().unwrap();
    let mut f = Frame::new(Size::new(256, 256), 8);
    assert!(f.renderer.end_frame(&f.target));
    f.renderer
        .set_backdrop_release_delay_for_tests(Duration::from_millis(20));
    let glass = GlassParams {
        enabled: true,
        ..Default::default()
    };
    let small = Rect::new(10, 10, 40, 24);
    let medium = Rect::new(10, 10, 60, 32);
    let large = Rect::new(10, 10, 80, 40);
    release_frame(&mut f, 1, &[(7, small), (8, small)], glass);
    assert_eq!(f.renderer.backdrop_holding().masks, 1);
    release_frame(&mut f, 1, &[(7, medium), (8, small)], glass);
    wait_holding(&loop_, &f, 2, 2);
    release_frame(&mut f, 1, &[(7, medium), (8, medium)], glass);
    wait_holding(&loop_, &f, 1, 1);
    release_frame(&mut f, 1, &[(7, small)], glass);
    release_frame(&mut f, 1, &[(7, medium)], glass);
    release_frame(&mut f, 1, &[(7, large)], glass);
    let h = f.renderer.backdrop_holding();
    assert_eq!((h.scratch, h.masks), (3, 3));
    wait_holding(&loop_, &f, 1, 1);
    assert_eq!(f.renderer.backdrop_holding().kept, 1);
    release_frame(&mut f, 1, &[], glass);
    wait_holding(&loop_, &f, 0, 0);
    release_frame(&mut f, 1, &[(0, small)], glass);
    release_frame(&mut f, 1, &[(7, Rect::new(150, 180, 60, 40))], glass);
    release_frame(&mut f, 1, &[], glass);
    wait_holding(&loop_, &f, 1, 1);
    // Anonymous results are retired by frame age only.
    for _ in 0..61 {
        release_frame(&mut f, 1, &[], glass);
    }
    assert_eq!(f.renderer.backdrop_holding().scratch, 0);
    assert_eq!(f.renderer.backdrop_holding().masks, 0);
}
#[test]
fn source_backdrop_scratch_cap_retires_historical_sets_and_preserves_recent_frames() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = Frame::new(Size::new(256, 256), 8);
    assert!(f.renderer.end_frame(&f.target));
    let glass = GlassParams {
        enabled: true,
        ..Default::default()
    };
    let small = Rect::new(10, 10, 40, 24);
    let medium = Rect::new(10, 10, 60, 32);
    let large = Rect::new(10, 10, 80, 40);
    assert_eq!(f.renderer.backdrop_memory_stats().scratch_cap_bytes, 0);
    f.renderer.set_backdrop_scratch_cache_cap(1);
    release_frame(&mut f, 1, &[(7, small)], glass);
    let first = f.renderer.backdrop_memory_stats();
    assert!(first.scratch_bytes > 1);
    assert_eq!(first.frame_protected_overage_bytes, first.scratch_bytes - 1);
    assert_eq!(first.frame_cap_evictions, 0);
    release_frame(&mut f, 1, &[(7, medium)], glass);
    assert_eq!(f.renderer.backdrop_holding().scratch, 2);
    assert_eq!(f.renderer.backdrop_memory_stats().frame_cap_evictions, 0);
    let existing_release = f.renderer.backdrop_release_deadline();
    release_frame(&mut f, 1, &[(7, large)], glass);
    let trimmed = f.renderer.backdrop_memory_stats();
    let holding = f.renderer.backdrop_holding();
    assert_eq!((holding.scratch, holding.masks, holding.kept), (2, 3, 1));
    assert_eq!(trimmed.frame_cap_evictions, 1);
    assert_eq!(trimmed.frame_cap_evicted_bytes, first.scratch_bytes);
    assert_eq!(trimmed.cap_evictions, 1);
    assert_eq!(trimmed.cap_evicted_bytes, first.scratch_bytes);
    assert_eq!(trimmed.frame_scratch_bytes, trimmed.scratch_bytes);
    assert_eq!(
        trimmed.frame_protected_overage_bytes,
        trimmed.scratch_bytes - 1
    );
    assert_eq!(f.renderer.backdrop_release_deadline(), existing_release);
}

#[test]
fn source_backdrop_scratch_cap_preserves_anonymous_and_idle_scope_sets() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = Frame::new(Size::new(256, 256), 8);
    assert!(f.renderer.end_frame(&f.target));
    let glass = GlassParams {
        enabled: true,
        ..Default::default()
    };
    let small = Rect::new(10, 10, 40, 24);
    let anonymous = Rect::new(10, 10, 48, 28);
    let medium = Rect::new(10, 10, 60, 32);
    let large = Rect::new(10, 10, 80, 40);
    f.renderer.set_backdrop_scratch_cache_cap(1);
    release_frame(&mut f, 1, &[(7, small)], glass);
    release_frame(&mut f, 2, &[(0, anonymous)], glass);
    release_frame(&mut f, 2, &[(8, medium)], glass);
    release_frame(&mut f, 2, &[(8, large)], glass);
    release_frame(&mut f, 2, &[(8, large)], glass);
    assert_eq!(f.renderer.backdrop_holding().scratch, 3);
    assert_eq!(f.renderer.backdrop_holding().kept, 2);
    assert!(f.renderer.keeps_backdrop(1, 7));
    assert!(f.renderer.keeps_backdrop(2, 8));
    assert_eq!(f.renderer.backdrop_memory_stats().cap_evictions, 1);
    release_frame(&mut f, 1, &[], glass);
    assert_eq!(f.renderer.backdrop_holding().scratch, 2);
    assert_eq!(f.renderer.backdrop_memory_stats().cap_evictions, 2);
}
#[test]
fn source_backdrop_release_restarts_while_frames_continue_and_drop_cancels() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let loop_ = MainLoop::new().unwrap();
    let mut f = Frame::new(Size::new(256, 256), 8);
    assert!(f.renderer.end_frame(&f.target));
    f.renderer
        .set_backdrop_release_delay_for_tests(Duration::from_millis(100));
    let plain = GlassParams::default();
    let a = Rect::new(10, 10, 40, 24);
    let b = Rect::new(150, 180, 40, 24);
    release_frame(&mut f, 1, &[(7, a), (8, b)], plain);
    assert_eq!(f.renderer.backdrop_holding().scratch, 1);
    release_frame(&mut f, 1, &[(8, b)], plain);
    idle(&loop_, Duration::from_millis(130));
    assert_eq!(f.renderer.backdrop_holding().scratch, 1);
    release_frame(&mut f, 1, &[], plain);
    for _ in 0..10 {
        idle(&loop_, Duration::from_millis(20));
        release_frame(&mut f, 1, &[], plain);
        assert_eq!(f.renderer.backdrop_holding().scratch, 1);
    }
    wait_holding(&loop_, &f, 0, 0);
    release_frame(&mut f, 1, &[(7, a)], plain);
    release_frame(&mut f, 1, &[], plain);
    assert!(f.renderer.backdrop_release_deadline().is_some());
    drop(f);
    idle(&loop_, Duration::from_millis(130));
}

use lawn_compositor::render::glass::BackdropItem;
use lawn_toolkit::base::geometry::RectF;
#[test]
fn source_glass_items_render_contour_aura_and_floating_cards() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = Frame::new(Size::new(900, 650), 8);
    f.renderer.clear(BLACK);
    let bounds = Rect::new(200, 20, 400, 260);
    let glass = GlassParams {
        blur_sigma: 6.,
        tint_red: 1.,
        tint_green: 1.,
        tint_blue: 1.,
        tint_alpha: 0.6,
        aura_spread: 32.,
        aura_tint: [1., 1., 1., 0.25],
        ..bare_glass()
    };
    let pill = BackdropItem {
        rect: RectF::new(240., 56., 120., 28.),
        radius: 14.,
        circular: true,
        ..Default::default()
    };
    let card = BackdropItem {
        rect: RectF::new(240., 104., 320., 120.),
        radius: 20.,
        ..Default::default()
    };
    f.renderer
        .draw_background_blur_items(bounds, &[pill, card], bounds, &glass, 0);
    let image = f.pixels();
    assert_eq!(channel(&image, 204, 160, 0), 0);
    assert_eq!(channel(&image, 400, 262, 0), 0);
    let near_left = channel(&image, 234, 160, 0);
    let mid_left = channel(&image, 224, 160, 0);
    assert!(near_left > mid_left && mid_left > 0 && near_left < 70);
    assert_eq!(channel(&image, 212, 226, 0), 0);
    near(channel(&image, 400, 160, 0), 153, 4);
    near(channel(&image, 300, 70, 0), 153, 4);
    assert!(channel(&image, 241, 57, 0) < 80);
}
#[test]
fn source_glass_items_take_own_material_and_clip() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = Frame::new(Size::new(900, 650), 8);
    f.renderer.clear(BLACK);
    let bounds = Rect::new(200, 20, 400, 260);
    let glass = GlassParams {
        displacement: 0.,
        ..bare_glass()
    };
    let tinted = BackdropItem {
        rect: RectF::new(240., 60., 100., 100.),
        radius: 20.,
        glass: Some(GlassParams {
            tint_red: 1.,
            tint_green: 1.,
            tint_blue: 1.,
            tint_alpha: 1.,
            ..glass
        }),
        ..Default::default()
    };
    let plain = BackdropItem {
        rect: RectF::new(400., 60., 100., 100.),
        radius: 20.,
        ..Default::default()
    };
    f.renderer
        .draw_background_blur_items(bounds, &[tinted.clone(), plain], bounds, &glass, 0);
    let image = f.pixels();
    near(channel(&image, 290, 110, 0), 255, 2);
    near(channel(&image, 450, 110, 0), 0, 2);
    f.renderer.clear(BLACK);
    let clipped = BackdropItem {
        clip: RectF::new(260., 60., 40., 100.),
        opacity: 0.5,
        ..tinted
    };
    f.renderer
        .draw_background_blur_items(bounds, &[clipped], bounds, &glass, 0);
    let image = f.pixels();
    near(channel(&image, 290, 110, 0), 128, 2);
    assert_eq!(channel(&image, 250, 110, 0), 0);
    assert_eq!(channel(&image, 310, 110, 0), 0);
}
#[test]
fn source_joined_aura_is_one_field_without_seams() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = Frame::new(Size::new(900, 650), 8);
    let bounds = Rect::new(200, 20, 400, 260);
    let gap_light = |f: &mut Frame, joined| {
        f.renderer.clear(BLACK);
        let glass = GlassParams {
            displacement: 0.,
            aura_spread: 32.,
            aura_tint: [1., 1., 1., 1.],
            aura_joined: joined,
            ..bare_glass()
        };
        let left = BackdropItem {
            rect: RectF::new(260., 80., 100., 100.),
            radius: 20.,
            ..Default::default()
        };
        let right = BackdropItem {
            rect: RectF::new(440., 80., 100., 100.),
            ..left.clone()
        };
        f.renderer
            .draw_background_blur_items(bounds, &[left, right], bounds, &glass, 0);
        let image = f.pixels();
        (channel(&image, 400, 130, 0), channel(&image, 230, 130, 0))
    };
    let (hugging_gap, hugging_outside) = gap_light(&mut f, false);
    let (joined_gap, joined_outside) = gap_light(&mut f, true);
    assert!(hugging_gap < 60);
    near(joined_gap, 255, 2);
    near(joined_outside, hugging_outside, 2);
}
#[test]
fn source_aura_own_sigma_frosts_farther_and_glass_reads_it() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = Frame::new(Size::new(900, 650), 8);
    let bounds = Rect::new(250, 20, 400, 300);
    let edge_light = |f: &mut Frame, sigma, read_aura| {
        f.split();
        let glass = GlassParams {
            blur_sigma: 1.,
            displacement: 0.,
            aura_spread: 32.,
            aura_sigma: sigma,
            items_read_aura: read_aura,
            ..bare_glass()
        };
        let item = BackdropItem {
            rect: RectF::new(330., 100., 110., 60.),
            radius: 30.,
            circular: true,
            ..Default::default()
        };
        f.renderer
            .draw_background_blur_items(bounds, &[item], bounds, &glass, 0);
        let image = f.pixels();
        (channel(&image, 446, 130, 0), channel(&image, 430, 130, 0))
    };
    let (sharp_aura, sharp_glass) = edge_light(&mut f, 0., true);
    let (frost_aura, frost_glass) = edge_light(&mut f, 16., true);
    assert!(sharp_aura < 10 && sharp_glass < 10);
    assert!(frost_aura > sharp_aura + 40);
    assert!(frost_glass > sharp_glass + 25);
    let (frost_aura_no_read, glass_no_read) = edge_light(&mut f, 16., false);
    near(frost_aura_no_read, frost_aura, 1);
    assert!(glass_no_read < 10);
}

#[test]
fn source_rotated_output_backdrop_matches_upright() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = Frame::new(Size::new(256, 256), 8);
    let layout = Rect::new(0, 0, 48, 32);
    let paint = |r: &mut EglRenderer, glass: &GlassParams| {
        r.clear(BLACK);
        r.fill_rect(Rect::new(0, 0, 24, 16), RED);
        r.fill_rect(Rect::new(24, 0, 24, 16), GREEN);
        r.fill_rect(Rect::new(0, 16, 24, 16), BLUE);
        r.fill_rect(Rect::new(30, 20, 6, 12), WHITE);
        r.draw_background_blur(Rect::new(8, 4, 28, 22), 4, layout, glass, &Path::new(), 0);
    };
    for glass in [
        GlassParams::default(),
        GlassParams {
            enabled: true,
            ..Default::default()
        },
    ] {
        let mut output = OutputRenderContext {
            output_id: "test".into(),
            logical_viewport: layout,
            native_target_size: layout.size(),
            ..Default::default()
        };
        f.renderer.set_output_context(output.clone());
        let upright = f
            .renderer
            .capture_image(&output, layout.size(), |r| paint(r, &glass));
        assert_eq!(upright.size(), layout.size());
        for transform in 1..4 {
            let physical = if transform % 2 == 1 {
                layout.size().transposed()
            } else {
                layout.size()
            };
            output.transform = transform;
            output.native_target_size = physical;
            f.renderer.set_output_context(output.clone());
            let turned = f
                .renderer
                .capture_image(&output, physical, |r| paint(r, &glass));
            let mut worst = 0;
            for y in 0..layout.height() {
                for x in 0..layout.width() {
                    let (ax, ay) = match transform {
                        1 => (y, layout.width() - 1 - x),
                        2 => (layout.width() - 1 - x, layout.height() - 1 - y),
                        _ => (layout.height() - 1 - y, x),
                    };
                    for c in 0..3 {
                        worst = worst
                            .max((channel(&upright, x, y, c) - channel(&turned, ax, ay, c)).abs());
                    }
                }
            }
            assert!(
                worst <= 2,
                "transform {transform} glass {} worst {worst}",
                glass.enabled
            );
        }
    }
}
#[test]
fn source_cached_shape_masks_and_scratch_match_fresh_draw() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = Frame::new(Size::new(256, 256), 8);
    let layout = Rect::new(0, 0, 64, 48);
    let size = Size::new(80, 60);
    let output = OutputRenderContext {
        output_id: "test".into(),
        logical_viewport: layout,
        native_target_size: size,
        scale: 1.25,
        ..Default::default()
    };
    f.renderer.set_output_context(output.clone());
    let frame = |f: &mut Frame, shift| {
        f.renderer.capture_image(&output, size, |r| {
            r.clear(BLACK);
            r.fill_rect(Rect::new(0, 0, 32, 24), RED);
            r.fill_rect(Rect::new(32, 24, 32, 24), BLUE);
            let lens = Rect::new(4 + shift, 6 + shift, 22, 16);
            let mut ellipse = Path::new();
            ellipse.add_ellipse(RectF::from(lens).into());
            r.draw_background_blur(lens, 0, layout, &GlassParams::default(), &ellipse, 0);
            let mut triangle = Path::new();
            for (i, (x, y)) in [(36., 30.), (60., 30.), (48., 46.)].into_iter().enumerate() {
                let point = lawn_toolkit::ui::geometry::PointF { x, y };
                if i == 0 {
                    triangle.move_to(point)
                } else {
                    triangle.line_to(point)
                }
            }
            triangle.close();
            r.draw_background_blur(
                Rect::new(36, 30, 24, 16),
                0,
                layout,
                &GlassParams {
                    enabled: true,
                    ..Default::default()
                },
                &triangle,
                0,
            );
        })
    };
    let fresh = |f: &mut Frame, shift| {
        assert!(f.renderer.release_target(&f.target));
        assert!(f.renderer.begin_frame(f.target.clone()));
        frame(f, shift)
    };
    let still = fresh(&mut f, 0);
    let moved = fresh(&mut f, 3);
    assert!(!still.is_null() && still.bits() != moved.bits());
    for shift in [0, 3, 0, 3, 0] {
        assert_eq!(
            frame(&mut f, shift).bits(),
            if shift != 0 {
                moved.bits()
            } else {
                still.bits()
            }
        );
    }
}

#[test]
fn native_committed_surface_region_blurs_only_region_pixels() {
    use lawn_compositor::compositor::{
        shm_pool::ShmPool, sub_surface::SurfaceHierarchy, surface::SurfaceBuffer,
    };
    use lawn_toolkit::base::{geometry::Point, region::Region};
    use std::{fs::File, os::fd::FromRawFd};
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let size = Size::new(160, 120);
    let mut f = Frame::new(size, 8);
    let scene = Scene::default();
    add_color(&scene, BLACK, Rect::new(0, 0, 80, 120));
    add_color(&scene, WHITE, Rect::new(80, 0, 80, 120));
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let fd = unsafe { libc::memfd_create(c"surface-blur-native".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    file.set_len((size.width * size.height * 4) as u64).unwrap();
    let pool = ShmPool::create(file.into(), size.width * size.height * 4).unwrap();
    let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
        pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
            .unwrap(),
    );
    let surface = tree.surface_mut(id).unwrap();
    surface.attach(Some(&buffer), Point::default());
    tree.commit(id);
    assert!(tree.update_surface_texture(id, &mut f.renderer));
    let pristine = f.renderer.capture_frame(|r| scene.render(r));
    assert_eq!(channel(&pristine, 79, 25, 0), 0);
    assert_eq!(channel(&pristine, 80, 25, 0), 255);
    let surface = tree.surface_mut(id).unwrap();
    surface.set_background_blur_region(&Region::from_rects(&[
        Rect::new(28, 10, 104, 32),
        Rect::new(28, 78, 104, 32),
    ]));
    // Uncommitted state must not affect a real rendered frame.
    let pending = f.renderer.capture_frame(|r| scene.render(r));
    assert_eq!(pending.bits(), pristine.bits());
    tree.commit(id);
    let applied = f.renderer.capture_frame(|r| scene.render(r));
    for y in [25, 95] {
        let dark = channel(&applied, 79, y, 0);
        let light = channel(&applied, 80, y, 0);
        assert!(
            dark > 20 && dark < 230 && light > 20 && light < 235,
            "{dark} {light}"
        );
    }
    assert_eq!(channel(&applied, 79, 60, 0), 0);
    assert_eq!(channel(&applied, 80, 60, 0), 255);
    // Unsetting is also a commit boundary.
    tree.surface_mut(id)
        .unwrap()
        .set_background_blur(Rect::default(), 0);
    let pending = f.renderer.capture_frame(|r| scene.render(r));
    assert_eq!(pending.bits(), applied.bits());
    tree.commit(id);
    let cleared = f.renderer.capture_frame(|r| scene.render(r));
    assert_eq!(cleared.bits(), pristine.bits());
}

#[test]
fn backdrop_pixel_inside_write_clip_depends_on_source_outside_it() {
    use lawn_compositor::render::rounded_shape::RoundedShape;
    use lawn_toolkit::base::geometry::RectF;
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let size = Size::new(256, 96);
    let mut f = Frame::new(size, 8);
    let panel = Rect::new(128, 16, 80, 64);
    let source = Rect::new(80, 16, 48, 64);
    assert!(!source.intersects(panel));
    let run = |f: &mut Frame, source_on_primary| {
        f.renderer.clear(BLACK);
        if source_on_primary {
            f.renderer.fill_rect(source, RED);
        }
        // NodeView applies the inherited overview clip at the final draw, not
        // to the primary framebuffer from which BackdropFilter takes its input.
        f.renderer.push_rounded_clip(RoundedShape {
            bounds: RectF::from(panel),
            ..Default::default()
        });
        f.blur(
            panel,
            0,
            &GlassParams {
                plain_sigma: 8.,
                ignores_opaque_backdrop: true,
                ..Default::default()
            },
        );
        f.renderer.pop_rounded_clip();
        if !source_on_primary {
            f.renderer.fill_rect(source, RED); // simulated hardware overlay
        }
        f.pixels()
    };
    let full = run(&mut f, true);
    let promoted = run(&mut f, false);
    assert_eq!(full.pixel(110, 48), promoted.pixel(110, 48)); // unchanged video
    assert_eq!(full.pixel(240, 48), promoted.pixel(240, 48)); // unchanged background
    let actual = channel(&full, 130, 48, 0);
    let missing = channel(&promoted, 130, 48, 0);
    assert!(
        actual > missing + 12,
        "red at (130,48): {actual} vs {missing}"
    );
}

/// The rectangular mask AA uses unrounded output origins. Touching logical
/// bounds need not be disjoint at the pixel level.
#[test]
fn touching_shader_masks_still_sample_the_backdrop_at_half_pixel_origin() {
    use lawn_compositor::render::rounded_shape::RoundedShape;
    use lawn_toolkit::base::geometry::RectF;
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut f = Frame::new(Size::new(320, 120), 8);
    let viewport = Rect::new(-202, 0, 256, 96);
    let source = Rect::new(-202, 0, 64, 96);
    let body = Rect::new(-142, 10, 60, 40);
    let lens = Rect::new(-136, 10, 40, 40);
    let clip = Rect::new(-142, 10, 6, 40);
    f.renderer.cancel_frame();
    f.renderer.set_output_context(OutputRenderContext {
        logical_viewport: viewport,
        native_target_size: f.size,
        scale: 1.25,
        ..Default::default()
    });
    assert!(f.renderer.begin_frame(f.target.clone()));
    let run = |f: &mut Frame, source_on_primary, clip: Rect, nested: bool| {
        f.renderer.clear(BLACK);
        if source_on_primary {
            f.renderer.fill_rect(source, RED);
        }
        f.renderer.push_rounded_clip(RoundedShape {
            bounds: RectF::from(clip),
            ..Default::default()
        });
        if nested {
            f.renderer.push_rounded_clip(RoundedShape {
                bounds: RectF::from(lens),
                ..Default::default()
            });
        }
        f.renderer.draw_background_blur(
            lens,
            0,
            body,
            &GlassParams {
                plain_sigma: 8.,
                ignores_opaque_backdrop: true,
                ..Default::default()
            },
            &Path::default(),
            0,
        );
        if nested {
            f.renderer.pop_rounded_clip();
        }
        f.renderer.pop_rounded_clip();
        if !source_on_primary {
            f.renderer.fill_rect(source, RED);
        }
        f.pixels()
    };
    for nested in [false, true] {
        let full = run(&mut f, true, clip, nested);
        let promoted = run(&mut f, false, clip, nested);
        assert_eq!(full.pixel(65, 40), promoted.pixel(65, 40));
        assert_eq!(full.pixel(90, 40), promoted.pixel(90, 40));
        let actual = channel(&full, 82, 40, 0);
        let missing = channel(&promoted, 82, 40, 0);
        assert!(
            actual > missing + 8,
            "nested={nested}: red at (82,40) {actual} vs {missing}"
        );
        let far_clip = Rect::new(-142, 10, 2, 40);
        let full = run(&mut f, true, far_clip, nested);
        let promoted = run(&mut f, false, far_clip, nested);
        assert!(
            full.bits() == promoted.bits(),
            "separated masks must not sample the red source"
        );
    }
}

#[test]
fn unbuffered_subsurface_glass_writes_pixels_in_opaque_backdrop_mode() {
    use lawn_compositor::scene::surface_node::SubsurfaceBlur;
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_opaque_backdrop(None);
        }
    }
    let _reset = Reset;
    set_opaque_backdrop(Some(WHITE));
    let size = Size::new(128, 96);
    let mut frame = Frame::new(size, 8);
    let scene = Scene::default();
    scene.set_size(size);
    let panel = SurfaceNode::create("no attachment");
    panel.set_geometry(Rect::new(24, 20, 80, 64));
    let panel = scene.root().add_child(panel).unwrap();
    for enabled in [false, true] {
        let set_opacity = |opacity| {
            panel.with(|n| {
                SurfaceNode::set_subsurface_blur(
                    n,
                    SubsurfaceBlur {
                        rect: Rect::new(20, 12, 24, 24),
                        glass: GlassParams {
                            enabled,
                            opacity,
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                );
            });
        };
        frame.renderer.clear(RED);
        let before = frame.pixels();
        set_opacity(0.);
        scene.root().render(&mut frame.renderer);
        assert_eq!(frame.pixels().bits(), before.bits());
        set_opacity(1.);
        scene.root().render(&mut frame.renderer);
        let image = frame.pixels();
        assert_ne!(image.pixel(54, 41), 0xffff_0000); // inside glass
        assert_eq!(image.pixel(30, 41), 0xffff_0000); // inside node, outside glass
    }
}

#[test]
fn unbuffered_glass_fractional_origin_writes_the_touching_device_pixel() {
    use lawn_compositor::scene::surface_node::SubsurfaceBlur;
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_opaque_backdrop(None);
        }
    }
    let _reset = Reset;
    set_opaque_backdrop(Some(WHITE));
    let size = Size::new(300, 200);
    let viewport = Rect::new(-202, -202, 240, 160);
    let mut frame = Frame::new(size, 8);
    frame.renderer.set_output_context(OutputRenderContext {
        logical_viewport: viewport,
        native_target_size: size,
        scale: 1.25,
        ..Default::default()
    });
    let scene = Scene::default();
    let panel = SurfaceNode::create("fractional pixel boundary");
    panel.set_geometry(viewport);
    SurfaceNode::set_subsurface_blur(
        &panel,
        SubsurfaceBlur {
            rect: Rect::new(64, 64, 64, 64),
            ..Default::default()
        },
    );
    scene.root().add_child(panel).unwrap();
    frame.renderer.clear(RED);
    scene.root().render(&mut frame.renderer);
    let image = frame.pixels();
    // The GL raster tie at half-integer edges currently includes the left
    // and bottom pixels on Mesa. MayWrite encloses all four edges, rather
    // than making a portable optimization depend on this raster convention.
    assert_eq!(image.pixel(78, 100), 0xffff_0000);
    assert_ne!(image.pixel(79, 100), 0xffff_0000);
    assert_eq!(image.pixel(80, 100), 0xffff_ffff);
    assert_eq!(image.pixel(100, 159), 0xffff_ffff);
    assert_ne!(image.pixel(100, 160), 0xffff_0000);
    assert_eq!(image.pixel(100, 161), 0xffff_0000);
    assert_eq!(image.pixel(161, 100), 0xffff_0000);
    assert_eq!(image.pixel(100, 78), 0xffff_0000);
}

#[test]
fn buffered_surface_effects_write_the_fractional_fringe_beyond_the_body() {
    use lawn_compositor::scene::surface_node::SubsurfaceBlur;
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_opaque_backdrop(None);
        }
    }
    let _reset = Reset;
    set_opaque_backdrop(Some(WHITE));
    let size = Size::new(300, 200);
    let viewport = Rect::new(-202, -202, 240, 160);
    let mut frame = Frame::new(size, 8);
    frame.renderer.set_output_context(OutputRenderContext {
        logical_viewport: viewport,
        native_target_size: size,
        scale: 1.25,
        ..Default::default()
    });
    let scene = Scene::default();
    let panel = SurfaceNode::create("buffered fractional effect");
    panel.set_geometry(Rect::new(-138, -138, 64, 64));
    let panel = scene.root().add_child(panel).unwrap();
    let effect_rect = Rect::new(0, 0, 64, 64);
    panel.with(|n| {
        SurfaceNode::set_background_blur(
            n,
            Blur {
                rect: effect_rect,
                ..Default::default()
            },
        )
    });
    frame.renderer.clear(RED);
    let before = frame.pixels();
    scene.root().render(&mut frame.renderer);
    assert_eq!(before.bits(), frame.pixels().bits()); // no texture/sample
    let rgba = [255_u8, 0, 0, 255].repeat(80 * 80);
    let texture = frame
        .renderer
        .uploader()
        .create(Size::new(80, 80), &rgba, 80 * 4, PixelFormat::Rgba8888)
        .unwrap();
    panel.with(|n| {
        SurfaceNode::set_texture(
            n,
            Some(SurfaceTexture::Texture(Rc::from(
                texture as Box<dyn Texture>,
            ))),
        )
    });
    for subsurface in [false, true] {
        panel.with(|n| {
            SurfaceNode::set_background_blur(
                n,
                if !subsurface {
                    Blur {
                        rect: effect_rect,
                        ..Default::default()
                    }
                } else {
                    Blur::default()
                },
            );
            SurfaceNode::set_subsurface_blur(
                n,
                if subsurface {
                    SubsurfaceBlur {
                        rect: effect_rect,
                        ..Default::default()
                    }
                } else {
                    SubsurfaceBlur::default()
                },
            );
        });
        frame.renderer.clear(RED);
        scene.root().render(&mut frame.renderer);
        let image = frame.pixels();
        assert_eq!(image.pixel(100, 159), 0xffff_0000); // actual texture
        assert_ne!(
            image.pixel(100, 160),
            0xffff_0000,
            "subsurface={subsurface}"
        );
        assert_eq!(image.pixel(100, 161), 0xffff_0000);
    }
    use lawn_compositor::render::glass::BackdropItem;
    use lawn_toolkit::base::geometry::RectF;
    panel.with(|n| SurfaceNode::set_subsurface_blur(n, SubsurfaceBlur::default()));
    for clipped in [true, false] {
        panel.with(|n| {
            SurfaceNode::set_background_blur(
                n,
                Blur {
                    rect: Rect::new(8, 8, 16, 16),
                    items: vec![BackdropItem {
                        rect: RectF::new(0., 0., 64., 64.5),
                        clip: if clipped {
                            RectF::new(8., 8., 16., 16.)
                        } else {
                            RectF::default()
                        },
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            )
        });
        frame.renderer.clear(RED);
        scene.root().render(&mut frame.renderer);
        let image = frame.pixels();
        assert_eq!(image.pixel(100, 159), 0xffff_0000);
        assert_eq!(image.pixel(100, 160) == 0xffff_0000, clipped);
        assert_eq!(image.pixel(100, 161), 0xffff_0000);
    }
}

#[test]
fn touching_shader_masks_still_write_constant_backdrop_pixels() {
    use lawn_compositor::{
        render::rounded_shape::RoundedShape, scene::surface_node::SubsurfaceBlur,
    };
    use lawn_toolkit::base::geometry::RectF;
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_opaque_backdrop(None);
        }
    }
    let _reset = Reset;
    set_opaque_backdrop(Some(WHITE));
    let size = Size::new(320, 120);
    let viewport = Rect::new(-202, 0, 256, 96);
    let body = Rect::new(-142, 10, 60, 40);
    let lens = Rect::new(-136, 10, 40, 40);
    let touching = Rect::new(-142, 10, 6, 40);
    let mut frame = Frame::new(size, 8);
    frame.renderer.cancel_frame();
    frame.renderer.set_output_context(OutputRenderContext {
        logical_viewport: viewport,
        native_target_size: size,
        scale: 1.25,
        ..Default::default()
    });
    assert!(frame.renderer.begin_frame(frame.target.clone()));
    let scene = Scene::default();
    let panel = SurfaceNode::create("constant effect");
    panel.set_geometry(body);
    SurfaceNode::set_subsurface_blur(
        &panel,
        SubsurfaceBlur {
            rect: lens.translated(-body.x(), -body.y()),
            ..Default::default()
        },
    );
    scene.root().add_child(panel).unwrap();
    for (mask, touches) in [(touching, true), (Rect::new(-142, 10, 2, 40), false)] {
        frame.renderer.clear(RED);
        for r in [mask, lens] {
            frame.renderer.push_rounded_clip(RoundedShape {
                bounds: RectF::from(r),
                ..Default::default()
            });
        }
        scene.root().render(&mut frame.renderer);
        frame.renderer.pop_rounded_clip();
        frame.renderer.pop_rounded_clip();
        let image = frame.pixels();
        assert_eq!(image.pixel(82, 40) != 0xffff_0000, touches);
        assert_eq!(image.pixel(60, 40), 0xffff_0000);
    }
}

#[test]
fn scoped_frost_results_share_transients_without_sharing_pixels() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let size = Size::new(256, 128);
    let bounds = Rect::from(size);
    let glass = GlassParams {
        blur_sigma: 1.,
        displacement: 0.,
        aura_spread: 24.,
        aura_sigma: 24.,
        ..bare_glass()
    };
    let item = BackdropItem {
        rect: RectF::new(84., 40., 60., 48.),
        radius: 12.,
        ..Default::default()
    };
    let draw = |f: &mut Frame, scope: u64, owner: u64, color: Color, stale: bool| {
        assert!(f.renderer.begin_frame(f.target.clone()));
        {
            let kept = [lawn_compositor::render::renderer::KeptBackdrop {
                owner,
                changed: Rect::default(),
                stale,
            }];
            let mut pass = BackdropPass::new(&mut f.renderer, scope, &kept);
            let r = pass.renderer();
            r.clear(BLACK);
            r.fill_rect(Rect::new(128, 0, 128, 128), color);
            r.draw_background_blur_items(
                bounds,
                std::slice::from_ref(&item),
                bounds,
                &glass,
                owner,
            );
        }
        let pixels = f.pixels();
        assert!(f.renderer.end_frame(&f.target));
        pixels
    };
    let fresh = |color| {
        let mut f = Frame::new(size, 8);
        assert!(f.renderer.end_frame(&f.target));
        draw(&mut f, 0, 0, color, false)
    };
    let red = fresh(RED);
    let blue = fresh(BLUE);
    let green = fresh(GREEN);
    assert_ne!(red.bits(), blue.bits());
    assert_ne!(red.bits(), green.bits());

    let mut f = Frame::new(size, 8);
    assert!(f.renderer.end_frame(&f.target));
    assert_eq!(draw(&mut f, 1, 7, RED, false).bits(), red.bits());

    // At scale one and sigma <= 4 the main result is 256x128. The frost
    // filter downsamples by 4, retaining only its 64x32 final texture.
    let base_bytes = 256 * 128 * 4;
    let frost_bytes = 64 * 32 * 4;
    let first = f.renderer.backdrop_memory_stats();
    assert_eq!(first.kept_bytes, base_bytes + frost_bytes);

    assert_eq!(draw(&mut f, 2, 8, BLUE, false).bits(), blue.bits());
    let second = f.renderer.backdrop_memory_stats();
    assert_eq!(second.kept_bytes, 2 * (base_bytes + frost_bytes));
    assert_eq!(second.scratch_bytes, first.scratch_bytes);
    assert_eq!(f.renderer.backdrop_holding().scratch, 2);

    // Reuse the first owner's retained result after the second owner has
    // overwritten the shared transient images, and then the other way round.
    assert_eq!(draw(&mut f, 1, 7, RED, false).bits(), red.bits());
    assert_eq!(draw(&mut f, 2, 8, BLUE, false).bits(), blue.bits());
    // A stale result must be recomputed without disturbing the other owner.
    assert_eq!(draw(&mut f, 1, 7, GREEN, true).bits(), green.bits());
    assert_eq!(draw(&mut f, 2, 8, BLUE, false).bits(), blue.bits());

    // Deliver the idle release deadline deterministically. The first service
    // may rearm because other frames finished since it was initially armed.
    let before_idle = f.renderer.backdrop_memory_stats();
    for _ in 0..2 {
        if let Some(deadline) = f.renderer.backdrop_release_deadline() {
            f.renderer.service_backdrop_release(deadline);
        }
    }
    assert!(f.renderer.backdrop_release_deadline().is_none());
    let idle = f.renderer.backdrop_memory_stats();
    assert_eq!(idle.kept_bytes, before_idle.kept_bytes);
    assert_eq!(
        idle.scratch_bytes,
        before_idle.scratch_bytes - (64 * 128 * 4 + 2 * frost_bytes)
    );
    assert_eq!(f.renderer.backdrop_holding().scratch, 1);
    // No recomputation on a warm hit merely because its scratch was evicted.
    assert_eq!(draw(&mut f, 1, 7, GREEN, false).bits(), green.bits());
    assert_eq!(draw(&mut f, 2, 8, BLUE, false).bits(), blue.bits());
    assert_eq!(
        f.renderer.backdrop_memory_stats().scratch_bytes,
        idle.scratch_bytes
    );
    // The next actually changed owner borrows fresh temporaries.
    assert_eq!(draw(&mut f, 1, 7, RED, true).bits(), red.bits());
    assert_eq!(
        f.renderer.backdrop_memory_stats().scratch_bytes,
        before_idle.scratch_bytes
    );
    assert_eq!(draw(&mut f, 2, 8, BLUE, false).bits(), blue.bits());
}

#[test]
fn hidden_frost_is_invalidated_by_base_update_before_reveal() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let size = Size::new(256, 128);
    let bounds = Rect::from(size);
    let glass = GlassParams {
        blur_sigma: 1.,
        displacement: 0.,
        aura_spread: 24.,
        aura_sigma: 24.,
        items_read_aura: true,
        ..bare_glass()
    };
    let item = BackdropItem {
        rect: RectF::new(60., 40., 60., 48.),
        radius: 12.,
        ..Default::default()
    };
    let draw = |f: &mut Frame, color: Color, changed: Rect, hide: bool| {
        assert!(f.renderer.begin_frame(f.target.clone()));
        {
            let kept = [lawn_compositor::render::renderer::KeptBackdrop {
                owner: 7,
                changed,
                stale: false,
            }];
            let mut pass = BackdropPass::new(&mut f.renderer, 1, &kept);
            let r = pass.renderer();
            r.clear(BLACK);
            r.fill_rect(Rect::new(128, 0, 128, 128), color);
            let material = GlassParams {
                aura_sigma: if hide { 0. } else { glass.aura_sigma },
                ..glass
            };
            r.draw_background_blur_items(bounds, std::slice::from_ref(&item), bounds, &material, 7);
        }
        let pixels = f.pixels();
        assert!(f.renderer.end_frame(&f.target));
        pixels
    };
    let run = |hide| {
        let mut f = Frame::new(size, 8);
        assert!(f.renderer.end_frame(&f.target));
        let first = draw(&mut f, WHITE, Rect::default(), false);
        // The backdrop changes while the aura has no frost dependency to
        // draw. Coverage is clipped to the whole output in both states.
        draw(&mut f, BLACK, Rect::new(128, 0, 128, 128), hide);
        let revealed = draw(&mut f, BLACK, Rect::default(), false);
        let warm = draw(&mut f, BLACK, Rect::default(), false);
        assert_eq!(revealed.bits(), warm.bits());
        (first, revealed)
    };
    // The always-visible control builds its new frost from the same filtered
    // base that is available to the reveal. No fresh capture is needed.
    let (before, expected) = run(false);
    assert_ne!(before.bits(), expected.bits());
    let (_, actual) = run(true);
    assert!(
        actual.bits() == expected.bits(),
        "revealed frost differs from always-visible control"
    );
}

#[test]
fn shifted_edge_capture_propagates_damage_from_its_interior_strip() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let size = Size::new(400, 400);
    let glass = GlassParams {
        blur_sigma: 0.05,
        displacement: 0.,
        aura_spread: 20.,
        aura_sigma: 80.,
        items_read_aura: true,
        ..bare_glass()
    };
    // Test two orientations, including a corner where both axes of capture
    // shift. The source is outside a nominal 92px growth of the lens but
    // inside the capture texture which preserves its size near an edge.
    for (lens, old_patch, new_patch, item) in [
        (
            Rect::new(0, 140, 120, 120),
            Rect::new(310, 160, 80, 80),
            Rect::new(215, 160, 80, 80),
            RectF::new(80., 25., 34., 70.),
        ),
        (
            Rect::new(280, 0, 120, 120),
            Rect::new(10, 10, 80, 80),
            Rect::new(105, 10, 80, 80),
            RectF::new(6., 25., 34., 70.),
        ),
    ] {
        let mut f = Frame::new(size, 8);
        let mut scene = Scene::default();
        scene.set_size(size);
        scene.set_background(BLACK);
        let patch = add_color(&scene, WHITE, old_patch);
        let lens_node = add_blur(&mut f, &scene, lens, glass);
        lens_node.with(|node| {
            SurfaceNode::set_background_blur(
                node,
                Blur {
                    rect: Rect::from(lens.size()),
                    glass,
                    items: vec![BackdropItem {
                        rect: item,
                        radius: 8.,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            );
        });
        scene.render(&mut f.renderer);
        let before = f.pixels();
        assert!(f.renderer.end_frame(&f.target));
        patch.with(|node| node.set_geometry(new_patch));
        assert!(f.renderer.begin_frame(f.target.clone()));
        scene.render(&mut f.renderer);
        let partial = f.pixels();
        let full = f.renderer.capture_frame(|r| scene.render(r));
        // First prove the source change genuinely influences the lens. The
        // tiny base sigma makes raw and filtered reference input equivalent.
        let (mut changed, mut error) = (0, 0);
        for y in lens.top()..lens.bottom() {
            for x in lens.left()..lens.right() {
                for c in 0..3 {
                    changed =
                        changed.max((channel(&before, x, y, c) - channel(&full, x, y, c)).abs());
                    error = error.max((channel(&partial, x, y, c) - channel(&full, x, y, c)).abs());
                }
            }
        }
        assert!(
            changed > 4,
            "the shifted strip has no visible influence: {changed}"
        );
        assert!(
            error <= 1,
            "retained effect disagrees with full draw: {error}"
        );
    }
}

#[test]
fn preprepared_repair_preserves_source_identity_and_ignores_off_output_dirt() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let size = Size::new(400, 400);
    let context = OutputRenderContext {
        logical_viewport: Rect::from(size),
        native_target_size: size,
        ..Default::default()
    };
    let mut f = Frame::new(size, 8);
    let mut scene = Scene::default();
    scene.set_size(Size::new(800, 400));
    scene.set_background(BLACK);
    let outside = add_color(&scene, WHITE, Rect::new(400, 150, 20, 20));
    let _lens = add_blur(
        &mut f,
        &scene,
        Rect::new(280, 120, 120, 160),
        GlassParams {
            blur_sigma: 1.,
            displacement: 50.,
            ..bare_glass()
        },
    );
    scene.render(&mut f.renderer);
    assert!(f.renderer.end_frame(&f.target));
    assert!(!scene.has_damage(&context));

    // SceneOutputHost may pre-prepare repair for retry/overlay transitions.
    // That scissor is not a new capture source or a scene mutation.
    assert!(f.renderer.begin_frame(f.target.clone()));
    f.renderer.apply_repaint(Rect::new(280, 120, 120, 160));
    assert_eq!(f.renderer.output_backdrop_source(), Some(Rect::from(size)));
    scene.render(&mut f.renderer);
    assert!(f.renderer.end_frame(&f.target));
    assert!(!scene.has_damage(&context));

    // An integer edge capture cannot depend on pixels beyond this output,
    // even if a nominal logical halo intersects an adjacent output.
    outside.with(|node| node.set_geometry(Rect::new(400, 170, 20, 20)));
    assert!(!scene.has_damage(&context));
}

#[test]
fn undrawn_invalidated_backdrop_is_not_a_retained_read_proof() {
    let _lock = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let size = Size::new(128, 128);
    let mut f = Frame::new(size, 8);
    let lens = Rect::new(10, 10, 80, 80);
    {
        let mut pass = BackdropPass::new(&mut f.renderer, 1, &[]);
        pass.renderer().clear(BLUE);
        pass.renderer().draw_background_blur(
            lens,
            12,
            lens,
            &GlassParams::default(),
            &Path::new(),
            7,
        );
    }
    assert!(f.renderer.end_frame(&f.target));
    assert!(f.renderer.keeps_backdrop(1, 7));

    assert!(f.renderer.begin_frame(f.target.clone()));
    {
        let _pass = BackdropPass::new(
            &mut f.renderer,
            1,
            &[lawn_compositor::render::renderer::KeptBackdrop {
                owner: 7,
                stale: true,
                ..Default::default()
            }],
        );
        // The invalidated effect was not reached in this repair pass.
    }
    assert!(f.renderer.end_frame(&f.target));
    assert!(!f.renderer.keeps_backdrop(1, 7));
}
