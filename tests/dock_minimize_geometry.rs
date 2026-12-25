// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::main_loop::MainLoop,
    shell::{
        common::file_thread::wait_for_file_thread,
        dock::{
            dock_layout_state::DockLayoutState,
            dock_magnification::DockMagnification,
            dock_minimize_geometry::*,
            dock_presentation::DockPresentation,
            dock_settings::{Direction, DockSettings},
            dock_window_layout::*,
        },
    },
};
use lawn_toolkit::base::geometry::{Point, Rect, RectF, Size};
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
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    input::seat::Seat,
    scene::scene::Scene,
    wm::window_manager::{WindowInit, WindowManager},
};
#[test]
fn source_next_minimized_slot_matches_settled_panel_after_insertion() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    let s = f.settings(&main);
    let frames = FrameClients::default();
    let a = DockPresentation::new(&frames);
    let m = DockPresentation::new(&frames);
    a.set_keys(&keys(&["launchpad", "files"]));
    let mut state = DockLayoutState::default();
    let out = Some(output(1.));
    state.update_metrics(&s, out, &a, &m, 2, 2, 0, false, false);
    let window = window_rect(
        &s,
        out,
        window_thickness(&s, state.metrics, state.from_metrics),
    );
    state.surface_length = f64::from(window.width());
    state.update_layout_start(&a, &m);
    let next = minimized_slot(&s, &state, window, &a, 0, 1);
    m.set_keys(&keys(&["42"]));
    state.update_metrics(&s, out, &a, &m, 2, 2, 1, false, false);
    state.update_layout_start(&a, &m);
    assert_eq!(next, minimized_slot(&s, &state, window, &a, 0, 1));
    assert_eq!(
        next,
        application_slot(
            &s,
            &state,
            window,
            a.target_length() + a.target_trailing_extent()
        )
    );
    assert_eq!(next.width(), 54);
    assert_eq!(next.height(), 54);
}
#[test]
fn source_closing_thumbnail_narrows_along_dock_while_magnification_anchors_edge() {
    let r = Rect::new(600, 30, 54, 54);
    let geometry = Rect::new(100, 100, 400, 200);
    let field = DockMagnification::new(627., 1., (96. + 16.) / 70., 70.);
    let mapped = magnified_slot(Direction::Bottom, field, 16., r);
    assert_eq!(mapped.width(), 96);
    assert_eq!(mapped.height(), 96);
    assert_eq!(mapped.bottom(), r.bottom());
    let rest = RectF::new(600., 30., 54., 54.);
    let wide = closing_slot(Direction::Bottom, field, 16., rest, geometry, 1.);
    let half = closing_slot(Direction::Bottom, field, 16., rest, geometry, 0.5);
    assert_eq!(half.width(), 48);
    assert_eq!(half.height(), wide.height());
    assert_eq!(half.y(), wide.y());
    assert_eq!(half.center().x, wide.center().x);
    let narrow = closing_slot(
        Direction::Bottom,
        DockMagnification::default(),
        16.,
        rest,
        geometry,
        0.5,
    );
    assert_eq!(narrow.width(), 27);
    assert!(narrow.width() < half.width());
    let left = closing_slot(
        Direction::Left,
        DockMagnification::default(),
        16.,
        rest,
        Rect::new(0, 0, 200, 400),
        1.,
    );
    let left_half = closing_slot(
        Direction::Left,
        DockMagnification::default(),
        16.,
        rest,
        Rect::new(0, 0, 200, 400),
        0.5,
    );
    assert_eq!(left_half.width(), left.width());
    assert_eq!(left_half.x(), left.x());
    assert_eq!(left_half.height(), 27);
}
#[test]
fn source_sent_targets_deduplicate_and_follow_real_panel() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    dispatcher
        .mutate(|t| {
            manager.set_output_bounds(t, Rect::new(0, 0, 1440, 960));
            let panel_surface = t.create_surface();
            let panel = manager
                .create_window(
                    t,
                    Some(panel_surface),
                    WindowInit {
                        requested_size: Size::new(800, 80),
                        ..Default::default()
                    },
                )
                .unwrap();
            panel.set_bounds(t, Rect::new(100, 800, 800, 80));
            let id = t.create_surface();
            let window = manager
                .create_window(
                    t,
                    Some(id),
                    WindowInit {
                        requested_size: Size::new(400, 200),
                        ..Default::default()
                    },
                )
                .unwrap();
            let mut targets = SentMinimizeTargets::default();
            let slot = Rect::new(10, 8, 54, 54);
            assert!(targets.update(
                &manager,
                t,
                &panel,
                window.id(),
                slot,
                window.bounds(),
                true
            ));
            let local = fit_to_window(slot, window.bounds());
            assert_eq!(targets.target(window.id()), Some(local));
            assert_eq!(window.minimized_geometry(), local.translated(100, 800));
            assert!(!targets.update(
                &manager,
                t,
                &panel,
                window.id(),
                slot,
                window.bounds(),
                true
            ));
            panel.set_presentation_offset(t, Point::new(0, 10));
            assert_eq!(window.minimized_geometry(), local.translated(100, 810));
            assert!(!targets.update(
                &manager,
                t,
                &panel,
                window.id(),
                Rect::default(),
                window.bounds(),
                true
            ));
        })
        .unwrap();
}
