// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::shell::dock::{
    dock_magnification::{DockMagnification, DockMagnifier, FRAME_INTERVAL_MS},
    dock_metrics::{DockMetrics, DrawnDockMetrics},
};
const SLOT: f64 = 70.;
const PEAK: f64 = 96. / 54.;
const FRAME: f64 = FRAME_INTERVAL_MS;
fn edges(start: f64, count: usize) -> Vec<f64> {
    (0..=count).map(|i| start + i as f64 * SLOT).collect()
}
fn settle(m: &mut DockMagnifier, now: &mut f64) -> f64 {
    let start = *now;
    while m.is_moving() && *now - start < 1000. {
        *now += FRAME;
        m.advance(*now);
    }
    *now - start
}
fn close(x: f64, y: f64, tolerance: f64) {
    assert!((x - y).abs() <= tolerance, "{x} != {y}");
}
#[test]
fn source_no_amount_is_exact_rest_layout() {
    let none = DockMagnification::new(331.7, 0., PEAK, SLOT);
    assert!(none.is_identity());
    assert!(DockMagnification::default().is_identity());
    for position in [-1e6, 0., 0.1, 17.25, 331.7, 1234.5678] {
        assert_eq!(none.map(position), position);
    }
    assert!(DockMagnification::new(331.7, 1., 1., SLOT).is_identity());
}
#[test]
fn source_pointer_peak_stays_under_pointer() {
    for amount in [0.25, 0.5, 1.] {
        let focus = 500.3;
        let field = DockMagnification::new(focus, amount, PEAK, SLOT);
        close(field.map(focus), focus, 1e-12);
        let length = field.map(focus + SLOT / 2.) - field.map(focus - SLOT / 2.);
        close(length / SLOT, 1. + amount * (PEAK - 1.), 1e-12);
    }
}
#[test]
fn source_neighbours_fall_off_over_three_and_half_slots() {
    let focus = 1000.;
    let field = DockMagnification::new(focus, 1., PEAK, SLOT);
    let mut previous = PEAK;
    for slot in 1..8 {
        let from = focus + (f64::from(slot) - 0.5) * SLOT;
        let scale = (field.map(from + SLOT) - field.map(from)) / SLOT;
        if slot < 4 {
            assert!(scale < previous && scale > 1.);
        } else {
            close(scale, 1., 1e-12);
        }
        let mirrored = (field.map(2. * focus - from) - field.map(2. * focus - from - SLOT)) / SLOT;
        close(scale, mirrored, 1e-12);
        previous = scale;
    }
}
#[test]
fn source_order_and_constant_expansion() {
    let row = edges(100., 20);
    let length = *row.last().unwrap() - row[0];
    let radius = DockMagnification::RADIUS_SLOTS * SLOT;
    let mut focus = row[0];
    while focus <= *row.last().unwrap() {
        let field = DockMagnification::new(focus, 1., PEAK, SLOT);
        for pair in row.windows(2) {
            assert!(field.map(pair[1]) > field.map(pair[0]));
        }
        let grown = field.map(*row.last().unwrap()) - field.map(row[0]) - length;
        if focus - row[0] >= radius && *row.last().unwrap() - focus >= radius {
            close(grown, field.expansion(), 1e-9);
        } else {
            assert!(grown <= field.expansion() + 1e-9);
        }
        assert!(field.map(row[0]) <= row[0]);
        assert!(field.map(*row.last().unwrap()) >= *row.last().unwrap());
        focus += 3.7;
    }
}
#[test]
fn source_small_pointer_steps_do_not_jump() {
    let row = edges(100., 8);
    let step = 0.05;
    let height = DockMagnification::new(0., 1., PEAK, SLOT).expansion()
        / (DockMagnification::RADIUS_SLOTS * SLOT);
    let mut focus = 0.;
    while focus < 800. {
        let before = DockMagnification::new(focus, 1., PEAK, SLOT);
        let after = DockMagnification::new(focus + step, 1., PEAK, SLOT);
        for edge in &row {
            assert!((after.map(*edge) - before.map(*edge)).abs() <= height * step + 1e-9);
        }
        focus += step;
    }
    let mut amount = 0.;
    while amount < 1. {
        let before = DockMagnification::new(400., amount, PEAK, SLOT);
        let after = DockMagnification::new(400., amount + 0.01, PEAK, SLOT);
        for edge in &row {
            assert!(
                (after.map(*edge) - before.map(*edge)).abs() <= height * 0.01 * SLOT * 3.5 + 1e-9
            );
        }
        amount += 0.01;
    }
}
#[test]
fn source_fades_in_and_out_to_exact_ends() {
    let mut m = DockMagnifier::default();
    assert!(!m.track(100.));
    m.set_enabled(true);
    assert!(m.track(100.));
    assert_eq!(m.focus(), 100.);
    assert!(!m.track(100.));
    let mut now = 1000.;
    let mut previous = 0.;
    let mut reached = -1.;
    let mut frames = 0;
    while m.is_moving() {
        now += FRAME;
        m.advance(now);
        frames += 1;
        assert!(m.amount() > previous && m.amount() <= 1.);
        if reached < 0. && m.amount() == 1. {
            reached = now - 1000.;
        }
        previous = m.amount();
        if frames == 1 {
            assert!(m.amount() < 0.05);
        }
    }
    assert_eq!(m.amount(), 1.);
    assert!(
        reached <= DockMagnifier::AMOUNT_RAMP_MS + FRAME
            && reached >= DockMagnifier::AMOUNT_RAMP_MS
    );
    assert!(m.track(180.5));
    assert_eq!(m.focus(), 180.5);
    assert!(!m.is_moving());
    assert!(m.leave());
    assert!(settle(&mut m, &mut now) <= DockMagnifier::AMOUNT_RAMP_MS + FRAME);
    assert_eq!(m.amount(), 0.);
    assert_eq!(m.focus(), 180.5);
    m.set_enabled(false);
    assert!(!m.track(100.));
    assert_eq!(m.amount(), 0.);
}
#[test]
fn source_turning_back_mid_fade_continues_from_current() {
    let mut m = DockMagnifier::default();
    m.set_enabled(true);
    m.track(100.);
    let mut now = 1000.;
    for _ in 0..4 {
        now += FRAME;
        m.advance(now);
    }
    let rising = m.amount();
    assert!(rising > 0.2 && rising < 0.8);
    m.leave();
    let steepest = 1.5 * FRAME / DockMagnifier::AMOUNT_RAMP_MS;
    let mut previous = rising;
    while m.is_moving() {
        now += FRAME;
        m.advance(now);
        assert!(m.amount() < previous);
        assert!(previous - m.amount() <= steepest + 1e-12);
        previous = m.amount();
    }
    assert_eq!(m.amount(), 0.);
}
#[test]
fn source_pointer_elsewhere_glides_focus() {
    let mut m = DockMagnifier::default();
    m.set_enabled(true);
    m.track(100.);
    let mut now = 1000.;
    settle(&mut m, &mut now);
    m.leave();
    now += FRAME;
    m.advance(now);
    assert!(m.amount() > 0.);
    assert!(m.track(300.));
    assert_eq!(m.focus(), 100.);
    let mut previous = 100.;
    let mut reached = -1.;
    let start = now;
    while m.is_moving() {
        now += FRAME;
        m.advance(now);
        assert!(m.focus() >= previous && m.focus() <= 300.);
        if reached < 0. && m.focus() >= 298. {
            reached = now - start;
        }
        previous = m.focus();
    }
    assert_eq!(m.focus(), 300.);
    assert_eq!(m.amount(), 1.);
    assert!(reached <= DockMagnifier::FOCUS_SETTLE_MS + FRAME);
    m.track(320.);
    assert_eq!(m.focus(), 320.);
    m.leave();
    settle(&mut m, &mut now);
    m.track(40.);
    assert_eq!(m.focus(), 40.);
}
#[test]
fn source_hold_freezes_focus_until_release() {
    let mut m = DockMagnifier::default();
    m.set_enabled(true);
    m.track(100.);
    let mut now = 1000.;
    now += FRAME;
    m.advance(now);
    m.set_held(true);
    assert!(!m.track(400.));
    assert!(!m.leave());
    settle(&mut m, &mut now);
    assert_eq!(m.amount(), 1.);
    assert_eq!(m.focus(), 100.);
    for _ in 0..30 {
        now += FRAME;
        m.advance(now);
    }
    assert_eq!(m.amount(), 1.);
    assert_eq!(m.focus(), 100.);
    m.set_held(false);
    assert!(m.track(160.));
    assert_eq!(m.focus(), 100.);
    settle(&mut m, &mut now);
    assert_eq!(m.focus(), 160.);
    assert_eq!(m.amount(), 1.);
    m.set_held(true);
    m.set_held(false);
    m.leave();
    assert!(m.is_moving());
    settle(&mut m, &mut now);
    assert_eq!(m.amount(), 0.);
    assert_eq!(m.focus(), 160.);
}
#[test]
fn source_suppression_fades_until_release() {
    let mut m = DockMagnifier::default();
    m.set_enabled(true);
    m.track(100.);
    let mut now = 1000.;
    settle(&mut m, &mut now);
    m.set_suppressed(true);
    assert!(!m.is_tracking());
    assert!(!m.track(200.));
    settle(&mut m, &mut now);
    assert_eq!(m.amount(), 0.);
    assert_eq!(m.focus(), 100.);
    m.set_suppressed(false);
    assert!(m.track(200.));
    assert_eq!(m.focus(), 200.);
    settle(&mut m, &mut now);
    assert_eq!(m.amount(), 1.);
}
#[test]
fn source_first_frame_after_rest_is_one_interval() {
    let mut a = DockMagnifier::default();
    let mut b = DockMagnifier::default();
    for m in [&mut a, &mut b] {
        m.set_enabled(true);
        m.track(100.);
    }
    a.advance(5000.);
    b.stop();
    b.advance(123456.);
    assert_eq!(a.amount(), b.amount());
    assert!(a.amount() > 0.);
}
#[test]
fn source_late_frame_moves_at_most_one_interval() {
    let mut even = DockMagnifier::default();
    let mut late = DockMagnifier::default();
    let mut fast = DockMagnifier::default();
    for m in [&mut even, &mut late, &mut fast] {
        m.set_enabled(true);
        m.track(100.);
        m.advance(1000.);
    }
    even.advance(1000. + FRAME);
    late.advance(1000. + 1.7 * FRAME);
    close(even.amount(), late.amount(), 1e-12);
    fast.advance(1000. + FRAME / 2.);
    assert!(fast.amount() < even.amount() && fast.amount() > 0.);
}
#[test]
fn source_metrics_scale_round_and_blend() {
    let base = DockMetrics::default();
    assert_eq!(DockMetrics::for_icon_size(54), base);
    assert_eq!(base.pitch(), 70);
    assert_eq!(base.thickness(), 86);
    assert_eq!(base.section_extent(), 24);
    assert_eq!(base.dot_area_size(), 16);
    assert_eq!(base.bounce_height(), 19);
    assert_eq!(base.bounce_room(), 3);
    assert_eq!(base.end_room(), 56);
    assert_eq!(base.length(0), 32);
    assert_eq!(base.length(3), 226);
    let half = DockMetrics::for_icon_size(27);
    assert_eq!(half.icon_gap, 8);
    assert_eq!(half.thickness(), 43);
    let minimum = DockMetrics::for_icon_size(0);
    assert_eq!(minimum.icon_size, 1);
    assert_eq!(minimum.icon_gap, 1);
    let from = DrawnDockMetrics::of(base);
    let to = DrawnDockMetrics::of(half);
    assert_eq!(DrawnDockMetrics::default(), from);
    let mid = DrawnDockMetrics::blend(from, to, 0.5);
    assert_eq!(mid.icon_size, 40.5);
    assert_eq!(mid.separator_extent, 18.);
    assert_eq!(mid.thickness, 64.5);
    assert_eq!(DrawnDockMetrics::blend(from, to, 0.), from);
    assert_eq!(DrawnDockMetrics::blend(from, to, 1.), to);
}
