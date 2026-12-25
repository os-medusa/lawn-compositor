// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::main_loop::MainLoop,
    shell::{
        common::file_thread::wait_for_file_thread,
        dock::{
            dock_metrics::{DockMetrics, DrawnDockMetrics},
            dock_settings::{Direction, DockSettings, Style},
            dock_window_layout::*,
        },
    },
};
use lawn_toolkit::base::geometry::{Point, Rect};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "lawn-dock-layout-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn settings(&self, main: &MainLoop) -> std::rc::Rc<DockSettings> {
        let s = DockSettings::new(self.0.join("shell.conf")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !s.is_ready() {
            main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        s
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        wait_for_file_thread();
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn output(scale: f64) -> DockOutput {
    DockOutput {
        bounds: Rect::new(0, 0, 1440, 960),
        work_area: Rect::new(0, 30, 1440, 930),
        scale,
    }
}
#[test]
fn source_docked_window_flush_on_each_edge_and_floating_device_step() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    let s = f.settings(&main);
    let metrics = DockMetrics::default();
    let drawn = DrawnDockMetrics::of(metrics);
    let thick = window_thickness(&s, metrics, drawn);
    assert_eq!(thick, 89);
    assert_eq!(edge_gap(&s), 5);
    assert_eq!(
        window_rect(&s, Some(output(1.)), thick),
        Rect::new(5, 866, 1430, 94)
    );
    assert_eq!(
        window_rect(&s, Some(output(1.75)), thick),
        Rect::new(4, 864, 1432, 96)
    );
    s.set_style(Style::Docked);
    assert_eq!(edge_gap(&s), 0);
    assert_eq!(
        window_rect(&s, Some(output(1.)), thick),
        Rect::new(0, 871, 1440, 89)
    );
    s.set_direction(Direction::Left);
    assert_eq!(
        window_rect(&s, Some(output(1.)), thick),
        Rect::new(0, 30, 89, 930)
    );
    s.set_direction(Direction::Right);
    assert_eq!(
        window_rect(&s, Some(output(1.)), thick),
        Rect::new(1351, 30, 89, 930)
    );
    assert_eq!(window_rect(&s, None, thick), Rect::default());
}
#[test]
fn source_fit_keeps_end_room_and_independent_magnification() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    let s = f.settings(&main);
    let out = Some(output(1.75));
    let m = fitted_metrics(&s, out, 23, 23, 0, false);
    assert!(m.icon_size < 54);
    assert!(m.length(24) + m.section_extent() <= 1440 - 2 * m.end_room());
    let next = DockMetrics::for_icon_size(m.icon_size + 1);
    assert!(next.length(24) + next.section_extent() > 1440 - 2 * next.end_room());
    let before = rest_window_thickness(m, DrawnDockMetrics::of(m));
    for size in [64, 96, 128] {
        s.set_magnified_icon_size(size);
        assert_eq!(m, fitted_metrics(&s, out, 23, 23, 0, false));
        assert_eq!(before, rest_window_thickness(m, DrawnDockMetrics::of(m)));
        assert_eq!(magnified_reach(&s, m), size - m.icon_size);
    }
    let b = DockMetrics::default();
    let drawn = DrawnDockMetrics::of(b);
    assert_eq!(window_thickness(&s, b, drawn), 163);
    assert_eq!(
        window_rect(&s, out, window_thickness(&s, b, drawn)),
        Rect::new(0, 792, 1440, 168)
    );
    assert_eq!(window_icon_size(m, drawn), 54);
}
#[test]
fn source_rounded_input_and_thumbnail_alignment() {
    let rect = Rect::new(10, 20, 100, 86);
    let region = rounded_region(rect, 28.);
    assert_eq!(region.bounding_rect(), rect);
    assert!(!region.contains(Point::new(10, 20)));
    assert!(region.contains(Point::new(10, 63)));
    assert!(region.contains(Point::new(59, 20)));
    assert_eq!(rounded_region(rect, 0.).bounding_rect(), rect);
    let slot = Rect::new(4, 7, 21, 21);
    assert_eq!(
        fit_to_window(slot, Rect::new(0, 0, 20, 10)),
        Rect::new(4, 12, 21, 11)
    );
    assert_eq!(fit_to_window(slot, Rect::default()), slot);
    assert_eq!(place(14.25, 10., 2.), 14.5);
}
