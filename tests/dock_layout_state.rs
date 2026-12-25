// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::main_loop::MainLoop,
    shell::{
        common::file_thread::wait_for_file_thread,
        dock::{
            dock_layout_state::DockLayoutState,
            dock_presentation::DockPresentation,
            dock_settings::{DockSettings, Style},
            dock_window_layout::*,
        },
    },
};
use lawn_toolkit::base::geometry::Rect;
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
#[test]
fn source_centered_rest_panel_with_original_pitches_and_separator() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    let s = f.settings(&main);
    let frames = FrameClients::default();
    let a = DockPresentation::new(&frames);
    let m = DockPresentation::new(&frames);
    a.set_keys(&keys(&["launchpad", "files", "terminal"]));
    let mut state = DockLayoutState::default();
    let out = Some(output(1.));
    state.update_metrics(&s, out, &a, &m, 3, 3, 0, false, false);
    let window = window_rect(
        &s,
        out,
        window_thickness(&s, state.metrics, state.from_metrics),
    );
    state.surface_length = f64::from(window.width());
    state.update_layout_start(&a, &m);
    assert_eq!(state.length, 320.);
    assert_eq!(state.resting_length, 320.);
    assert_eq!(state.minimized_start, 234.);
    assert_eq!(state.resting_panel(&s, window), Rect::new(555, 3, 320, 86));
    assert_eq!(state.along(0., 0., 1.), 0.);
    s.set_style(Style::Docked);
    let window = window_rect(
        &s,
        out,
        window_thickness(&s, state.metrics, state.from_metrics),
    );
    state.surface_length = f64::from(window.width());
    state.update_layout_start(&a, &m);
    assert_eq!(state.resting_panel(&s, window), Rect::new(560, 3, 320, 86));
}
#[test]
fn source_metric_interpolation_and_center_stability_on_real_frames() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    let s = f.settings(&main);
    let frames = FrameClients::default();
    let a = DockPresentation::new(&frames);
    let m = DockPresentation::new(&frames);
    a.set_keys(&keys(&["launchpad", "files", "terminal"]));
    let out = Some(output(1.75));
    let mut state = DockLayoutState::default();
    state.surface_length = 1432.;
    state.update_metrics(&s, out, &a, &m, 3, 3, 0, false, false);
    state.update_layout_start(&a, &m);
    let original = state.drawn;
    a.set_animations_enabled(true);
    m.set_animations_enabled(true);
    s.set_icon_size(72);
    state.update_metrics(&s, out, &a, &m, 3, 3, 0, false, true);
    state.update_layout_start(&a, &m);
    assert_eq!(state.drawn, original);
    frames.tick(1_000_000_000);
    frames.tick(1_090_000_000);
    state.update_layout_start(&a, &m);
    assert!(state.drawn.icon_size > 54. && state.drawn.icon_size < 72.);
    frames.tick(2_000_000_000);
    state.update_layout_start(&a, &m);
    assert_eq!(state.drawn.icon_size, 72.);
    assert_eq!(
        state.start,
        ((state.surface_length - state.length) / 2.).floor()
    );
    let stable = state.resting_panel(
        &s,
        window_rect(
            &s,
            out,
            window_thickness(&s, state.metrics, state.from_metrics),
        ),
    );
    state.update_layout_start(&a, &m);
    assert_eq!(
        stable,
        state.resting_panel(
            &s,
            window_rect(
                &s,
                out,
                window_thickness(&s, state.metrics, state.from_metrics)
            )
        )
    );
}
