// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::scene::{
    animation_types::MinimizeEffect, finger_track::FingerTrack, motion::*,
    snap_preview_node::SnapPreviewNode,
};
use lawn_toolkit::base::geometry::RectF;
use std::f64::consts::PI;
fn spring(response: f64, damping_ratio: f64) -> Spring {
    Spring::new(SpringParameters {
        response,
        damping_ratio,
    })
}
fn near(a: f64, b: f64, tolerance: f64) {
    assert!((a - b).abs() <= tolerance, "{a} != {b}, tol {tolerance}");
}
fn numeric_velocity(s: &Spring, t: f64) -> f64 {
    (s.value(t + 0.01) - s.value(t - 0.01)) / 0.00002
}
#[test]
fn source_critically_damped_spring_arrives_without_overshoot() {
    let mut s = spring(0.4, 1.);
    s.reset(1000., 0., 100., 0.);
    let mut previous = s.value(1000.);
    assert_eq!(previous, 0.);
    for t in 1000..=2000 {
        let value = s.value(t as f64);
        assert!(value >= previous - 1e-9 && value <= 100. + 1e-9);
        previous = value;
    }
    assert!(s.value(1400.) > 98.5 && s.value(1400.) < 99.5);
    near(s.value(10000.), 100., 1e-9);
}
#[test]
fn source_starts_from_rest_and_before_start() {
    let mut s = spring(0.3, 1.);
    s.reset(500., 10., 50., 0.);
    assert_eq!(s.value(400.), 10.);
    assert_eq!(s.velocity(500.), 0.);
    assert!(s.value(516.) > 10.);
}
#[test]
fn source_closed_form_velocity_matches_path() {
    for z in [0.3, 0.7, 1., 1.4, 3.] {
        let mut s = spring(0.35, z);
        s.reset(0., -40., 60., 900.);
        for t in (5..800).step_by(37) {
            near(s.velocity(t as f64), numeric_velocity(&s, t as f64), 1e-3);
        }
    }
}
#[test]
fn source_sampling_does_not_change_trajectory_and_retarget_keeps_velocity() {
    let mut s = spring(0.35, 0.8);
    s.reset(0., 0., 1., 0.);
    let once = s.value(333.33);
    for t in 0..25 {
        s.value(t as f64 * 13.333);
    }
    assert_eq!(s.value(333.33), once);
    let mut s = spring(0.4, 1.);
    s.reset(0., 0., 800., 0.);
    let value = s.value(120.);
    let velocity = s.velocity(120.);
    assert!(velocity > 0.);
    s.retarget(120., -100.);
    near(s.value(120.), value, 1e-9);
    near(s.velocity(120.), velocity, 1e-9);
    assert!(s.value(130.) > value);
    near(s.value(5000.), -100., 1e-6);
}
#[test]
fn source_underdamped_overshoot_and_zero_response() {
    let z = 0.5;
    let mut s = spring(0.4, z);
    s.reset(0., 0., 1., 0.);
    let mut peak = 0f64;
    for i in 0..8000 {
        peak = peak.max(s.value(i as f64 * 0.25));
    }
    near(peak - 1., (-PI * z / (1. - z * z).sqrt()).exp(), 1e-4);
    let mut s = spring(0., 1.);
    s.reset(0., 3., 9., 100.);
    assert_eq!(s.value(0.), 9.);
    assert_eq!(s.velocity(0.), 0.);
}
#[test]
fn source_tween_lands_on_time_without_overshoot() {
    let t = Tween::new(100., 2., 6., 300., 0., ACCEL_20_DECEL_100);
    assert_eq!(t.value(100.), 2.);
    near(t.velocity(100.), 0., 1e-6);
    let mut last = 2.;
    for i in (100..400).step_by(5) {
        let value = t.value(i as f64);
        assert!(value >= last && value <= 6.);
        last = value;
    }
    assert!(!t.is_finished(399.));
    assert!(t.is_finished(400.));
    assert_eq!(t.value(400.), 6.);
}
#[test]
fn source_tween_leaves_at_start_velocity() {
    let t = Tween::new(0., 2., 6., 300., 10., ACCEL_20_DECEL_100);
    near(t.velocity(0.), 10., 1e-6);
    for time in [20., 150., 280.] {
        let numeric = (t.value(time + 0.01) - t.value(time - 0.01)) / 0.02 * 1000.;
        near(numeric, t.velocity(time), 1e-3 * numeric.abs().max(1.));
    }
    assert!(t.is_finished(300.));
}
#[test]
fn source_quick_start_and_fast_shortening() {
    let t = Tween::new(0., 0., 1., 400., 0., QUICK_START);
    near(t.velocity(0.), 0., 1e-6);
    assert!(t.value(60.) > 0.1 && t.value(200.) > 0.7);
    let fastest = (0..400).map(|i| t.velocity(i as f64)).fold(0f64, f64::max);
    assert!(fastest < 1.9 * 2.5 && t.velocity(380.) < t.velocity(200.) && t.is_finished(400.));
    let moving = Tween::new(0., 0., 1., 400., 4., QUICK_START);
    near(moving.velocity(0.), 4., 1e-6);
    for time in [20., 200., 380.] {
        let numeric = (moving.value(time + 0.01) - moving.value(time - 0.01)) / 0.02 * 1000.;
        near(numeric, moving.velocity(time), 1e-3 * numeric.abs().max(1.));
    }
    assert!(moving.velocity(380.) < moving.velocity(200.) && moving.velocity(380.) < 0.5);
    let slow = Tween::new(0., 0., 1., 400., 1., QUICK_START);
    assert!(
        (0..400)
            .map(|i| slow.velocity(i as f64))
            .fold(0f64, f64::max)
            < 2. * 2.5
    );
    let fast = Tween::new(0., 0., 4., 300., 200., ACCEL_20_DECEL_100);
    near(fast.velocity(0.), 200., 1e-6);
    assert!(fast.is_finished(100.));
    assert!(fast.value(50.) <= 4.);
    let backward = Tween::new(0., 0., 4., 300., -20., ACCEL_20_DECEL_100);
    near(backward.velocity(0.), 0., 1e-6);
    assert!(!backward.is_finished(299.));
}
#[test]
fn finger_track_interpolates_bounded_prediction_and_stopped_release() {
    let mut f = FingerTrack::default();
    assert!(f.is_empty());
    f.add(0., 0.);
    f.add(10., 10.);
    f.add(20., 20.);
    assert_eq!(f.position(-10.), 0.);
    assert_eq!(f.position(5.), 5.);
    assert_eq!(f.position(100.), 25.);
    assert_eq!(f.prediction_end(), 25.);
    assert_eq!(f.recent_velocity(), Some(1000.));
    near(f.release_velocity(40.), 1000., 1e-9);
    assert_eq!(f.release_velocity(101.), 0.);
    assert!(f.is_catching_up(32.));
    assert!(!f.is_catching_up(33.));
    f.shift(7.);
    assert_eq!(f.position(10.), 17.);
    near(f.release_velocity(40.), 1000., 1e-9);
    f.add(90., 30.);
    assert_eq!(f.release_velocity(90.), 0.);
    f.add(80., 40.);
    assert_eq!(f.position(90.), 40.);
    assert_eq!(f.prediction_end(), 90.);
    f.clear();
    assert!(f.is_empty());
    assert_eq!(f.recent_velocity(), None);
}
#[test]
fn original_snap_preview_entrance_and_minimize_effect() {
    let target = RectF::new(8., 8., 484., 784.);
    let start = SnapPreviewNode::entrance_bounds(target, 0.);
    assert_eq!(target.center(), start.center());
    near(start.width(), target.width() * 0.75, 1e-9);
    near(start.height(), target.height() * 0.75, 1e-9);
    assert_eq!(SnapPreviewNode::entrance_opacity(0.), 0.);
    let mid = SnapPreviewNode::entrance_bounds(target, 75.);
    assert!(mid.width() > start.width() && mid.width() < target.width());
    assert_eq!(SnapPreviewNode::entrance_opacity(75.), 1.);
    assert_eq!(SnapPreviewNode::entrance_bounds(target, 150.), target);
    assert_eq!(MinimizeEffect::from_int(1), MinimizeEffect::Genie);
    assert_eq!(MinimizeEffect::from_int(-1), MinimizeEffect::Scale);
}

#[test]
fn native_snap_preview_capture_does_not_start_entrance() {
    use glow::HasContext;
    use lawn_compositor::{
        render::{
            egl_context::EglContext,
            egl_render_target::EglRenderTarget,
            egl_renderer::EglRenderer,
            output_render_context::OutputRenderContext,
            renderer::{Color, Renderer},
        },
        scene::node::Node,
    };
    use lawn_toolkit::base::geometry::{PointF, Rect, Size};
    use std::{cell::RefCell, rc::Rc};
    #[allow(unsafe_code)]
    fn sample(renderer: &EglRenderer, x: i32, y: i32) -> [u8; 4] {
        let gl = renderer.context().gl().unwrap();
        let mut p = [0; 4];
        unsafe {
            gl.read_pixels(
                x,
                199 - y,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut p)),
            );
            assert_eq!(gl.get_error(), glow::NO_ERROR);
        }
        p
    }
    let context = EglContext::create_surfaceless(8).unwrap();
    let size = Size::new(200, 200);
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
    let root = Node::new("root");
    root.set_geometry(Rect::from(size));
    let preview = SnapPreviewNode::create(None);
    SnapPreviewNode::show(&preview, Rect::new(20, 20, 160, 160));
    let preview = root.add_child(preview).unwrap();
    assert_eq!(
        preview.with(|n| n.geometry()).unwrap(),
        Rect::new(28, 28, 144, 144)
    );
    assert!(
        !preview
            .with(|n| n.accepts_input(PointF::new(100., 100.)))
            .unwrap()
    );
    let black = Color {
        r: 0.,
        g: 0.,
        b: 0.,
        a: 1.,
    };
    renderer.state_mut().frame_time = 100.;
    renderer.clear(black);
    let pending_revision = preview.with(|n| n.revision()).unwrap();
    let captured = renderer.capture_frame(|r| {
        r.clear(black);
        root.render(r);
    });
    assert_eq!(captured.pixel(100, 100), 0xff000000);
    assert_eq!(preview.with(|n| n.revision()), Some(pending_revision));
    renderer.state_mut().frame_time = 200.;
    renderer.clear(black);
    root.render(&mut renderer);
    assert_eq!(sample(&renderer, 100, 100), [0, 0, 0, 255]);
    renderer.state_mut().frame_time = 250.;
    root.render(&mut renderer);
    let rgba = sample(&renderer, 100, 100);
    assert!(rgba[2] >= 62 && rgba[2] <= 65);
    assert!(rgba[0] >= 12 && rgba[0] <= 14);
    assert_eq!(sample(&renderer, 10, 10), [0, 0, 0, 255]);
    assert!(renderer.state().rounded_clips().is_empty());

    // First evaluate the terminal slot on the fast output, then ask for
    // an earlier slot on the slow output. A terminal sample is not a
    // lifecycle event that permits discarding the old property interval.
    let set_output = |renderer: &mut EglRenderer, id: &str| {
        renderer.set_output_context(OutputRenderContext {
            output_id: id.to_owned(),
            logical_viewport: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        });
    };
    set_output(&mut renderer, "fast");
    renderer.state_mut().frame_time = 350.;
    renderer.clear(black);
    root.render(&mut renderer);
    let terminal = sample(&renderer, 100, 100);
    assert_eq!(terminal, rgba);
    let terminal_revision = preview.with(|n| n.revision()).unwrap();
    set_output(&mut renderer, "slow");
    renderer.state_mut().frame_time = 225.;
    let captured = renderer.capture_frame(|r| {
        r.clear(black);
        root.render(r);
    });
    assert_eq!(preview.with(|n| n.revision()), Some(terminal_revision));
    renderer.clear(black);
    root.render(&mut renderer);
    let mid = sample(&renderer, 100, 100);
    assert!((i32::from(mid[2]) * 2 - i32::from(terminal[2])).abs() <= 2);
    // Capturing the old slot did not mutate the track or cause damage.
    let argb =
        0xff000000 | (u32::from(mid[0]) << 16) | (u32::from(mid[1]) << 8) | u32::from(mid[2]);
    assert_eq!(captured.pixel(100, 100), argb);

    // Showing the same target must not restart a completed entrance.
    preview.with(|n| SnapPreviewNode::show(n, Rect::new(20, 20, 160, 160)));
    set_output(&mut renderer, "fast");
    renderer.state_mut().frame_time = 400.;
    renderer.clear(black);
    root.render(&mut renderer);
    assert_eq!(sample(&renderer, 100, 100), terminal);

    // A new target has a distinct entrance: offscreen capture cannot start
    // it, and the first eligible on-output sample is again transparent.
    preview.with(|n| SnapPreviewNode::show(n, Rect::new(30, 30, 140, 140)));
    let retarget_revision = preview.with(|n| n.revision()).unwrap();
    renderer.state_mut().frame_time = 410.;
    let captured = renderer.capture_frame(|r| {
        r.clear(black);
        root.render(r);
    });
    assert_eq!(captured.pixel(100, 100), 0xff000000);
    assert_eq!(preview.with(|n| n.revision()), Some(retarget_revision));
    renderer.state_mut().frame_time = 450.;
    renderer.clear(black);
    root.render(&mut renderer);
    assert_eq!(sample(&renderer, 100, 100), [0, 0, 0, 255]);
    renderer.state_mut().frame_time = 500.;
    renderer.clear(black);
    root.render(&mut renderer);
    assert_eq!(sample(&renderer, 100, 100), terminal);
}
