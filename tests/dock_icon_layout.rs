// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::main_loop::MainLoop,
    shell::{
        common::file_thread::wait_for_file_thread,
        dock::{
            dock_icon_layout::*,
            dock_layout_state::DockLayoutState,
            dock_magnification::{DockMagnifier, FRAME_INTERVAL_MS},
            dock_presentation::DockPresentation,
            dock_settings::{Direction, DockSettings},
            dock_window_layout::*,
        },
    },
};
use lawn_toolkit::base::geometry::{Rect, RectF};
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
use lawn_toolkit::ui::frame_client::FrameClients;
fn keys(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}
fn near(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-8, "{a} != {b}");
}
fn shown(icon: DockIconLayout, direction: Direction) -> RectF {
    icon.magnified_icon(direction)
        .translated(icon.slot.x(), icon.slot.y())
}
#[test]
fn source_dock_magnification_preserves_rest_and_gap_and_anchor() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    let s = f.settings(&main);
    let frames = FrameClients::default();
    let a = DockPresentation::new(&frames);
    let m = DockPresentation::new(&frames);
    a.set_keys(&keys(&["launchpad", "files", "terminal"]));
    let out = Some(output(1.));
    s.set_magnified_icon_size(96);
    let mut state = DockLayoutState::default();
    state.update_metrics(&s, out, &a, &m, 3, 3, 0, false, false);
    let window = window_rect(
        &s,
        out,
        window_thickness(&s, state.metrics, state.from_metrics),
    );
    state.surface_length = f64::from(window.width());
    state.update_layout_start(&a, &m);
    let entries = a.entries();
    let mut magnifier = DockMagnifier::default();
    magnifier.set_enabled(true);
    let idle = DockSlotLayout::new(&state, &s, window, &magnifier, 1.);
    assert_eq!(idle.panel, idle.drawn_panel);
    let icons: Vec<_> = entries.iter().map(|e| idle.application(&a, e)).collect();
    let focus = icons[1].rest_icon.center().x;
    assert_eq!(icons[1].magnification, 1.);
    assert_eq!(icons[1].raster_size, 0);
    assert_eq!(idle.dividers(&a).0.height(), 48.);
    assert_eq!(idle.dividers(&a).0.y(), 19.);
    magnifier.track(focus);
    let mut now = 1000.;
    while magnifier.is_moving() && now < 2000. {
        now += FRAME_INTERVAL_MS;
        magnifier.advance(now);
    }
    assert_eq!(magnifier.amount(), 1.);
    let layout = DockSlotLayout::new(&state, &s, window, &magnifier, 1.);
    let moving: Vec<_> = entries.iter().map(|e| layout.application(&a, e)).collect();
    let trash = layout.trash(&a, &m);
    assert_eq!(layout.panel, idle.panel);
    assert!(layout.drawn_panel.x() < layout.panel.x());
    assert!(layout.drawn_panel.right() > layout.panel.right());
    assert_eq!(layout.drawn_panel.y(), layout.panel.y());
    let middle = shown(moving[1], Direction::Bottom);
    let rest = shown(icons[1], Direction::Bottom);
    near(middle.width(), 96.);
    near(middle.center().x, focus);
    near(middle.bottom(), rest.bottom());
    assert!(moving[0].magnification > 1. && moving[0].magnification < moving[1].magnification);
    assert!(moving[2].magnification > trash.magnification);
    for i in 1..3 {
        near(
            shown(moving[i], Direction::Bottom).x()
                - shown(moving[i - 1], Direction::Bottom).right(),
            16.,
        );
        near(moving[i - 1].slot.right(), moving[i].slot.x());
        assert_eq!(moving[i].rest_icon, icons[i].rest_icon);
        assert_eq!(moving[i].slot.y(), icons[i].slot.y());
    }
    assert_eq!(moving[1].raster_size, 96);
}
#[test]
fn source_magnified_icon_anchors_each_screen_edge() {
    let rect = RectF::new(10., 20., 54., 54.);
    let bottom = magnified_icon_rect(rect, 2., Direction::Bottom);
    assert_eq!(bottom.bottom(), rect.bottom());
    assert_eq!(bottom.center().x, rect.center().x);
    let left = magnified_icon_rect(rect, 2., Direction::Left);
    assert_eq!(left.x(), rect.x());
    assert_eq!(left.center().y, rect.center().y);
    let right = magnified_icon_rect(rect, 2., Direction::Right);
    assert_eq!(right.right(), rect.right());
    assert_eq!(right.center().y, rect.center().y);
    assert_eq!(magnified_icon_rect(rect, 1., Direction::Bottom), rect);
}
