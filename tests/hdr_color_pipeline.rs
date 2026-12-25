// Use of this source code is governed by the BSD-style LICENSE file.

//! Original CPU and native GLES HDR pipeline reference tests.
#![allow(unsafe_code)]
use glow::HasContext;
use lawn_compositor::render::{
    color_description::{
        ColorDescription, ColorPrimaries as P, ColorTransfer as T, OutputColorMode as Mode,
    },
    egl_context::EglContext,
    egl_render_target::EglRenderTarget,
    egl_renderer::EglRenderer,
    gl_texture::GlTexture,
    hdr_color::{self, Rgba},
    output_render_context::OutputRenderContext,
    renderer::{Color, Renderer},
    texture::PixelFormat,
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::{cell::RefCell, rc::Rc};
fn desc(primaries: P, transfer: T) -> ColorDescription {
    ColorDescription {
        primaries,
        transfer,
        ..Default::default()
    }
}
fn near(actual: f64, expected: f64, tol: f64) {
    assert!(
        (actual - expected).abs() <= tol,
        "{actual} vs {expected} tolerance {tol}"
    );
}
#[test]
fn hlg_reference_display_uses_scene_luma_and_black_lift_source_case() {
    let hlg = desc(P::Bt2020, T::Hlg);
    for (e, nits) in [
        (0., 0.005),
        (0.25, 10.362719),
        (0.5, 52.022738),
        (0.75, 206.504948),
        (1., 1000.),
    ] {
        let rgb = hdr_color::to_working([e, e, e, 1.], hlg, Mode::HdrPq, 203., 1000.);
        for c in &rgb[..3] {
            near(*c * 100., nits, 0.001);
        }
    }
    let red = hdr_color::to_working([1., 0., 0., 1.], hlg, Mode::HdrPq, 203., 1000.);
    near(red[0], 7.654, 0.005);
}
#[test]
fn named_primaries_white_points_and_transfer_anchors_source_case() {
    let light = |prim, transfer, v| {
        hdr_color::to_working(v, desc(prim, transfer), Mode::HdrPq, 100., 1000.)
    };
    let p3 = light(P::DisplayP3, T::Linear, [1., 0., 0., 1.]);
    let dci = light(P::DciP3, T::Linear, [1., 0., 0., 1.]);
    near(p3[0], 0.753833, 1e-6);
    near(dci[0], 0.711783, 1e-6);
    assert!(p3[2] < 0.);
    for c in &light(P::DciP3, T::Gamma26, [1.; 4])[..3] {
        near(*c, 1., 1e-7);
    }
    for (tf, expected) in [
        (T::Bt1886, 0.199409273),
        (T::Gamma22, 0.217637641),
        (T::Gamma24, 0.189464571),
        (T::Gamma26, 0.164938489),
    ] {
        near(light(P::Bt2020, tf, [0.5, 0.5, 0.5, 1.])[0], expected, 1e-7);
    }
    let ext = light(P::Srgb, T::Scrgb, [-0.15, 1.5, 0.25, 1.]);
    near(ext[0], 0.3285178, 1e-5);
    assert!(ext[1] > 1.);
}
#[test]
fn hdr_master_within_peak_is_not_compressed_twice_source_case() {
    let p1000 = 0.751827096247;
    let encoded = [p1000, p1000, p1000, 1.];
    let tagged = ColorDescription {
        max_cll: 1000,
        max_fall: 300,
        mastering_max: 4000,
        ..desc(P::Bt2020, T::Pq)
    };
    let same = hdr_color::to_working(encoded, tagged, Mode::HdrPq, 203., 1000.);
    near(same[0], 10., 1e-7);
    near(
        hdr_color::resolve(same, Mode::HdrPq, 1000., 203.)[0],
        p1000,
        1e-7,
    );
    near(
        hdr_color::to_working(encoded, tagged, Mode::HdrPq, 203., 400.)[0],
        4.,
        1e-6,
    );
    near(
        hdr_color::to_working(encoded, tagged, Mode::Sdr, 203., 400.)[0],
        1.,
        1e-6,
    );
    let shoulder = |fall| {
        hdr_color::source_shoulder(
            ColorDescription {
                max_cll: 1000,
                max_fall: fall,
                ..desc(P::Bt2020, T::Pq)
            },
            400.,
            203.,
        )
    };
    assert_eq!(shoulder(1100).knee, shoulder(0).knee);
    assert!(shoulder(360).knee > shoulder(100).knee);
}
fn context_for(size: Size) -> OutputRenderContext {
    OutputRenderContext {
        logical_viewport: Rect::from(size),
        native_target_size: size,
        has_hdr_content: true,
        reference_white: 203.,
        peak_luminance: 1000.,
        ..Default::default()
    }
}
fn renderer() -> (Rc<EglContext>, EglRenderer) {
    let context = EglContext::create_surfaceless(8).unwrap();
    let renderer = EglRenderer::new(context.clone());
    (context, renderer)
}
fn target(context: &EglContext, size: Size) -> Rc<RefCell<EglRenderTarget>> {
    Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(context, size).unwrap(),
    ))
}
#[test]
fn production_layer_shaders_agree_with_absolute_light_source_case() {
    let (context, mut renderer) = renderer();
    if !renderer.supports_managed_color() {
        eprintln!("native FP16 path unavailable");
        return;
    }
    eprintln!("native Mesa FP16 managed shader path available");
    let size = Size::new(16, 16);
    let target = target(&context, size);
    let mut output = context_for(size);
    renderer.set_output_context(output.clone());
    assert!(renderer.begin_frame(target.clone()));
    let gl = context.gl().unwrap();
    let name = unsafe {
        let name = gl.create_texture().unwrap();
        gl.bind_texture(glow::TEXTURE_2D, Some(name));
        gl.tex_storage_2d(glow::TEXTURE_2D, 1, glow::RGBA16F, 1, 1);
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
        name
    };
    let src = unsafe {
        GlTexture::from_owned_name(
            context.clone(),
            name,
            Size::new(1, 1),
            PixelFormat::Rgba8888,
            glow::TEXTURE_2D,
        )
    };
    let vectors: [(ColorDescription, Rgba); 10] = [
        (desc(P::Bt2020, T::Hlg), [0.75, 0.5, 0.25, 1.]),
        (
            ColorDescription {
                max_cll: 1000,
                max_fall: 250,
                ..desc(P::Bt2020, T::Pq)
            },
            [0.5, 0.5, 0.5, 1.],
        ),
        (desc(P::DisplayP3, T::Srgb), [0.5, 0.125, 0., 0.5]),
        (desc(P::DciP3, T::Gamma26), [0.5, 0.25, 0.125, 0.5]),
        (desc(P::Srgb, T::Scrgb), [-0.125, 0.75, 0.125, 0.5]),
        (desc(P::Bt2020, T::Bt1886), [0.5, 0.5, 0.5, 1.]),
        (desc(P::Bt2020, T::Gamma22), [0.25, 0.5, 0.75, 1.]),
        (desc(P::Bt2020, T::Gamma24), [0.75, 0.5, 0.25, 1.]),
        (desc(P::Bt2020, T::Linear), [1.5, -0.125, 0.125, 1.]),
        (desc(P::Srgb, T::Srgb), [1.; 4]),
    ];
    for mode in [Mode::HdrPq, Mode::Sdr] {
        // Exactly like the C++ test, change base context only *inside* the
        // FP16 working FBO. Never send PQ signal to the 8-bit pbuffer.
        output.color_mode = mode;
        renderer.state_mut().set_output_context(output.clone());
        for (metadata, v) in vectors {
            let sample: Vec<u8> = v
                .into_iter()
                .flat_map(|x| (x as f32).to_ne_bytes())
                .collect();
            unsafe {
                gl.bind_texture(glow::TEXTURE_2D, Some(name));
                gl.tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    1,
                    1,
                    glow::RGBA,
                    glow::FLOAT,
                    glow::PixelUnpackData::Slice(Some(&sample)),
                );
            }
            renderer.clear(Color {
                r: 0.,
                g: 0.,
                b: 0.,
                a: 0.,
            });
            renderer.state_mut().set_source_color_description(metadata);
            renderer.draw_texture(&src, output.logical_viewport, 1.);
            let mut result = [0u8; 16];
            unsafe {
                gl.read_pixels(
                    8,
                    8,
                    1,
                    1,
                    glow::RGBA,
                    glow::FLOAT,
                    glow::PixelPackData::Slice(Some(&mut result)),
                );
                assert_eq!(gl.get_error(), glow::NO_ERROR);
            }
            let cpu = hdr_color::to_working(v, metadata, mode, 203., 1000.);
            for i in 0..4 {
                let actual =
                    f32::from_ne_bytes(result[i * 4..i * 4 + 4].try_into().unwrap()) as f64;
                near(actual, cpu[i], 0.003 + cpu[i].abs() * 0.002);
            }
        }
    }
    renderer.cancel_frame();
}
#[test]
fn managed_repair_resolves_only_selected_physical_pixels_source_case() {
    let (context, mut renderer) = renderer();
    if !renderer.supports_managed_color() {
        return;
    }
    let size = Size::new(16, 16);
    let target = target(&context, size);
    renderer.set_output_context(context_for(size));
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(Color {
        r: 1.,
        g: 1.,
        b: 1.,
        a: 1.,
    });
    let gl = context.gl().unwrap();
    unsafe {
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.clear_color(0., 1., 0., 1.);
        gl.clear(glow::COLOR_BUFFER_BIT);
    }
    renderer.apply_repaint(Rect::new(1, 1, 4, 4));
    assert!(renderer.end_frame(&target));
    let mut top = [0u8; 4];
    let mut bottom = [0u8; 4];
    unsafe {
        gl.read_pixels(
            2,
            13,
            1,
            1,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut top)),
        );
        gl.read_pixels(
            2,
            2,
            1,
            1,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut bottom)),
        );
        assert_eq!(gl.get_error(), glow::NO_ERROR);
    }
    assert!(top[..3].iter().all(|&c| c >= 254), "{top:?}");
    assert_eq!(bottom, [0, 255, 0, 255]);
}
#[test]
fn alternating_three_output_sizes_does_not_reallocate_scratch_source_case() {
    let (context, mut renderer) = renderer();
    if !renderer.supports_managed_color() {
        return;
    }
    let sizes = [Size::new(8, 8), Size::new(12, 10), Size::new(16, 12)];
    let targets = sizes.map(|size| target(&context, size));
    let mut handles = [None; 3];
    for round in 0..4 {
        for i in 0..3 {
            renderer.set_output_context(context_for(sizes[i]));
            assert!(renderer.begin_frame(targets[i].clone()));
            let name = renderer.working_texture().unwrap();
            if round == 0 {
                handles[i] = Some(name);
            } else {
                assert_eq!(handles[i], Some(name));
            }
            renderer.cancel_frame();
        }
    }
    assert_ne!(handles[0], handles[1]);
    assert_ne!(handles[1], handles[2]);
    assert_ne!(handles[2], handles[0]);
}
#[test]
fn output_probe_restores_split_framebuffer_and_texture_bindings_source_case() {
    let (context, mut renderer) = renderer();
    if !renderer.supports_managed_color() {
        return;
    }
    let target = target(&context, Size::new(16, 16));
    assert!(renderer.begin_frame(target.clone()));
    let gl = context.gl().unwrap();
    let (read, draw, texture) = unsafe {
        let (read, draw, texture) = (
            gl.create_framebuffer().unwrap(),
            gl.create_framebuffer().unwrap(),
            gl.create_texture().unwrap(),
        );
        gl.bind_framebuffer(glow::READ_FRAMEBUFFER, Some(read));
        gl.bind_framebuffer(glow::DRAW_FRAMEBUFFER, Some(draw));
        gl.bind_texture(glow::TEXTURE_2D, Some(texture));
        (read, draw, texture)
    };
    assert!(!renderer.supports_hdr_output(&target)); // actual 8-bit pbuffer
    unsafe {
        assert_eq!(
            gl.get_parameter_framebuffer(glow::READ_FRAMEBUFFER_BINDING),
            Some(read)
        );
        assert_eq!(
            gl.get_parameter_framebuffer(glow::DRAW_FRAMEBUFFER_BINDING),
            Some(draw)
        );
        assert_eq!(
            gl.get_parameter_texture(glow::TEXTURE_BINDING_2D),
            Some(texture)
        );
        assert_eq!(gl.get_error(), glow::NO_ERROR);
        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.bind_texture(glow::TEXTURE_2D, None);
        gl.delete_framebuffer(read);
        gl.delete_framebuffer(draw);
        gl.delete_texture(texture);
    }
    renderer.cancel_frame();
}

#[test]
fn release_last_target_detaches_native_surface_after_managed_frame() {
    let (context, mut renderer) = renderer();
    let size = Size::new(8, 8);
    let target = target(&context, size);
    let mut output = context_for(size);
    output.has_hdr_content = renderer.supports_managed_color();
    renderer.set_output_context(output);
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(Color {
        r: 1.,
        g: 0.,
        b: 0.,
        a: 1.,
    });
    assert!(renderer.end_frame(&target));
    assert!(context.is_current_on(target.borrow().surface()));
    assert!(renderer.release_target(&target));
    assert!(!context.is_current_on(target.borrow().surface()));
}

#[test]
fn pq_scene_resolves_to_srgb_without_changing_display_source_case() {
    let (context, mut renderer) = renderer();
    if !renderer.supports_managed_sdr_capture() {
        return;
    }
    let size = Size::new(24, 8);
    let target = target(&context, size);
    let output = OutputRenderContext {
        output_id: "display".into(),
        logical_viewport: Rect::from(size),
        native_target_size: size,
        frame: 35,
        ..Default::default()
    };
    renderer.set_output_context(output.clone());
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(Color {
        r: 1.,
        g: 0.,
        b: 0.,
        a: 1.,
    });
    let dark = renderer
        .uploader()
        .create(
            Size::new(1, 1),
            &[76, 76, 76, 255],
            4,
            PixelFormat::Rgba8888,
        )
        .unwrap();
    let bright = renderer
        .uploader()
        .create(
            Size::new(1, 1),
            &[192, 192, 192, 255],
            4,
            PixelFormat::Rgba8888,
        )
        .unwrap();
    let mut capture = output.clone();
    capture.color_mode = Mode::HdrPq;
    let paint = |r: &mut EglRenderer| {
        assert_eq!(r.state().output_context().color_mode, Mode::Sdr);
        assert!(r.state().color_managed());
        r.state_mut()
            .set_source_color_description(desc(P::Bt2020, T::Pq));
        r.draw_texture(dark.as_ref(), Rect::new(0, 0, 8, 8), 1.);
        r.draw_texture(bright.as_ref(), Rect::new(8, 0, 8, 8), 1.);
        r.state_mut()
            .set_source_color_description(ColorDescription::default());
        r.fill_rect(
            Rect::new(16, 0, 8, 8),
            Color {
                r: 0.5,
                g: 0.5,
                b: 0.5,
                a: 1.,
            },
        );
    };
    let image = renderer.capture_image(&capture, size, paint);
    assert_eq!(image.size(), size);
    for shift in [0, 8, 16] {
        near(((image.pixel(4, 4) >> shift) & 255) as f64, 88., 4.);
        assert!(((image.pixel(12, 4) >> shift) & 255) > 220);
        near(((image.pixel(20, 4) >> shift) & 255) as f64, 128., 2.);
    }
    let pending = renderer.capture_image_later(&capture, size, paint).unwrap();
    assert_eq!(pending.take().bits(), image.bits());
    assert_eq!(renderer.state().output_context(), &output);
    let gl = context.gl().unwrap();
    let mut pixel = [0u8; 4];
    unsafe {
        gl.read_pixels(
            2,
            2,
            1,
            1,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut pixel)),
        );
    }
    assert_eq!(pixel, [255, 0, 0, 255]);
    renderer.cancel_frame();
}

#[test]
fn managed_offscreen_retains_absolute_working_light_and_resolves_capture() {
    use lawn_compositor::render::texture::Texture;
    let (context, mut renderer) = renderer();
    if !renderer.supports_managed_color() {
        return;
    }
    let size = Size::new(8, 8);
    let target = target(&context, size);
    let output = context_for(size);
    renderer.set_output_context(output.clone());
    assert!(renderer.begin_frame(target.clone()));
    let mut texture: Option<Box<dyn Texture>> = None;
    let gray = Color {
        r: 0.5,
        g: 0.5,
        b: 0.5,
        a: 1.,
    };
    assert!(renderer.render_to_texture(
        &mut texture,
        Rect::new(1, 1, 4, 4),
        Rect::default(),
        |r| {
            assert!(r.state().color_managed());
            r.fill_rect(Rect::new(1, 1, 4, 4), gray);
        }
    ));
    let texture = texture
        .as_deref()
        .unwrap()
        .downcast_ref::<GlTexture>()
        .unwrap();
    assert_eq!(texture.properties().working_color.get(), Some(Mode::Sdr));
    assert_eq!(texture.properties().working_white.get(), 1.);
    assert_eq!(texture.properties().working_peak.get(), 100.);
    assert!(renderer.can_reuse_texture(texture));
    let image = renderer.capture_frame(|r| {
        r.clear(Color::default());
        r.draw_texture(texture, Rect::new(0, 0, 8, 8), 1.);
    });
    for shift in [0, 8, 16] {
        near(((image.pixel(4, 4) >> shift) & 255) as f64, 128., 2.);
    }
    let image2 = renderer.render_to_image(Size::new(4, 4), |r| r.clear(gray));
    assert_eq!(image2.size(), Size::new(4, 4));
    for shift in [0, 8, 16] {
        near(((image2.pixel(2, 2) >> shift) & 255) as f64, 128., 2.);
    }
    renderer.cancel_frame();
}

#[test]
fn managed_transition_snapshot_unrotates_letterbox_and_restores_frame_anchor() {
    use lawn_compositor::render::texture::Texture;
    let (context, mut renderer) = renderer();
    if !renderer.supports_managed_color() {
        return;
    }
    let source_target = target(&context, Size::new(64, 48));
    let original = renderer.state().output_context().clone();
    let output = OutputRenderContext {
        output_id: "transition".into(),
        logical_viewport: Rect::new(10, 20, 32, 48),
        native_target_size: Size::new(64, 48),
        native_content_rect: Rect::new(8, 8, 48, 32),
        transform: 1,
        color_mode: Mode::HdrPq,
        ..Default::default()
    };
    assert!(!renderer.in_frame());
    let snapshot = renderer
        .capture_transition_texture(source_target, output, |r| {
            assert!(r.state().capturing);
            assert!(r.state().color_managed());
            assert_eq!(r.state().output_context().transform, 0);
            assert_eq!(r.state().output_context().color_mode, Mode::Sdr);
            r.clear(Color {
                r: 0.,
                g: 1.,
                b: 0.,
                a: 1.,
            });
        })
        .unwrap();
    assert_eq!(snapshot.size(), Size::new(32, 48));
    assert!(snapshot.properties().inverted.get());
    assert_eq!(snapshot.properties().working_color.get(), None);
    assert!(!renderer.in_frame());
    assert!(!renderer.state().capturing);
    assert_eq!(renderer.state().output_context(), &original);
    let next = target(&context, Size::new(8, 8));
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: Rect::new(0, 0, 8, 8),
        native_target_size: Size::new(8, 8),
        ..Default::default()
    });
    assert!(renderer.begin_frame(next));
    let image =
        renderer.capture_frame(|r| r.draw_texture(snapshot.as_ref(), Rect::new(0, 0, 8, 8), 1.));
    // FP16 matrix round-trip can leave one UNORM code of residual chroma.
    let pixel = image.pixel(4, 4);
    assert_eq!(pixel >> 24, 255);
    near(((pixel >> 16) & 255) as f64, 0., 1.);
    near(((pixel >> 8) & 255) as f64, 255., 1.);
    near((pixel & 255) as f64, 0., 1.);
}

#[test]
fn sdr_transition_and_capture_ignore_excluded_opaque_effect_without_requiring_managed_color() {
    use lawn_compositor::scene::{
        node::{Content, Node, NodeView},
        node_behavior::{ColorNode, NodeBehavior},
        scene::Scene,
    };
    struct Excluded;
    impl NodeBehavior for Excluded {
        fn content(&self) -> Content {
            Content::Opaque
        }
        fn occludes_output(&self, _: &NodeView, _: &dyn Renderer) -> bool {
            true
        }
        fn paint(&self, _: &NodeView, renderer: &mut dyn Renderer, rect: Rect) {
            renderer.fill_rect(
                rect,
                Color {
                    r: 0.,
                    g: 0.,
                    b: 1.,
                    a: 1.,
                },
            );
        }
    }
    let (context, mut renderer) = renderer();
    let size = Size::new(8, 8);
    let source = target(&context, size);
    let output = OutputRenderContext {
        output_id: "desk".into(),
        logical_viewport: Rect::from(size),
        native_target_size: size,
        ..Default::default()
    };
    let scene = Scene::default();
    scene.set_size(size);
    let allowed = ColorNode::create(
        Color {
            r: 1.,
            g: 0.,
            b: 0.,
            a: 1.,
        },
        "allowed",
    );
    allowed.set_geometry(Rect::from(size));
    scene.root().add_child(allowed).ok().unwrap();
    let excluded = Node::with_behavior("excluded desk effect", Rc::new(Excluded));
    excluded.set_geometry(Rect::from(size));
    excluded.set_excluded_from_capture(true);
    scene.root().add_child(excluded).ok().unwrap();
    let snapshot = renderer
        .capture_transition_texture(source, output.clone(), |r| {
            assert!(r.state().capturing);
            assert!(!r.state().color_managed());
            scene.root().render_for_capture(r);
        })
        .unwrap();
    assert!(!renderer.in_frame());
    renderer.set_output_context(output);
    assert!(renderer.begin_frame(target(&context, size)));
    let image = renderer.capture_frame(|r| r.draw_texture(snapshot.as_ref(), Rect::from(size), 1.));
    assert_eq!(image.pixel(4, 4), 0xffff0000);
    renderer.cancel_frame();
}
