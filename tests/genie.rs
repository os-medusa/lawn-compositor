// Copyright 2026 Jordi Gomez <gnugomez@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::scene::genie::*;
use lawn_toolkit::base::geometry::{PointF, RectF};
use std::f64::consts::PI;
fn screen() -> RectF {
    RectF::new(0., 0., 1920., 1080.)
}
fn window() -> RectF {
    RectF::new(200., 100., 800., 600.)
}
fn tall() -> RectF {
    RectF::new(200., 100., 800., 960.)
}
fn bottom_icon() -> RectF {
    RectF::new(560., 1020., 48., 48.)
}
const LENGTH: f64 = 400.;
const FUNNEL_MS: f64 = 0.445 * LENGTH;
const SLIDE_START_MS: f64 = 0.34 * LENGTH;
fn setup(window: RectF, icon: RectF, restore: bool) -> GenieSetup {
    GenieSetup {
        frame: window,
        drawn: window,
        icon,
        screen: screen(),
        duration_ms: LENGTH,
        grid_resolution: 50.,
        restore,
        ..Default::default()
    }
}
fn at(f: &GenieFrame, c: i32, r: i32) -> PointF {
    f.points[(r * (f.columns + 1) + c) as usize]
}
fn near(a: f64, b: f64, tolerance: f64) {
    assert!((a - b).abs() <= tolerance, "{a} != {b}");
}
fn covers(f: &GenieFrame, rect: RectF) {
    assert_eq!(f.points.len(), ((f.columns + 1) * (f.rows + 1)) as usize);
    for r in 0..=f.rows {
        for c in 0..=f.columns {
            let p = at(f, c, r);
            near(
                p.x,
                rect.x() + rect.width() * c as f64 / f.columns as f64,
                1e-6,
            );
            near(
                p.y,
                rect.y() + rect.height() * r as f64 / f.rows as f64,
                1e-6,
            );
        }
    }
}
fn same(a: &GenieFrame, b: &GenieFrame) {
    assert_eq!(a.points.len(), b.points.len());
    for (p, q) in a.points.iter().zip(&b.points) {
        near(p.x, q.x, 1e-6);
        near(p.y, q.y, 1e-6);
    }
}
#[test]
fn original_grid_resolution_cap_and_reused_storage() {
    let f = genie_frame(&setup(window(), bottom_icon(), false), 0.);
    assert_eq!((f.columns, f.rows), (16, 12));
    let mut s = setup(RectF::new(0., 0., 3840., 2100.), bottom_icon(), false);
    s.grid_resolution = 1.;
    let mut f = genie_frame(&s, 0.);
    assert_eq!((f.columns, f.rows), (128, 128));
    let ptr = f.points.as_ptr();
    genie_frame_into(&s, 133., &mut f);
    assert_eq!(ptr, f.points.as_ptr());
}
#[test]
fn original_every_frame_within_envelope_and_restore() {
    for w in [window(), tall()] {
        for icon in [bottom_icon(), RectF::new(8., 500., 48., 48.)] {
            for restore in [false, true] {
                let mut s = setup(w, icon, restore);
                s.drawn = w.adjusted(-64., -64., 64., 64.);
                s.dock = RectF::new(400., 1000., 1000., 80.);
                let envelope = genie_envelope(&s, genie_rise(&s));
                for i in 0..=64 {
                    for p in genie_frame(&s, i as f64 * LENGTH / 64.).points {
                        assert!(envelope.contains(p), "{p:?}");
                    }
                }
            }
        }
    }
}
#[test]
fn original_rise_and_endpoints_hold_duration() {
    let clear = setup(window(), bottom_icon(), false);
    let tall = setup(tall(), bottom_icon(), false);
    near(genie_rise_ms(&clear), 0., 1e-9);
    near(genie_duration(&clear), LENGTH, 1e-6);
    near(genie_rise_ms(&tall), FUNNEL_MS, 1e-6);
    near(genie_duration(&tall), LENGTH, 1e-6);
    covers(&genie_frame(&clear, LENGTH), bottom_icon());
    covers(&genie_frame(&tall, LENGTH), bottom_icon());
}
#[test]
fn original_window_start_and_funnel_forms_before_slide() {
    let s = setup(window(), bottom_icon(), false);
    let f = genie_frame(&s, 0.);
    covers(&f, window());
    let clip = f.clip.unwrap();
    assert_eq!(clip, RectF::new(200., 100., 800., 968.));
    let f = genie_frame(&s, FUNNEL_MS / 2.);
    near(at(&f, 0, 0).x, 200., 1e-6);
    near(at(&f, 0, 0).y, 100., 1e-6);
    near(at(&f, 0, f.rows).x, 331.41, 0.01);
    near(at(&f, f.columns, f.rows).x, 856.91, 0.01);
    near(at(&f, 0, f.rows).y, 700., 1e-6);
}
#[test]
fn original_window_squeezes_at_icon_far_edge() {
    let s = setup(window(), bottom_icon(), false);
    let slide = LENGTH - SLIDE_START_MS;
    let f = genie_frame(&s, SLIDE_START_MS + slide / 4.);
    near(at(&f, 0, 0).y, 234.73, 0.01);
    near(at(&f, 0, f.rows).y, 834.73, 0.01);
    let f = genie_frame(&s, SLIDE_START_MS + slide / 2.);
    near(at(&f, 0, 0).y, 560., 1e-6);
    near(at(&f, 0, f.rows).y, 1068., 1e-6);
    near(at(&f, 0, f.rows).x, 560., 1e-6);
    near(at(&f, f.columns, f.rows).x, 608., 1e-6);
    near(at(&f, 0, f.rows * 3 / 4).y, 560. + 508. * 0.75, 1e-6);
}
#[test]
fn original_tall_window_rises_and_restore_is_reverse() {
    let f = genie_frame(&setup(tall(), bottom_icon(), false), FUNNEL_MS / 2.);
    assert!(f.clip.is_none());
    near(at(&f, 0, 0).y, 80., 1e-6);
    near(at(&f, 0, 0).x, 200., 1e-6);
    near(at(&f, f.columns, f.rows).y, 1040., 1e-6);
    near(at(&f, f.columns, f.rows).x, 804., 1e-6);
    for w in [window(), tall()] {
        let minimize = setup(w, bottom_icon(), false);
        let restore = setup(w, bottom_icon(), true);
        for t in [0., 80., 200., 300., LENGTH] {
            same(
                &genie_frame(&restore, t),
                &genie_frame(&minimize, LENGTH - t),
            );
        }
        covers(&genie_frame(&restore, LENGTH), w);
    }
    let out = genie_frame(&setup(tall(), bottom_icon(), true), LENGTH - SLIDE_START_MS);
    let formed = (1. - (PI * 0.34 / 0.445).cos()) / 2.;
    near(at(&out, 0, 0).y, 100. - 40. * formed, 1e-6);
    near(at(&out, 0, out.rows).y, 1060. - 40. * formed, 1e-6);
}
#[test]
fn original_dock_rise_and_explicit_override_and_visibility() {
    let mut s = setup(tall(), bottom_icon(), false);
    s.dock = RectF::new(400., 1000., 1000., 80.);
    near(genie_rise(&s), 60., 1e-6);
    let rise_ms = genie_rise_ms(&s);
    assert!(!genie_over_dock(&s, rise_ms - 1.));
    assert!(genie_over_dock(&s, rise_ms));
    let formed = (1. - (PI * 0.34 / 0.445).cos()) / 2.;
    near(
        at(&genie_frame(&s, SLIDE_START_MS), 0, 0).y,
        100. - 60. * formed,
        1e-6,
    );
    s.dock = RectF::new(400., 1100., 1000., 80.);
    near(genie_rise(&s), 40., 1e-6);
    s.bump = Some(0.);
    near(genie_rise_ms(&s), 0., 1e-9);
    assert!(genie_over_dock(&s, 0.));
    s.bump = Some(25.);
    near(
        at(&genie_frame(&s, SLIDE_START_MS), 0, 0).y,
        100. - 25. * formed,
        1e-6,
    );
    let restored = setup(tall(), bottom_icon(), true);
    assert!(genie_over_dock(&restored, 0.));
    assert!(genie_over_dock(&restored, LENGTH - FUNNEL_MS - 1.));
    assert!(!genie_over_dock(&restored, LENGTH - FUNNEL_MS + 1.));
    assert!(!genie_over_dock(&restored, LENGTH));
}
#[test]
fn original_left_dock_and_shadow_follow_frame() {
    let icon = RectF::new(8., 500., 48., 48.);
    let f = genie_frame(&setup(window(), icon, false), LENGTH);
    for r in 0..=f.rows {
        near(at(&f, f.columns, r).x, 56., 1e-6);
        near(
            at(&f, f.columns, r).y,
            500. + 48. * r as f64 / f.rows as f64,
            1e-6,
        );
    }
    near(f.clip.unwrap().left(), 8., 1e-6);
    let mut s = setup(window(), bottom_icon(), false);
    s.drawn = RectF::new(180., 80., 840., 640.);
    s.grid_resolution = 20.;
    let f = genie_frame(&s, LENGTH);
    near(at(&f, 1, 1).x, 560., 1e-6);
    near(at(&f, 1, 1).y, 1020., 1e-6);
    near(f.clip.unwrap().top(), 80., 1e-6);
}
#[test]
fn original_restored_window_rises_shadow_and_all() {
    let s = GenieSetup {
        restore: true,
        frame: RectF::new(485., 263., 2091., 1469.),
        drawn: RectF::new(485., 263., 2091., 1469.).adjusted(-26., -23., 26., 29.),
        icon: RectF::new(1700., 1615., 107., 77.),
        screen: RectF::new(0., 0., 3072., 1728.),
        dock: RectF::new(0., 1632., 3072., 96.),
        ..Default::default()
    };
    let rise = genie_rise(&s);
    assert_eq!(s.frame.bottom() - s.icon.top(), rise);
    let f = genie_frame(&s, genie_duration(&s) * (1. - 0.34));
    let bottom = f.points.iter().map(|p| p.y).fold(-1e9, f64::max);
    let formed = (1. - (PI * 0.34 / 0.445).cos()) / 2.;
    near(bottom, s.drawn.bottom() - rise * formed, 0.5);
}

#[test]
fn native_genie_grid_renders_window_and_thumbnail_endpoints() {
    use lawn_compositor::render::{
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext,
        renderer::{Color, Renderer},
        texture::PixelFormat,
    };
    use lawn_toolkit::base::geometry::{Rect, Size};
    use std::{cell::RefCell, rc::Rc};
    let size = Size::new(240, 200);
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, size).unwrap(),
    ));
    let mut renderer = EglRenderer::new(context);
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: Rect::from(size),
        native_target_size: size,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target));
    let source = renderer
        .uploader()
        .create(
            Size::new(2, 2),
            &[
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
            ],
            8,
            PixelFormat::Rgba8888,
        )
        .unwrap();
    let s = GenieSetup {
        frame: RectF::new(20., 20., 160., 100.),
        drawn: RectF::new(20., 20., 160., 100.),
        icon: RectF::new(100., 170., 40., 20.),
        screen: RectF::new(0., 0., 240., 200.),
        duration_ms: 400.,
        grid_resolution: 10.,
        ..Default::default()
    };
    let black = Color {
        r: 0.,
        g: 0.,
        b: 0.,
        a: 1.,
    };
    for (time, rect) in [(0., s.drawn), (400., s.icon)] {
        let frame = genie_frame(&s, time);
        let image = renderer.render_to_image(size, |r| {
            r.clear(black);
            r.draw_texture_grid(
                source.as_ref(),
                &frame.points,
                frame.columns,
                frame.rows,
                1.,
            );
        });
        let x = rect.x() as i32;
        let y = rect.y() as i32;
        let w = rect.width() as i32;
        let h = rect.height() as i32;
        assert_eq!(image.pixel(x + 2, y + 2), 0xffff0000);
        assert_eq!(image.pixel(x + w - 3, y + 2), 0xff00ff00);
        assert_eq!(image.pixel(x + 2, y + h - 3), 0xff0000ff);
        assert_eq!(image.pixel(x + w - 3, y + h - 3), 0xffffffff);
        assert_eq!(image.pixel(x - 1, y - 1), 0xff000000);
    }
}
