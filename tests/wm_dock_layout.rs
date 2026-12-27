// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Source tests/dock_layout_test.cpp; actual WM-owned controller, local scene,
//! synthetic outputs and temporary preferences only.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    core::{main_loop::MainLoop, preferences::set_config_home_for_testing},
    input::seat::Seat,
    scene::{animation_types::MinimizeEffect, scene::Scene},
    wm::{
        dock_layout_manager::{
            AUTO_HIDE_DELAY_MS, DockAutoHideBehavior as Behavior, DockAutoHideState as Hide,
            DockVisibilityState as Visibility, SLIDE_DURATION_MS, WorkspaceState,
        },
        types::{FocusPolicy, ScreenEdge, WindowRole, WindowType},
        window::Window,
        window_manager::{ShellWindowMetadata, WindowInit, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::base::{
    file,
    geometry::{Point, PointF, Rect, Size},
    settings::Settings,
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};
fn output() -> Rect {
    Rect::new(0, 0, 1000, 800)
}
fn dock_bounds() -> Rect {
    Rect::new(200, 720, 600, 75)
}
struct Fixture {
    main: MainLoop,
    _scene: Scene,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    _seat: Rc<Seat>,
    directory: file::TemporaryDirectory,
    frame_time: Cell<f64>,
}
impl Fixture {
    fn new() -> Self {
        let directory =
            file::temporary_directory(std::env::temp_dir(), "lawn-wm-dock-fixture-").unwrap();
        set_config_home_for_testing(directory.path().to_owned());
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        scene.set_size(output().size());
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let manager = WindowManager::new(
            dispatcher.clone(),
            main.event_loop().clone(),
            Some(seat.clone()),
        );
        dispatcher
            .mutate(|t| {
                manager.set_output_bounds(t, output());
                manager.on_pointer_motion(t, 0, PointF::new(500., 400.));
            })
            .unwrap();
        Self {
            main,
            _scene: scene,
            dispatcher,
            manager,
            _seat: seat,
            directory,
            frame_time: Cell::new(1000.),
        }
    }
    fn edit<T>(&self, f: impl FnOnce(&mut SurfaceHierarchy) -> T) -> T {
        self.dispatcher.mutate(f).unwrap()
    }
    fn window(&self, bounds: Rect, role: WindowRole) -> Rc<Window> {
        self.window_with_reach(bounds, role, 0)
    }
    fn window_with_reach(&self, bounds: Rect, role: WindowRole, reach: i32) -> Rc<Window> {
        self.edit(|t| {
            let surface = t.create_surface();
            if role != WindowRole::Normal {
                self.manager.set_shell_metadata(
                    t,
                    surface,
                    ShellWindowMetadata {
                        role,
                        focus_policy: FocusPolicy::NoFocus,
                        position: bounds.top_left(),
                        has_position: true,
                        edge_reach: reach,
                        ..Default::default()
                    },
                );
            }
            let w = self
                .manager
                .create_window(
                    t,
                    Some(surface),
                    WindowInit {
                        requested_size: bounds.size(),
                        ..Default::default()
                    },
                )
                .unwrap();
            w.set_bounds(t, bounds);
            w
        })
    }
    fn dock(&self) -> Rc<Window> {
        self.window(dock_bounds(), WindowRole::Dock)
    }
    fn normal(&self) -> Rc<Window> {
        self.window(Rect::new(100, 100, 300, 200), WindowRole::Normal)
    }
    fn behavior(&self, behavior: Behavior) {
        self.edit(|t| self.manager.dock_layout().set_behavior(t, behavior));
    }
    fn pointer(&self, x: f64, y: f64) {
        self.edit(|t| {
            self.manager.on_pointer_motion(t, 0, PointF::new(x, y));
        });
    }
    fn advance_by(&self, delta_ms: f64) {
        let time = self.frame_time.get() + delta_ms;
        self.frame_time.set(time);
        self.edit(|t| self.manager.on_frame_started_at(t, time));
    }
    fn finish_slide(&self) {
        // Frame clocks are monotonic even when a new slide starts.
        self.advance_by(1.);
        self.advance_by(f64::from(SLIDE_DURATION_MS));
    }
    fn hide(&self, w: &Window) -> Hide {
        self.manager.dock_layout().auto_hide_state(w)
    }
    fn visible(&self, w: &Window) -> Visibility {
        self.manager.dock_layout().visibility_state(w)
    }
    fn run_for(&self, ms: u64) {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            self.main.event_loop().dispatch().unwrap();
            thread::sleep(Duration::from_millis(2));
        }
    }
    fn wait_delay(&self) {
        self.run_for(AUTO_HIDE_DELAY_MS + 40);
    }
    fn until(&self, mut predicate: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !predicate() {
            self.main.event_loop().dispatch().unwrap();
            thread::sleep(Duration::from_millis(2));
            assert!(Instant::now() < deadline, "fixture timed out");
        }
    }
    fn config(&self) -> PathBuf {
        self.directory.path().join("cutefish/shell.conf")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.edit(|t| self.manager.shutdown(t));
        set_config_home_for_testing(PathBuf::new());
    }
}

#[test]
fn source_dock_maps_from_edge_and_never_hides_over_maximized_window() {
    let f = Fixture::new();
    let dock = f.dock();
    assert_eq!(f.hide(&dock), Hide::Shown);
    assert!(f.manager.dock_layout().is_sliding(&dock));
    assert_eq!(dock.presentation_offset(), Point::new(0, 80));
    assert_eq!(dock.presentation_offset_target(), Point::default());
    assert!(!dock.is_presentation_hidden());
    f.finish_slide();
    let w = f.normal();
    f.edit(|t| {
        w.maximize(t);
    });
    assert_eq!(
        f.manager.dock_layout().workspace_state_for(output()),
        WorkspaceState::Maximized
    );
    assert_eq!(f.visible(&dock), Visibility::Visible);
    assert_eq!(f.hide(&dock), Hide::Shown);
    assert_eq!(dock.presentation_offset(), Point::default());
    assert!(!f.manager.dock_layout().is_sliding(&dock));
}

#[test]
fn source_fullscreen_hides_dock_and_panel_but_inactive_fullscreen_does_not() {
    let f = Fixture::new();
    let dock = f.dock();
    let panel = f.window(Rect::new(0, 0, 1000, 30), WindowRole::Panel);
    f.finish_slide();
    f.behavior(Behavior::Always);
    assert_eq!(f.visible(&panel), Visibility::Visible);
    assert_eq!(f.hide(&panel), Hide::Shown);
    f.behavior(Behavior::Never);
    f.finish_slide();
    let w = f.normal();
    f.edit(|t| {
        w.activate(t);
        w.set_fullscreen(t, true);
    });
    assert_eq!(
        f.manager.dock_layout().workspace_state_for(output()),
        WorkspaceState::Fullscreen
    );
    assert_eq!(f.hide(&dock), Hide::Hidden);
    assert_eq!(f.hide(&panel), Hide::Hidden);
    assert!(
        dock.node()
            .unwrap()
            .with(|n| n.is_event_targeting_blocked())
            .unwrap()
    );
    f.finish_slide();
    assert!(dock.is_presentation_hidden() && panel.is_presentation_hidden());
    assert_eq!(panel.presentation_offset(), Point::new(0, -30));
    let other = f.normal();
    f.edit(|t| other.activate(t));
    assert_eq!(
        f.manager.dock_layout().workspace_state_for(output()),
        WorkspaceState::Default
    );
    assert_eq!(f.hide(&dock), Hide::Shown);
    assert_eq!(f.hide(&panel), Hide::Shown);
    f.finish_slide();
    f.edit(|t| w.activate(t));
    let dialog = f.normal();
    f.edit(|t| {
        dialog.set_transient_parent(t, Some(&w));
        dialog.activate(t);
    });
    assert_eq!(
        f.manager.dock_layout().workspace_state_for(output()),
        WorkspaceState::Fullscreen
    );
    assert_eq!(f.hide(&dock), Hide::Hidden);
}

#[test]
fn source_session_start_and_end_park_edges_and_end_hides_desktop() {
    let f = Fixture::new();
    f.edit(|t| f.manager.dock_layout().set_session_starting(t, true));
    let dock = f.dock();
    let panel = f.window(Rect::new(0, 0, 1000, 30), WindowRole::Panel);
    let desktop = f.window(output(), WindowRole::Desktop);
    assert_eq!(f.hide(&dock), Hide::Hidden);
    assert!(dock.is_presentation_hidden());
    assert!(panel.is_presentation_hidden());
    assert!(!f.manager.dock_layout().is_sliding(&dock));
    assert!(!desktop.is_presentation_hidden());
    f.edit(|t| f.manager.dock_layout().set_session_starting(t, false));
    f.finish_slide();
    assert_eq!(f.hide(&dock), Hide::Shown);
    assert_eq!(f.hide(&panel), Hide::Shown);
    f.edit(|t| f.manager.dock_layout().set_session_ending(t, true));
    assert!(desktop.is_presentation_hidden());
    assert_eq!(f.hide(&dock), Hide::Hidden);
    f.finish_slide();
    f.edit(|t| f.manager.dock_layout().set_session_ending(t, false));
    assert!(!desktop.is_presentation_hidden());
    assert_eq!(f.hide(&dock), Hide::Shown);
    f.finish_slide();
}

#[test]
fn source_when_obstructed_and_yielding_zone_follow_maximized_workspace() {
    let f = Fixture::new();
    let dock = f.dock();
    f.finish_slide();
    f.behavior(Behavior::WhenObstructed);
    f.edit(|t| {
        f.manager
            .set_exclusive_zone(t, dock.id(), ScreenEdge::Bottom, 80, "", true)
    });
    let reserved = Rect::new(0, 0, 1000, 720);
    assert_eq!(f.manager.work_area_for_output(output()), reserved);
    let window = f.normal();
    f.edit(|t| window.maximize(t));
    assert_eq!(f.manager.work_area_for_output(output()), output());
    assert_eq!(f.manager.resting_work_area_for_output(output()), reserved);
    assert_eq!(window.bounds(), output());
    assert_eq!(f.hide(&dock), Hide::Hidden);
    f.edit(|t| window.restore(t));
    assert_eq!(f.manager.work_area_for_output(output()), reserved);
    assert_eq!(f.hide(&dock), Hide::Shown);
    f.edit(|t| {
        f.manager
            .set_exclusive_zone(t, dock.id(), ScreenEdge::Bottom, 80, "", false)
    });
    f.edit(|t| window.maximize(t));
    assert_eq!(f.manager.work_area_for_output(output()), reserved);
    assert_eq!(window.bounds(), reserved);
}

#[test]
fn source_edge_reveal_delay_cancel_and_return_in_gap() {
    let f = Fixture::new();
    let dock = f.dock();
    f.finish_slide();
    f.behavior(Behavior::Always);
    f.finish_slide();
    assert_eq!(f.hide(&dock), Hide::Hidden);
    assert!(dock.is_presentation_hidden());
    f.pointer(500., 799.);
    assert_eq!(f.hide(&dock), Hide::Hidden);
    f.pointer(500., 400.);
    f.wait_delay();
    assert_eq!(f.hide(&dock), Hide::Hidden);
    f.pointer(500., 799.);
    f.pointer(500., 750.);
    f.until(|| f.hide(&dock) == Hide::Shown);
    assert!(!dock.is_presentation_hidden());
    assert!(f.manager.dock_layout().is_sliding(&dock));
    f.finish_slide();
    f.pointer(500., 797.);
    f.pointer(50., 798.);
    f.wait_delay();
    assert_eq!(f.hide(&dock), Hide::Shown);
    f.pointer(500., 650.);
    assert_eq!(f.hide(&dock), Hide::Shown);
    f.pointer(500., 750.);
    f.wait_delay();
    assert_eq!(f.hide(&dock), Hide::Shown);
    f.pointer(500., 650.);
    assert_eq!(f.hide(&dock), Hide::Shown);
    f.until(|| f.hide(&dock) == Hide::Hidden);
    assert!(
        dock.node()
            .unwrap()
            .with(|n| n.is_event_targeting_blocked())
            .unwrap()
    );
    f.finish_slide();
    assert!(dock.is_presentation_hidden());
}

#[test]
fn source_slide_easing_reversal_and_reached_side_geometry() {
    let f = Fixture::new();
    let dock = f.dock();
    f.finish_slide();
    f.behavior(Behavior::Always);
    f.advance_by(1.);
    assert_eq!(dock.presentation_offset(), Point::default());
    f.advance_by(100.);
    let mid = dock.presentation_offset();
    assert_eq!(mid, Point::new(0, 70));
    assert!(!dock.is_presentation_hidden());
    f.pointer(500., 799.);
    f.until(|| f.hide(&dock) == Hide::Shown);
    f.advance_by(1.);
    assert_eq!(dock.presentation_offset(), mid);
    f.advance_by(200.);
    assert_eq!(dock.presentation_offset(), Point::default());
    f.pointer(500., 400.);
    f.until(|| f.hide(&dock) == Hide::Hidden);
    f.finish_slide();
    f.edit(|t| {
        dock.set_edge_reach(75);
        dock.set_bounds(t, Rect::new(200, 680, 600, 115));
    });
    f.finish_slide();
    assert_eq!(dock.presentation_offset(), Point::new(0, 80));
    f.edit(|t| {
        dock.set_edge_reach(0);
        dock.set_bounds(t, Rect::new(5, 100, 75, 600));
    });
    f.finish_slide();
    assert_eq!(dock.presentation_offset(), Point::new(-80, 0));
    assert!(dock.is_presentation_hidden());
    f.pointer(2., 400.);
    f.until(|| f.hide(&dock) == Hide::Shown);
    f.finish_slide();
    assert_eq!(dock.presentation_offset(), Point::default());
}

#[test]
fn source_transient_and_launchpad_keep_autohide_dock_shown() {
    let f = Fixture::new();
    let dock = f.dock();
    f.finish_slide();
    f.behavior(Behavior::Always);
    f.finish_slide();
    let popup = f.edit(|t| {
        let surface = t.create_surface();
        f.manager
            .create_window(
                t,
                Some(surface),
                WindowInit {
                    kind: WindowType::Popup,
                    transient_parent: Some(dock.clone()),
                    requested_size: Size::new(100, 40),
                    ..Default::default()
                },
            )
            .unwrap()
    });
    f.until(|| f.hide(&dock) == Hide::Shown);
    f.edit(|t| f.manager.destroy_window(t, &popup));
    assert_eq!(f.hide(&dock), Hide::Hidden);
    let launchpad = f.window(output(), WindowRole::Launchpad);
    f.until(|| f.hide(&dock) == Hide::Shown);
    f.edit(|t| launchpad.set_visible(t, false));
    assert_eq!(f.hide(&dock), Hide::Hidden);
}

#[derive(Default)]
struct Reveals(RefCell<Vec<(u64, i32, i32)>>);
impl WindowManagerObserver for Reveals {
    fn on_fullscreen_reveal_changed(
        &self,
        _: &mut SurfaceHierarchy,
        w: &Window,
        offset: i32,
        duration: i32,
    ) {
        self.0.borrow_mut().push((w.id(), offset, duration));
    }
}
#[test]
fn source_top_panel_fullscreen_reveal_push_and_bars_withdrawal() {
    let f = Fixture::new();
    let panel = f.window(Rect::new(0, 0, 1000, 30), WindowRole::Panel);
    let banner = f.window(Rect::new(600, 0, 400, 88), WindowRole::Panel);
    f.finish_slide();
    let w = f.normal();
    let reveals = Rc::new(Reveals::default());
    let observer: Rc<dyn WindowManagerObserver> = reveals.clone();
    f.manager.add_observer(&observer);
    f.edit(|t| {
        w.activate(t);
        w.set_fullscreen(t, true);
    });
    f.finish_slide();
    assert!(reveals.0.borrow().is_empty());
    let surface = w.root_surface().unwrap();
    f.edit(|t| t.set_fullscreen_bars(surface, Some(40), true));
    f.pointer(500., 2.);
    f.until(|| f.hide(&panel) == Hide::Shown);
    assert_eq!(
        reveals.0.borrow().as_slice(),
        &[(w.id(), 30, SLIDE_DURATION_MS)]
    );
    f.advance_by(1.);
    assert_eq!(w.presentation_offset(), Point::default());
    f.advance_by(200.);
    assert_eq!(w.presentation_offset(), Point::new(0, 30));
    // Narrow banners never send a fullscreen reveal/push despite also being panels.
    assert_ne!(banner.bounds().width(), output().width());
    f.pointer(500., 65.);
    f.wait_delay();
    assert_eq!(f.hide(&panel), Hide::Shown);
    f.pointer(500., 75.);
    f.until(|| f.hide(&panel) == Hide::Hidden);
    f.finish_slide();
    assert_eq!(w.presentation_offset(), Point::default());
    assert_eq!(
        reveals.0.borrow().last(),
        Some(&(w.id(), 0, SLIDE_DURATION_MS))
    );
    f.edit(|t| t.set_fullscreen_bars(surface, Some(40), false));
    f.pointer(500., 2.);
    f.until(|| f.hide(&panel) == Hide::Shown);
    f.finish_slide();
    assert_eq!(w.presentation_offset(), Point::default());
    assert_eq!(
        reveals.0.borrow().last(),
        Some(&(w.id(), 30, SLIDE_DURATION_MS))
    );
    f.edit(|t| t.set_fullscreen_bars(surface, None, false));
    assert_eq!(f.hide(&panel), Hide::Hidden);
    f.finish_slide();
    assert_eq!(
        reveals.0.borrow().last(),
        Some(&(w.id(), 0, SLIDE_DURATION_MS))
    );
}

#[test]
fn source_dock_preferences_watch_absent_file_atomic_replacement_and_removal() {
    let f = Fixture::new();
    let dock = f.dock();
    f.finish_slide();
    let path = f.config();
    assert!(!path.exists());
    let prefs = f.manager.attach_dock_preferences(path.clone());
    assert!(prefs.watch_active());
    drop(prefs); // actual WM owner retains and destroys the file watcher.
    assert_eq!(f.manager.dock_layout().behavior(), Behavior::Never);
    assert!(f.manager.dock_transitions_above_panels());
    assert_eq!(f.manager.minimize_effect(), MinimizeEffect::Scale);
    let mut s = Settings::new(path.clone());
    s.set_int("Dock/Visibility", 1);
    s.set_bool("Dock/MinimizedArea", false);
    s.set_int("Dock/MinimizeEffect", 1);
    s.sync().unwrap();
    f.until(|| f.manager.dock_layout().behavior() == Behavior::Always);
    assert_eq!(f.hide(&dock), Hide::Hidden);
    assert!(!f.manager.dock_transitions_above_panels());
    assert_eq!(f.manager.minimize_effect(), MinimizeEffect::Genie);
    s.set_int("Dock/Visibility", 2);
    s.set_int("Dock/MinimizeEffect", 99);
    s.sync().unwrap();
    f.until(|| f.manager.dock_layout().behavior() == Behavior::WhenObstructed);
    assert_eq!(f.manager.minimize_effect(), MinimizeEffect::Scale);
    std::fs::remove_file(path).unwrap();
    f.until(|| f.manager.dock_layout().behavior() == Behavior::Never);
    assert!(f.manager.dock_transitions_above_panels());
    assert_eq!(f.manager.minimize_effect(), MinimizeEffect::Scale);
}

#[test]
fn source_fullscreen_workspace_on_one_virtual_output_does_not_hide_other_dock() {
    use lawn_compositor::{
        backend::headless::headless_backend::HeadlessBackend,
        compositor::output::Output,
        display::{display_manager::DisplayManager, display_runtime::initialize_virtual},
        input::input_manager::InputManager,
    };
    let f = Fixture::new();
    f._scene.set_size(Size::new(3840, 1080));
    let display = Rc::new(DisplayManager::default());
    let input = InputManager::new(
        f._seat.clone(),
        f.dispatcher.clone(),
        f.main.event_loop().clone(),
    );
    let backend = HeadlessBackend::new(f.dispatcher.clone(), f.main.event_loop(), 2);
    let mut primary = Output::default();
    let extra = backend.create_outputs(&mut primary);
    let mut models = vec![primary];
    models.extend(extra);
    models[1].position = Point::new(1920, 0);
    f.edit(|t| {
        f.manager.set_display_manager(t, Some(&display));
        f.manager.set_output_bounds(t, Rect::new(0, 0, 3840, 1080));
        assert!(initialize_virtual(
            &display,
            &mut models,
            "dock-wm-fixture",
            &[],
            t,
            &input
        ));
    });
    assert_eq!(f.manager.output_areas().len(), 2);
    let left = f.window(Rect::new(200, 1000, 600, 75), WindowRole::Dock);
    let right = f.window(Rect::new(2120, 1000, 600, 75), WindowRole::Dock);
    f.finish_slide();
    let w = f.window(Rect::new(2200, 100, 300, 200), WindowRole::Normal);
    f.edit(|t| {
        w.activate(t);
        w.set_fullscreen(t, true);
    });
    assert_eq!(
        f.manager
            .dock_layout()
            .workspace_state_for(Rect::new(0, 0, 1920, 1080)),
        WorkspaceState::Default
    );
    assert_eq!(
        f.manager
            .dock_layout()
            .workspace_state_for(Rect::new(1920, 0, 1920, 1080)),
        WorkspaceState::Fullscreen
    );
    assert_eq!(f.hide(&left), Hide::Shown);
    assert_eq!(f.hide(&right), Hide::Hidden);
    f.finish_slide();
    assert!(right.is_presentation_hidden());
    assert!(!left.is_presentation_hidden());
}

#[test]
fn source_fullscreen_active_pointer_constraint_cancels_reveal_and_launchpad_wins() {
    use lawn_compositor::{
        compositor::{shm_pool::ShmPool, sub_surface::SurfaceId, surface::SurfaceBuffer},
        input::{
            pointer_constraint_delegate::{ConstraintKind, PointerConstraintDelegate},
            pointer_constraints::PointerConstraintSeat,
        },
        render::texture::PixelFormat,
    };
    use lawn_toolkit::base::region::Region;
    struct Constraint {
        surface: SurfaceId,
        kind: ConstraintKind,
    }
    impl PointerConstraintDelegate for Constraint {
        fn kind(&self) -> ConstraintKind {
            self.kind
        }
        fn on_constraint_activated(&self) {}
        fn on_already_constrained(&self) {}
        fn on_constraint_broken(&self) {}
        fn on_defunct(&self) {}
        fn is_persistent(&self) -> bool {
            true
        }
        fn constrained_surface(&self) -> Option<SurfaceId> {
            Some(self.surface)
        }
        fn region(&self) -> Option<Region> {
            None
        }
        fn cursor_position_hint(&self) -> Option<PointF> {
            None
        }
    }
    // A read-only fixture focus projection supplies exactly the original
    // constraint prerequisites; the actual Seat owns the constraint registry
    // observed by the real WM. No real input device or event is touched.
    struct Focus(SurfaceId);
    impl PointerConstraintSeat for Focus {
        fn was_shutdown(&self) -> bool {
            false
        }
        fn drag_grabs_input(&self) -> bool {
            false
        }
        fn session_restricts_input(&self) -> bool {
            false
        }
        fn pointer_focus(&self) -> Option<SurfaceId> {
            Some(self.0)
        }
        fn focused_surface(&self) -> Option<SurfaceId> {
            Some(self.0)
        }
        fn cursor_position(&self) -> PointF {
            PointF::new(500., 799.)
        }
    }
    for kind in [ConstraintKind::Confine, ConstraintKind::Lock] {
        let f = Fixture::new();
        let dock = f.dock();
        f.finish_slide();
        let launchpad = f.window(output(), WindowRole::Launchpad);
        f.edit(|t| launchpad.set_visible(t, false));
        let w = f.window(output(), WindowRole::Normal);
        let id = w.root_surface().unwrap();
        let file = file::temporary_file(f.directory.path(), "surface-")
            .unwrap()
            .into_file();
        let bytes = output().width() * output().height() * 4;
        file.set_len(bytes as u64).unwrap();
        let pool = ShmPool::create(file.into(), bytes).unwrap();
        let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
            pool.create_buffer(
                output().size(),
                0,
                output().width() * 4,
                PixelFormat::Bgra8888,
            )
            .unwrap(),
        );
        f.edit(|t| {
            t.surface_mut(id)
                .unwrap()
                .attach(Some(&buffer), Point::default());
            t.commit(id);
            w.activate(t);
            w.set_fullscreen(t, true);
        });
        f.finish_slide();
        f.pointer(500., 799.);
        assert_eq!(f.hide(&dock), Hide::Hidden);
        let focus = Focus(id);
        let constraint: Rc<dyn PointerConstraintDelegate> =
            Rc::new(Constraint { surface: id, kind });
        f.edit(|t| assert!(f._seat.pointer_constraints().add(t, &focus, &constraint)));
        assert!(f._seat.pointer_constraints().active().is_some());
        f.wait_delay();
        assert_eq!(f.hide(&dock), Hide::Hidden);
        assert!(dock.is_presentation_hidden());
        f.edit(|t| launchpad.set_visible(t, true));
        f.until(|| f.hide(&dock) == Hide::Shown);
        assert!(f._seat.pointer_constraints().active().is_some());
        f.edit(|t| launchpad.set_visible(t, false));
        assert_eq!(f.hide(&dock), Hide::Hidden);
        f.edit(|t| f._seat.pointer_constraints().remove(t, &focus, &constraint));
        assert_eq!(f.hide(&dock), Hide::Hidden);
        f.until(|| f.hide(&dock) == Hide::Shown);
    }
}
