// Copyright 2012 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Upstream: chromium/src/ui/compositor_extra/shadow_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
#![allow(unsafe_code)]
use glow::HasContext;
use lawn_compositor::{
    decoration::{
        raster::Corners,
        shadow::{ShadowGeometry, ShadowLayer, ShadowStyle, paint_shadow, paint_stretched_shadow},
    },
    render::{
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        gl_texture::GlTexture,
        output_render_context::OutputRenderContext,
        renderer::{Color, Renderer, TEXTURE_CACHE_LIMIT, cached_texture_set},
        shape_mask::{ShapeRaster, rasterize_shape, rasterize_shape_outline, shape_key},
    },
};
use lawn_toolkit::{
    base::geometry::{Insets, Point, PointF, Rect, RectF, Size},
    ui::{
        bitmap::Bitmap,
        geometry::{PointF as UiPoint, RectF as UiRect},
        path::{FillRule, Path},
    },
};
use std::{cell::RefCell, rc::Rc};
const CLEAR: Color = Color {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 0.,
};
fn layer(sigma: f32, x: i32, y: i32, a: f32) -> ShadowLayer {
    ShadowLayer {
        sigma,
        offset: Point::new(x, y),
        opacity: a,
    }
}
fn style(active: bool) -> ShadowStyle {
    let s = if active { 1. } else { 0.55 };
    [
        layer(24., 0, 14, 0.22 * s),
        layer(9., 0, 7, 0.15 * s),
        layer(1.5, 0, 1, 0.16 * s),
    ]
}
fn radius(size: Size) -> i32 {
    14.min(size.width / 2).min(size.height / 2)
}
fn geometry(size: Size, radius: i32, style: ShadowStyle, scale: i32) -> ShadowGeometry {
    ShadowGeometry::new(size, radius, style, scale, Corners::all(), Path::new())
}
fn alpha(image: &Bitmap<'_>, x: i32, y: i32) -> i32 {
    (image.pixel(x, y) >> 24) as i32
}
#[test]
fn source_shadow_offset_margins_units_and_canonical_radius() {
    let style = [
        layer(2., 1, 2, 0.4),
        layer(1., -2, -3, 0.2),
        ShadowLayer::default(),
    ];
    let g = geometry(Size::new(300, 200), 11, style, 1);
    assert_eq!(g.margins(), Insets::new(5, 6, 7, 8));
    assert_eq!(g.paint_bounds(), Rect::new(-5, -6, 312, 214));
    for scale in [2, 4] {
        let scaled = geometry(Size::new(300, 200), 11, style, scale);
        assert_eq!(scaled.paint_bounds(), g.paint_bounds());
        assert_eq!(
            scaled.raster_size(),
            Size::new(
                g.raster_size().width * scale,
                g.raster_size().height * scale
            )
        );
        assert_ne!(scaled.key(), g.key());
    }
    assert!(
        geometry(Size::new(0, 2), 0, style, 1)
            .paint_bounds()
            .is_empty()
    );
    assert!(
        geometry(Size::new(2, 2), 0, style, 0)
            .paint_bounds()
            .is_empty()
    );
    let largest = geometry(Size::new(1000, 1000), ShadowGeometry::MAX_RADIUS, style, 1);
    let larger = geometry(
        Size::new(1000, 1000),
        ShadowGeometry::MAX_RADIUS + 40,
        style,
        1,
    );
    assert_eq!(largest.key(), larger.key());
    assert_eq!(largest.raster_size(), larger.raster_size());
}
#[test]
fn source_tiny_and_large_slices_are_bounded_and_do_not_overlap() {
    let largest = geometry(Size::new(1 << 16, 1 << 16), 14, style(true), 1);
    for size in [
        Size::new(1, 1),
        Size::new(2, 2),
        Size::new(3, 40),
        Size::new(40, 3),
        Size::new(21, 31),
        Size::new(100, 400),
        Size::new(100000, 100000),
    ] {
        let g = geometry(size, radius(size), style(true), 1);
        let mut area = 0i64;
        for (i, rect) in g.targets().iter().enumerate() {
            assert!(rect.width() >= 0 && rect.height() >= 0);
            area += i64::from(rect.width()) * i64::from(rect.height());
            for prior in &g.targets()[..i] {
                assert!(rect.intersected(*prior).is_empty());
            }
        }
        assert_eq!(
            area,
            i64::from(g.paint_bounds().width()) * i64::from(g.paint_bounds().height())
        );
        assert!(g.raster_size().width <= largest.raster_size().width);
        assert!(g.raster_size().height <= largest.raster_size().height);
    }
}
fn arrowed_popup(size: Size) -> Path {
    // Same winding-union coverage as source rounded body plus triangle.
    // Toolkit's pinned Path has no boolean unite operation.
    let body = (size.height - 9) as f64;
    let mut p = Path::new();
    p.add_rounded_rect(
        UiRect {
            x: 0.,
            y: 0.,
            width: size.width as f64,
            height: body,
        },
        10.,
        10.,
    );
    let cx = size.width as f64 / 2.;
    p.move_to(UiPoint {
        x: cx - 10.,
        y: body - 1.,
    });
    p.line_to(UiPoint {
        x: cx + 10.,
        y: body - 1.,
    });
    p.line_to(UiPoint {
        x: cx,
        y: size.height as f64,
    });
    p.close();
    p
}
#[test]
fn source_silhouette_stretches_only_straight_runs() {
    let size = Size::new(160, 700);
    let style = [
        layer(14., 0, 8, 0.22 * 0.85),
        layer(6., 0, 4, 0.15 * 0.85),
        layer(1.5, 0, 1, 0.16 * 0.85),
    ];
    for scale in [1, 2] {
        let g = ShadowGeometry::new(size, 0, style, scale, Corners::all(), arrowed_popup(size));
        assert!(!g.paint_bounds().is_empty());
        assert!(g.canonical_size().height < 200, "{:?}", g.canonical_size());
        assert_eq!(g.canonical_size().width, size.width);
        assert_eq!(g.sources()[4].height(), scale);
        let area: i64 = g
            .targets()
            .iter()
            .map(|r| i64::from(r.width()) * i64::from(r.height()))
            .sum();
        assert_eq!(
            area,
            i64::from(g.paint_bounds().width()) * i64::from(g.paint_bounds().height())
        );
    }
}
#[test]
fn shape_raster_native_toolkit_coverage_and_physical_outline() {
    let mut path = Path::new();
    path.add_rect(UiRect {
        x: 2.,
        y: 3.,
        width: 10.,
        height: 8.,
    });
    let raster = ShapeRaster::covering(RectF::new(2., 3., 10., 8.), 1.5, 2);
    assert_eq!(raster.size, Size::new(19, 17));
    assert_eq!(raster.offset, PointF::new(-1., -2.));
    assert_eq!(raster.key(), "1.5:19x17:-1,-2");
    assert_eq!(
        raster.target(),
        RectF::new(1. / 1.5, 2. / 1.5, 19. / 1.5, 17. / 1.5)
    );
    let hash = shape_key(&path);
    assert_eq!(hash, "fe509d17caf6f2710d2e94d81be379bbd3d341e3");
    let mut alternate = path.clone();
    alternate.fill_rule = FillRule::EvenOdd;
    assert_ne!(shape_key(&alternate), hash);
    assert_ne!(shape_key(&path.translated(1., 0.)), hash);
    let image = rasterize_shape(&path, &raster);
    assert_eq!(image.size(), raster.size);
    assert_eq!(image.pixel(5, 6), 0xffffffff);
    assert_eq!(image.pixel(0, 0), 0);
    for pixel in image.bits().chunks_exact(4) {
        assert_eq!(pixel[0], pixel[3]);
        assert_eq!(pixel[1], pixel[3]);
        assert_eq!(pixel[2], pixel[3]);
    }
    let red = Color {
        r: 1.,
        g: 0.,
        b: 0.,
        a: 1.,
    };
    let green = Color {
        r: 0.,
        g: 1.,
        b: 0.,
        a: 1.,
    };
    let outline = rasterize_shape_outline(&path, &raster, 1., red, green);
    assert_eq!(outline.pixel(8, 8), 0);
    assert_eq!(outline.pixel(0, 0), 0);
    // The fill and the thin ring stay in device pixels.
    assert!(outline.pixel(2, 7) & 0xff00 > 0);
    let outer_only = rasterize_shape_outline(&path, &raster, 1., red, CLEAR);
    assert!(outer_only.pixel(1, 7) & 0xff0000 > 0);
    assert_eq!(outer_only.pixel(2, 7), 0);
    assert_eq!(outer_only.pixel(8, 8), 0);
}
struct Frame {
    context: Rc<EglContext>,
    renderer: EglRenderer,
    target: Rc<RefCell<EglRenderTarget>>,
}
impl Frame {
    fn new() -> Self {
        let size = Size::new(900, 650);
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
        assert!(renderer.begin_frame(target.clone()));
        Self {
            context,
            renderer,
            target,
        }
    }
    fn shadow_image(&mut self, g: &ShadowGeometry) -> Bitmap<'static> {
        let texture = g.render(&mut self.renderer).unwrap();
        self.renderer.render_to_image(g.raster_size(), |r| {
            r.draw_texture(texture.as_ref(), Rect::from(g.raster_size()), 1.)
        })
    }
    fn pixels(&self) -> Vec<u8> {
        let mut result = vec![0; 900 * 650 * 4];
        let gl = self.context.gl().unwrap();
        unsafe {
            gl.read_pixels(
                0,
                0,
                900,
                650,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut result)),
            );
            assert_eq!(gl.get_error(), glow::NO_ERROR);
        }
        result
    }
}
fn channel(p: &[u8], x: i32, y: i32, c: usize) -> i32 {
    p[((649 - y) as usize * 900 + x as usize) * 4 + c] as i32
}
#[test]
fn native_source_slices_sample_rendered_texture_at_scales_and_tiny_sizes() {
    let mut f = Frame::new();
    for scale in [1, 2] {
        for size in [
            Size::new(1, 1),
            Size::new(2, 31),
            Size::new(41, 3),
            Size::new(73, 91),
            Size::new(600, 400),
        ] {
            let g = geometry(size, radius(size), style(true), scale);
            let image = f.shadow_image(&g);
            assert_eq!(image.size(), g.raster_size());
            f.renderer.clear(CLEAR);
            paint_shadow(
                &mut f.renderer,
                &g,
                Point::new(100, 100),
                1.,
                PointF::default(),
            );
            let actual = f.pixels();
            for i in 0..9 {
                let destination = g.targets()[i];
                let source = g.sources()[i];
                for y in 0..destination.height() {
                    for x in 0..destination.width() {
                        let expected = if i == 4 || source.is_empty() {
                            0
                        } else {
                            let u = source.x() as f64
                                + (x as f64 + 0.5) * source.width() as f64
                                    / destination.width() as f64
                                - 0.5;
                            let v = source.y() as f64
                                + (y as f64 + 0.5) * source.height() as f64
                                    / destination.height() as f64
                                - 0.5;
                            let x0 = (u.floor() as i32).clamp(source.left(), source.right() - 1);
                            let x1 =
                                (u.floor() as i32 + 1).clamp(source.left(), source.right() - 1);
                            let y0 = (v.floor() as i32).clamp(source.top(), source.bottom() - 1);
                            let y1 =
                                (v.floor() as i32 + 1).clamp(source.top(), source.bottom() - 1);
                            let fx = u - u.floor();
                            let fy = v - v.floor();
                            ((1. - fy)
                                * ((1. - fx) * alpha(&image, x0, y0) as f64
                                    + fx * alpha(&image, x1, y0) as f64)
                                + fy * ((1. - fx) * alpha(&image, x0, y1) as f64
                                    + fx * alpha(&image, x1, y1) as f64))
                                .round() as i32
                        };
                        let px = 100 + destination.x() + x;
                        let py = 100 + destination.y() + y;
                        assert!(
                            (channel(&actual, px, py, 3) - expected).abs() <= 1,
                            "{size:?}@{scale} slice {i} {px},{py}"
                        );
                        assert_eq!(channel(&actual, px, py, 0), 0);
                    }
                }
            }
        }
    }
}
#[test]
fn native_source_stretched_shadow_cache_and_target_retirement() {
    let mut f = Frame::new();
    let size = Size::new(120, 135);
    for scale in [1, 2] {
        let g = geometry(size, 10, style(true), scale);
        f.renderer.clear(CLEAR);
        paint_shadow(
            &mut f.renderer,
            &g,
            Point::new(100, 100),
            1.,
            PointF::default(),
        );
        let expected = f.pixels();
        f.renderer.clear(CLEAR);
        paint_stretched_shadow(
            &mut f.renderer,
            &g,
            Rect::new(100, 100, size.width, size.height),
            1.,
        );
        assert_eq!(f.pixels(), expected);
        let nearby = geometry(Size::new(120, 150), 10, style(true), scale);
        f.renderer.clear(CLEAR);
        paint_stretched_shadow(
            &mut f.renderer,
            &nearby,
            Rect::new(100, 100, size.width, size.height),
            1.,
        );
        let actual = f.pixels();
        let mut worst = 0;
        for y in 0..650 {
            for x in 0..900 {
                if !(100..100 + size.width).contains(&x) || !(100..100 + size.height).contains(&y) {
                    worst =
                        worst.max((channel(&expected, x, y, 3) - channel(&actual, x, y, 3)).abs());
                }
            }
        }
        assert!(worst <= 5, "{worst}");
    }
    f.renderer.state_mut().clear_texture_cache();
    let small = [
        layer(1., 0, 0, 0.2),
        layer(0., 0, 0, 0.1),
        ShadowLayer::default(),
    ];
    let g = geometry(Size::new(300, 200), 0, small, 1);
    paint_shadow(
        &mut f.renderer,
        &g,
        Point::new(100, 100),
        1.,
        PointF::default(),
    );
    let name = {
        let set = cached_texture_set(&mut f.renderer, g.key(), |_| panic!("cache miss"));
        set[0]
            .as_ref()
            .unwrap()
            .downcast_ref::<GlTexture>()
            .unwrap()
            .name()
    };
    assert!(unsafe { f.context.gl().unwrap().is_texture(name) });
    for i in 1..=16 {
        let mut variant = small;
        variant[0].offset = Point::new(i, 0);
        let g = geometry(Size::new(300, 200), 0, variant, 1);
        paint_shadow(
            &mut f.renderer,
            &g,
            Point::new(100, 100),
            1.,
            PointF::default(),
        );
    }
    assert_eq!(f.renderer.state().texture_cache_size(), TEXTURE_CACHE_LIMIT);
    assert!(!unsafe { f.context.gl().unwrap().is_texture(name) });
    assert!(f.renderer.release_target(&f.target));
    assert_eq!(f.renderer.state().texture_cache_size(), 0);
    assert!(f.renderer.begin_frame(f.target.clone()));
    let misses = f.renderer.state().texture_cache_misses();
    paint_shadow(
        &mut f.renderer,
        &g,
        Point::new(100, 100),
        1.,
        PointF::default(),
    );
    assert_eq!(f.renderer.state().texture_cache_misses(), misses + 1);
}
#[test]
fn native_source_rounded_corner_and_silhouette_apertures() {
    let mut f = Frame::new();
    let window = Size::new(400, 300);
    let wedge = |f: &mut Frame, corners| {
        let g = ShadowGeometry::new(window, 14, style(true), 1, corners, Path::new());
        let image = f.shadow_image(&g);
        let x = g.margins().left;
        let y = g.margins().top + g.canonical_size().height - 1;
        alpha(&image, x + 1, y - 1) + alpha(&image, x + 2, y - 2)
    };
    assert!(wedge(&mut f, Corners::all()) > 0);
    assert_eq!(wedge(&mut f, Corners::top()), 0);
    for scale in [1, 2] {
        let window = Size::new(160, 700);
        let style = [
            layer(14., 0, 8, 0.22 * 0.85),
            layer(6., 0, 4, 0.15 * 0.85),
            layer(1.5, 0, 1, 0.16 * 0.85),
        ];
        let g = ShadowGeometry::new(
            window,
            0,
            style,
            scale,
            Corners::all(),
            arrowed_popup(window),
        );
        let image = f.shadow_image(&g);
        let mid = g.sources()[4];
        for x in 0..image.width() {
            assert_eq!(alpha(&image, x, mid.top() - 1), alpha(&image, x, mid.top()));
            assert_eq!(
                alpha(&image, x, mid.bottom() - 1),
                alpha(&image, x, mid.bottom())
            );
        }
        let x = g.margins().left * scale;
        let bottom = (g.margins().top + g.canonical_size().height) * scale;
        assert_eq!(alpha(&image, x + 80 * scale, bottom - 4 * scale), 0);
        assert!(
            alpha(&image, x + 80 * scale, bottom + 2 * scale)
                > alpha(&image, x + 40 * scale, bottom + 2 * scale)
        );
    }
}

#[test]
fn source_decoration_raster_continuous_corners_and_premultiplied_blend() {
    use lawn_compositor::decoration::raster::{
        Image, fill_continuous_rounded_rect, fill_rounded_rect,
    };
    let mut window = Image::new(Size::new(20, 20));
    let white = Color {
        r: 1.,
        g: 1.,
        b: 1.,
        a: 1.,
    };
    fill_continuous_rounded_rect(
        &mut window,
        RectF::new(0., 0., 20., 20.),
        10.,
        white,
        Corners::all(),
    );
    assert!(window.bits()[(2 * 20 + 2) * 4 + 3] > 240);
    let mut circle = Image::new(Size::new(20, 20));
    fill_rounded_rect(
        &mut circle,
        RectF::new(0., 0., 20., 20.),
        10.,
        white,
        Corners::all(),
    );
    assert!(circle.bits()[(2 * 20 + 2) * 4 + 3] < window.bits()[(2 * 20 + 2) * 4 + 3]);
    let mut image = Image::new(Size::new(1, 1));
    image.blend(
        0,
        0,
        Color {
            r: 1.,
            g: 0.,
            b: 0.,
            a: 0.5,
        },
        1.,
    );
    assert_eq!(image.bits(), &[128, 0, 0, 128]);
    image.blend(
        0,
        0,
        Color {
            r: 0.,
            g: 1.,
            b: 0.,
            a: 0.5,
        },
        0.5,
    );
    assert_eq!(image.bits(), &[96, 64, 0, 160]);
}

#[test]
fn source_lobes_reach_renderer_in_scaled_image_pixels() {
    use lawn_compositor::render::{
        renderer::{RenderState, ShadowLobe},
        texture::{Texture, TextureMetadata},
    };
    use lawn_toolkit::base::transform::AffineTransform;
    #[derive(Default)]
    struct FakeRenderer {
        state: RenderState,
        lobes: Vec<ShadowLobe>,
    }
    struct FakeTexture {
        size: Size,
        metadata: TextureMetadata,
    }
    impl Texture for FakeTexture {
        fn metadata(&self) -> &TextureMetadata {
            &self.metadata
        }
        fn size(&self) -> Size {
            self.size
        }
    }
    impl Renderer for FakeRenderer {
        fn state(&self) -> &RenderState {
            &self.state
        }
        fn state_mut(&mut self) -> &mut RenderState {
            &mut self.state
        }
        fn viewport_size(&self) -> Size {
            Size::new(900, 650)
        }
        fn clear(&mut self, _: Color) {}
        fn fill_rect(&mut self, _: Rect, _: Color) {}
        fn draw_texture(&mut self, _: &dyn Texture, _: Rect, _: f32) {}
        fn draw_texture_mapped(&mut self, _: &dyn Texture, _: Rect, _: f32, _: &AffineTransform) {}
        fn render_shadow(
            &mut self,
            size: Size,
            lobes: &[ShadowLobe],
            paint: &mut dyn FnMut(&mut dyn Renderer),
        ) -> Option<Box<dyn Texture>> {
            self.lobes = lobes.to_vec();
            paint(self);
            Some(Box::new(FakeTexture {
                size,
                metadata: TextureMetadata::default(),
            }))
        }
    }
    let style = [
        layer(2.5, 1, 3, 0.4),
        layer(1., 0, 0, 0.),
        layer(4., -2, 0, 0.1),
    ];
    let geometry = geometry(Size::new(300, 200), 11, style, 2);
    let mut renderer = FakeRenderer::default();
    let texture = geometry.render(&mut renderer).unwrap();
    assert_eq!(texture.size(), geometry.raster_size());
    assert_eq!(
        renderer.lobes,
        vec![
            ShadowLobe {
                sigma: 5.,
                offset: Point::new(2, 6),
                opacity: 0.4
            },
            ShadowLobe {
                sigma: 8.,
                offset: Point::new(-4, 0),
                opacity: 0.1
            }
        ]
    );
    let invisible = ShadowGeometry::new(
        Size::new(300, 200),
        11,
        [
            layer(2., 0, 0, 0.),
            ShadowLayer::default(),
            ShadowLayer::default(),
        ],
        1,
        Corners::all(),
        Path::new(),
    );
    assert!(invisible.render(&mut renderer).is_none());
}
#[test]
fn source_moves_and_regular_resizes_reuse_same_native_shadow() {
    let mut f = Frame::new();
    for i in 0..100 {
        let g = geometry(Size::new(500 + i, 400 + i), 11, style(true), 1);
        paint_shadow(&mut f.renderer, &g, Point::new(i, i), 1., PointF::default());
    }
    assert_eq!(f.renderer.state().texture_cache_misses(), 1);
    let inactive = geometry(Size::new(500, 400), 11, style(false), 1);
    paint_shadow(
        &mut f.renderer,
        &inactive,
        Point::default(),
        1.,
        PointF::default(),
    );
    assert_eq!(f.renderer.state().texture_cache_misses(), 2);
}
