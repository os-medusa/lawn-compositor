// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::main_loop::MainLoop,
    shell::{
        common::file_thread::wait_for_file_thread,
        dock::{
            dock_metrics::DockMetrics,
            dock_settings::{Direction, DockSettings, Style, Visibility},
            dock_surface_geometry::*,
            dock_window_layout::*,
        },
    },
};
use lawn_toolkit::{
    base::geometry::{Point, Rect},
    ui::theme::Theme,
};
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
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, surface::Surface},
    input::seat::Seat,
    scene::scene::Scene,
    wm::{types::ScreenEdge, window_manager::WindowManager},
};
#[test]
fn source_input_band_does_not_expand_along_dock_and_keeps_gap() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    let s = f.settings(&main);
    let metrics = DockMetrics::default();
    s.set_magnified_icon_size(96);
    let window = Rect::new(0, 792, 1440, 168);
    let rest = Rect::new(560, 77, 320, 86);
    let inactive = input_band(&s, rest, window, metrics, false);
    let active = input_band(&s, rest, window, metrics, true);
    assert_eq!(inactive.bounding_rect(), Rect::new(560, 77, 320, 91));
    assert_eq!(active.bounding_rect(), Rect::new(560, 35, 320, 133));
    assert!(!inactive.contains(Point::new(720, 57)));
    assert!(active.contains(Point::new(720, 57)));
    assert!(!active.contains(Point::new(559, 167)));
    assert!(active.contains(Point::new(560, 167)));
    assert!(!inactive.contains(Point::new(560, 77)));
    assert!(inactive.contains(Point::new(720, 79)));
    assert_eq!(primary_geometry(rest, window), Rect::new(560, 869, 320, 86));
    let mut surface = Surface::default();
    surface.set_input_region(&active);
    surface.commit();
    assert_eq!(surface.input_region(), Some(&active));
    surface.set_input_region(&inactive);
    surface.commit();
    assert_eq!(surface.input_region(), Some(&inactive));
}
#[test]
fn source_docked_glass_extends_only_screen_edge_and_commits_native_surface() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    let s = f.settings(&main);
    let theme = Theme::light();
    let metrics = DockMetrics::default();
    let rest = Rect::new(555, 3, 320, 86);
    let mut surface = Surface::default();
    let g = glass_geometry(&s, &theme, rest, rest, metrics).unwrap();
    assert_eq!(g.rect, rest);
    assert_eq!(g.radius, 28);
    g.apply(&mut surface);
    surface.commit();
    assert_eq!(surface.background_blur_rect(), rest);
    assert_eq!(surface.background_blur_radius(), 28);
    assert_eq!(*surface.glass(), g.glass);
    s.set_style(Style::Docked);
    let g = glass_geometry(&s, &theme, rest, rest, metrics).unwrap();
    assert_eq!(g.radius, 20);
    assert_eq!(g.rect, Rect::new(555, 3, 320, 106));
    g.apply(&mut surface);
    surface.commit();
    assert_eq!(surface.background_blur_rect(), g.rect);
    s.set_direction(Direction::Left);
    let left = Rect::new(0, 300, 86, 320);
    let g = glass_geometry(&s, &theme, left, left, metrics).unwrap();
    assert_eq!(g.rect, Rect::new(-20, 300, 106, 320));
    s.set_direction(Direction::Right);
    let right = Rect::new(3, 300, 86, 320);
    let g = glass_geometry(&s, &theme, right, right, metrics).unwrap();
    assert_eq!(g.rect, Rect::new(3, 300, 106, 320));
    assert!(glass_geometry(&s, &theme, right, Rect::default(), metrics).is_none());
}
#[test]
fn source_dock_strut_applies_original_thickness_to_real_manager() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    let s = f.settings(&main);
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    let screen = output(1.).bounds;
    let metrics = DockMetrics::default();
    dispatcher
        .mutate(|t| {
            manager.set_output_bounds(t, screen);
            let zone = strut(&s, metrics, true).unwrap();
            assert_eq!(zone.edge, ScreenEdge::Bottom);
            assert_eq!(zone.thickness, 92);
            assert!(!zone.yields_to_maximized);
            zone.apply(&manager, t, 1, "");
            assert_eq!(manager.work_area(), Rect::new(0, 0, 1440, 868));
            s.set_style(Style::Docked);
            strut(&s, metrics, true).unwrap().apply(&manager, t, 1, "");
            assert_eq!(manager.work_area(), Rect::new(0, 0, 1440, 873));
            s.set_direction(Direction::Left);
            strut(&s, metrics, true).unwrap().apply(&manager, t, 1, "");
            assert_eq!(manager.work_area(), Rect::new(87, 0, 1353, 960));
            s.set_visibility(Visibility::IntellHide);
            let zone = strut(&s, metrics, true).unwrap();
            assert!(zone.yields_to_maximized);
            zone.apply(&manager, t, 1, "");
            s.set_visibility(Visibility::AlwaysHide);
            strut(&s, metrics, true).unwrap().apply(&manager, t, 1, "");
            assert_eq!(manager.work_area(), screen);
            assert!(strut(&s, metrics, false).is_none());
        })
        .unwrap();
}
