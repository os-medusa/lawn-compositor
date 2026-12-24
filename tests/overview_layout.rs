// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use lawn_compositor::wm::overview::overview_layout::spread_layout;
use lawn_toolkit::base::geometry::{Rect, RectF, SizeF};
fn area() -> Rect {
    Rect::new(40, 120, 1840, 900)
}
const GAP: i32 = 32;
fn gap_between(a: RectF, b: RectF) -> f64 {
    (b.x() - a.right())
        .max(a.x() - b.right())
        .max((b.y() - a.bottom()).max(a.y() - b.bottom()))
}
fn expect_spread(windows: &[Rect], result: &[RectF], area: Rect, scale: f64) {
    assert_eq!(windows.len(), result.len());
    let pixel = 1. / scale;
    for (i, &r) in result.iter().enumerate() {
        let w = windows[i];
        assert!(r.x() >= f64::from(area.x()) - pixel);
        assert!(r.y() >= f64::from(area.y()) - pixel);
        assert!(r.right() <= f64::from(area.right()) + pixel);
        assert!(r.bottom() <= f64::from(area.bottom()) + pixel);
        assert!(r.width() <= f64::from(w.width()) + pixel);
        assert!(r.height() <= f64::from(w.height()) + pixel);
        let aspect = f64::from(w.height()) / f64::from(w.width());
        assert!((r.width() * aspect - r.height()).abs() <= pixel * (1. + aspect) + 1e-6);
        for edge in [r.x(), r.y(), r.right(), r.bottom()] {
            assert!((edge * scale - (edge * scale).round()).abs() < 1e-6);
        }
        for (j, &other) in result.iter().enumerate().skip(i + 1) {
            assert!(
                gap_between(r, other) >= f64::from(GAP) - 1e-6,
                "{i} {j}: {r:?} {other:?}"
            );
        }
    }
}
#[test]
fn source_no_windows_no_layout() {
    assert!(spread_layout(&[], area(), GAP, 1.).is_empty());
    assert!(spread_layout(&[Rect::new(0, 0, 10, 10)], Rect::default(), GAP, 1.).is_empty());
}
#[test]
fn source_windows_that_fit_keep_size_and_order() {
    let windows = [
        Rect::new(700, 250, 500, 400),
        Rect::new(100, 200, 400, 300),
        Rect::new(300, 700, 300, 200),
    ];
    let r = spread_layout(&windows, area(), GAP, 1.);
    expect_spread(&windows, &r, area(), 1.);
    for (w, r) in windows.iter().zip(&r) {
        assert_eq!(r.size(), SizeF::from(w.size()));
    }
    assert!(r[1].right() < r[0].x());
}
#[test]
fn source_windows_on_one_vertical_line_use_width() {
    let windows = [
        Rect::new(560, 180, 800, 500),
        Rect::new(610, 240, 700, 560),
        Rect::new(0, 40, 1920, 1000),
        Rect::new(460, 190, 1000, 700),
    ];
    let r = spread_layout(&windows, area(), GAP, 1.);
    expect_spread(&windows, &r, area(), 1.);
    let extent = r.iter().copied().fold(RectF::default(), RectF::united);
    assert!(extent.width() > f64::from(area().width()) * 0.8);
    assert!(r.iter().enumerate().any(|(i, a)| {
        r.iter()
            .skip(i + 1)
            .any(|b| a.y() < b.bottom() && b.y() < a.bottom())
    }));
}
#[test]
fn source_higher_windows_take_higher_rows() {
    let windows = [
        Rect::new(0, 600, 1600, 900),
        Rect::new(200, 0, 1600, 900),
        Rect::new(100, 300, 1600, 900),
    ];
    let r = spread_layout(&windows, area(), GAP, 1.);
    expect_spread(&windows, &r, area(), 1.);
    assert!(r[1].y() <= r[0].y());
}
#[test]
fn source_maximized_windows_on_one_centre_fan_out() {
    let windows = [Rect::new(0, 40, 1920, 1000); 4];
    let r = spread_layout(&windows, area(), GAP, 1.);
    expect_spread(&windows, &r, area(), 1.);
    assert!(r.iter().all(|a| a.width() > 200.));
}
#[test]
fn source_small_window_grows_into_room_left_by_large_windows() {
    let mut windows = vec![Rect::new(0, 40, 1920, 1000); 4];
    windows.push(Rect::new(1400, 700, 480, 320));
    let r = spread_layout(&windows, area(), GAP, 1.);
    expect_spread(&windows, &r, area(), 1.);
    let large = r
        .iter()
        .zip(&windows)
        .take(4)
        .map(|(r, w)| r.width() / f64::from(w.width()))
        .fold(0., f64::max);
    assert!(r[4].width() / f64::from(windows[4].width()) > large + 0.1);
    let extent = r.iter().copied().fold(RectF::default(), RectF::united);
    let c = RectF::from(area()).center();
    assert!((c.x - extent.center().x).abs() <= 1.);
    assert!((c.y - extent.center().y).abs() <= 1.);
}
#[test]
fn source_layout_is_deterministic_and_invalid_scale_defaults_to_one() {
    let windows = [
        Rect::new(0, 0, 900, 700),
        Rect::new(100, 60, 900, 700),
        Rect::new(200, 120, 900, 700),
    ];
    assert_eq!(
        spread_layout(&windows, area(), GAP, 1.5),
        spread_layout(&windows, area(), GAP, 1.5)
    );
    assert_eq!(
        spread_layout(&windows, area(), GAP, 0.),
        spread_layout(&windows, area(), GAP, 1.)
    );
}
fn integers(s: &str) -> [i32; 4] {
    s.split(',')
        .map(|v| v.parse().unwrap())
        .collect::<Vec<_>>()
        .try_into()
        .unwrap()
}
#[test]
fn original_cpp_oracle_matches_all_three_hundred_layouts_in_device_pixels() {
    // Original tests/overview_layout_test.cpp random seed/distributions compiled
    // with its source implementation and original Toolkit geometry. Each line:
    // scale, count, logical input rectangles, snapped output device rectangles.
    let data = include_str!("fixtures/overview_layout_cpp.tsv");
    let mut count = 0;
    for (round, line) in data.lines().enumerate() {
        let columns: Vec<_> = line.split('\t').collect();
        let scale: f64 = columns[0].parse().unwrap();
        let n: usize = columns[1].parse().unwrap();
        assert_eq!(columns.len(), 2 + 2 * n);
        let windows: Vec<_> = columns[2..2 + n]
            .iter()
            .map(|s| {
                let [x, y, w, h] = integers(s);
                Rect::new(x, y, w, h)
            })
            .collect();
        let result = spread_layout(&windows, area(), GAP, scale);
        expect_spread(&windows, &result, area(), scale);
        for (i, (r, expected)) in result.iter().zip(&columns[2 + n..]).enumerate() {
            let actual = [r.x(), r.y(), r.width(), r.height()].map(|n| (n * scale).round() as i32);
            assert_eq!(
                actual,
                integers(expected),
                "round {round} window {i}, scale {scale}"
            );
            count += 1;
        }
    }
    assert_eq!(data.lines().count(), 300);
    assert!(count > 2000);
}
