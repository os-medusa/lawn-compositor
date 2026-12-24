// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Original tests/wm_test.cpp drag/snap/resize scenarios on real manager,
// actual native Seat cursor state and scene nodes.
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    input::{cursor_shape::CursorShape, seat::Seat},
    scene::{
        scene::Scene,
        window_animation::{AnimationType, WindowAnimation},
    },
    wm::{
        toplevel_event_handler::DragResult,
        types::{ResizeEdge, WindowStateType as State},
        window::Window,
        window_manager::{WindowInit, WindowManager},
        window_resizer::WindowResizer,
        window_snap::SnapType,
    },
};
use lawn_toolkit::base::geometry::{Point, PointF, Rect, Size};
use std::rc::Rc;
struct Fixture {
    _main: MainLoop,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    seat: Rc<Seat>,
    _scene: Option<Scene>,
}
impl Fixture {
    fn new(scene: bool) -> Self {
        let main = MainLoop::new().unwrap();
        let scene = scene.then(Scene::default);
        let dispatcher = if let Some(scene) = &scene {
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root())
        } else {
            SurfaceDispatcher::new(main.event_loop().clone())
        };
        let seat = Seat::new();
        let manager = WindowManager::new(
            dispatcher.clone(),
            main.event_loop().clone(),
            Some(seat.clone()),
        );
        dispatcher
            .mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 1000, 800)))
            .unwrap();
        Self {
            _main: main,
            dispatcher,
            manager,
            seat,
            _scene: scene,
        }
    }
    fn window(&self, bounds: Rect) -> Rc<Window> {
        self.dispatcher
            .mutate(|t| {
                let id = t.create_surface();
                let w = self
                    .manager
                    .create_window(
                        t,
                        Some(id),
                        WindowInit {
                            requested_size: bounds.size(),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                w.set_bounds(t, bounds);
                w
            })
            .unwrap()
    }
    fn edit(
        &self,
        f: impl FnOnce(&mut lawn_compositor::compositor::sub_surface::SurfaceHierarchy),
    ) {
        self.dispatcher.mutate(f).unwrap();
    }
}
fn p(x: f64, y: f64) -> PointF {
    PointF::new(x, y)
}
#[test]
fn source_move_delta_second_drag_escape_and_destruct_lifetime() {
    let f = Fixture::new(true);
    let w = f.window(Rect::new(100, 100, 300, 200));
    let other = f.window(Rect::new(500, 100, 300, 200));
    let handler = f.manager.event_handler();
    f.edit(|t| {
        assert!(handler.begin_move(t, &w, p(150., 120.), None));
        assert!(handler.is_dragging());
        assert!(!w.is_resizing());
        assert_eq!(f.seat.cursor_override(), Some(CursorShape::Grabbing));
        assert!(!handler.begin_move(t, &other, p(550., 120.), None));
        assert_eq!(handler.dragged_window().unwrap().id(), w.id());
        assert!(handler.on_pointer_motion(t, p(200., 170.)));
        assert_eq!(w.bounds(), Rect::new(150, 150, 300, 200));
        assert_eq!(
            w.node().unwrap().with(|n| n.position()),
            Some(Point::new(150, 150))
        );
        assert!(handler.on_key_pressed(t, 1));
        assert!(!handler.is_dragging());
        assert_eq!(w.bounds(), Rect::new(100, 100, 300, 200));
        assert!(f.seat.cursor_override().is_none());
        assert!(handler.begin_move(t, &w, p(150., 120.), None));
        handler.on_pointer_motion(t, p(200., 170.));
        handler.on_pointer_button_released(t);
        assert_eq!(w.bounds(), Rect::new(150, 150, 300, 200));
        assert!(handler.begin_move(t, &w, p(200., 170.), None));
        f.manager.destroy_window(t, &w);
        assert!(!handler.is_dragging() && handler.dragged_window().is_none());
        assert!(f.seat.cursor_override().is_none());
    });
}
#[test]
fn source_resize_all_edges_and_clamping_opposite_edge() {
    let f = Fixture::new(false);
    let w = f.window(Rect::new(100, 100, 300, 200));
    f.edit(|t| {
        w.set_minimum_size(Size::new(120, 90));
        w.set_maximum_size(Size::new(500, 350));
        for (edge, expected) in [
            (ResizeEdge::Top, Rect::new(100, 130, 300, 170)),
            (ResizeEdge::Bottom, Rect::new(100, 100, 300, 230)),
            (ResizeEdge::Left, Rect::new(140, 100, 260, 200)),
            (ResizeEdge::Right, Rect::new(100, 100, 340, 200)),
            (ResizeEdge::TopLeft, Rect::new(140, 130, 260, 170)),
            (ResizeEdge::TopRight, Rect::new(100, 130, 340, 170)),
            (ResizeEdge::BottomLeft, Rect::new(140, 100, 260, 230)),
            (ResizeEdge::BottomRight, Rect::new(100, 100, 340, 230)),
        ] {
            w.set_bounds(t, Rect::new(100, 100, 300, 200));
            let resize = WindowResizer::new(
                Some(&w),
                p(200., 200.),
                edge,
                Rect::new(0, 0, 1000, 800),
                Rect::default(),
                Rect::default(),
            );
            assert_eq!(resize.calculate_bounds_for_drag(p(240., 230.)), expected);
        }
        let resize = WindowResizer::new(
            Some(&w),
            p(100., 200.),
            ResizeEdge::Left,
            Rect::new(0, 0, 1000, 800),
            Rect::default(),
            Rect::default(),
        );
        resize.drag(t, p(500., 200.));
        assert_eq!(w.bounds(), Rect::new(280, 100, 120, 200));
        resize.revert_drag(t);
        assert_eq!(w.bounds(), Rect::new(100, 100, 300, 200));
        let resize = WindowResizer::new(
            Some(&w),
            p(400., 300.),
            ResizeEdge::BottomRight,
            Rect::new(0, 0, 1000, 800),
            Rect::default(),
            Rect::default(),
        );
        resize.drag(t, p(900., 700.));
        assert_eq!(w.bounds(), Rect::new(100, 100, 500, 350));
    });
}
#[test]
fn source_maximized_restore_drag_threshold_and_escape() {
    let f = Fixture::new(true);
    let w = f.window(Rect::new(200, 100, 400, 300));
    let h = f.manager.event_handler();
    f.edit(|t| {
        w.maximize(t);
        assert!(h.begin_move(t, &w, p(500., 10.), None));
        h.on_pointer_motion(t, p(503., 12.));
        assert_eq!(w.bounds(), Rect::new(0, 0, 1000, 800));
        h.on_pointer_motion(t, p(500., 300.));
        assert_eq!(w.bounds(), Rect::new(300, 290, 400, 300));
        assert_eq!(w.state_type(), State::Maximized);
        assert_eq!(w.presented_state_type(), State::Normal);
        assert_eq!(
            w.node()
                .unwrap()
                .with(|n| n.behavior::<WindowAnimation>().unwrap().animation_type()),
            Some(AnimationType::DragBounds)
        );
        h.complete_drag(t, DragResult::Revert);
        assert_eq!(w.state_type(), State::Maximized);
        assert_eq!(w.bounds(), Rect::new(0, 0, 1000, 800));
        assert!(!w.is_restoring_from_drag());
        w.restore(t);
        assert_eq!(w.bounds(), Rect::new(200, 100, 400, 300));
        w.maximize(t);
        assert!(h.begin_move(t, &w, p(500., 10.), None));
        h.on_pointer_motion(t, p(500., 300.));
        h.on_pointer_button_released(t);
        assert_eq!(w.state_type(), State::Normal);
        assert_eq!(w.bounds(), Rect::new(300, 290, 400, 300));
        assert!(!w.state().has_restore_bounds());
    });
}
#[test]
fn source_maximize_resize_snap_shared_edge_and_drag_restrictions() {
    let f = Fixture::new(false);
    let w = f.window(Rect::new(100, 100, 300, 200));
    let h = f.manager.event_handler();
    f.edit(|t| {
        w.maximize(t);
        assert!(h.begin_resize(t, &w, ResizeEdge::Right, p(999., 400.), None));
        h.on_pointer_motion(t, p(799., 400.));
        assert_eq!(w.presented_state_type(), State::Normal);
        h.on_pointer_button_released(t);
        assert_eq!(w.state_type(), State::Normal);
        assert_eq!(w.bounds(), Rect::new(0, 0, 800, 800));
        assert!(!w.state().has_restore_bounds());
        w.set_bounds(t, Rect::new(100, 100, 300, 200));
        w.maximize(t);
        assert!(h.begin_resize(t, &w, ResizeEdge::Bottom, p(400., 799.), None));
        h.on_pointer_motion(t, p(400., 599.));
        h.complete_drag(t, DragResult::Revert);
        assert_eq!(w.bounds(), Rect::new(0, 0, 1000, 800));
        w.restore(t);
        assert_eq!(w.bounds(), Rect::new(100, 100, 300, 200));
        w.snap_primary(t);
        assert!(h.begin_resize(t, &w, ResizeEdge::Right, p(500., 400.), None));
        h.on_pointer_motion(t, p(650., 400.));
        h.on_pointer_button_released(t);
        assert_eq!(w.state_type(), State::PrimarySnapped);
        assert_eq!(w.bounds(), Rect::new(0, 0, 650, 800));
        assert!(h.begin_resize(t, &w, ResizeEdge::Bottom, p(250., 800.), None));
        h.on_pointer_motion(t, p(250., 600.));
        h.on_pointer_button_released(t);
        assert_eq!(w.state_type(), State::Normal);
        assert_eq!(w.bounds(), Rect::new(0, 0, 650, 600));
        w.set_fullscreen(t, true);
        assert!(!h.begin_move(t, &w, p(100., 100.), None));
        assert!(!h.begin_resize(t, &w, ResizeEdge::Top, p(100., 100.), None));
        w.set_fullscreen(t, false);
        w.minimize(t);
        assert!(!h.begin_move(t, &w, p(100., 100.), None));
    });
}
#[test]
fn source_snap_preview_real_scene_and_left_right_snap_constraints() {
    let f = Fixture::new(true);
    let w = f.window(Rect::new(300, 300, 300, 200));
    let h = f.manager.event_handler();
    f.edit(|t| {
        assert!(h.begin_move(t, &w, p(350., 320.), None));
        h.on_pointer_motion(t, p(20., 400.));
        assert_eq!(h.snap_controller().snap_type(), SnapType::Primary);
        let preview = h.snap_controller().preview().unwrap();
        assert_eq!(
            preview.with(|n| n.geometry()),
            Some(Rect::new(8, 8, 484, 784))
        );
        let children = t
            .surface_container()
            .unwrap()
            .with(|n| n.children())
            .unwrap();
        let dragged = w.node().unwrap();
        assert_eq!(
            children.iter().position(|n| *n == preview).unwrap() + 1,
            children.iter().position(|n| *n == dragged).unwrap()
        );
        h.on_pointer_button_released(t);
        assert_eq!(w.state_type(), State::PrimarySnapped);
        assert_eq!(w.bounds(), Rect::new(0, 0, 500, 800));
        assert!(!preview.is_alive());
        w.restore(t);
        assert_eq!(w.bounds().size(), Size::new(300, 200));
        w.set_bounds(t, Rect::new(300, 300, 300, 200));
        assert!(h.begin_move(t, &w, p(350., 320.), None));
        h.on_pointer_motion(t, p(990., 400.));
        h.on_pointer_button_released(t);
        assert_eq!(w.state_type(), State::SecondarySnapped);
        assert_eq!(w.bounds(), Rect::new(500, 0, 500, 800));
        w.restore(t);
        w.set_bounds(t, Rect::new(300, 300, 300, 200));
        w.set_minimum_size(Size::new(800, 100));
        assert!(h.begin_move(t, &w, p(350., 320.), None));
        h.on_pointer_motion(t, p(20., 400.));
        assert_eq!(h.snap_controller().snap_type(), SnapType::None);
        h.on_pointer_button_released(t);
        assert_eq!(w.state_type(), State::Normal);
    });
}
#[test]
fn source_dwell_top_edge_arms_only_after_leaving_and_movement_restarts() {
    let f = Fixture::new(false);
    let w = f.window(Rect::new(300, 0, 300, 200));
    let h = f.manager.event_handler();
    f.edit(|t| {
        assert!(h.begin_move(t, &w, p(350., 4.), None));
        h.on_pointer_motion(t, p(600., 4.));
        h.snap_controller().trigger_dwell_for_testing(t);
        assert_eq!(h.snap_controller().snap_type(), SnapType::None);
        h.on_pointer_motion(t, p(600., 40.));
        h.on_pointer_motion(t, p(600., 4.));
        h.snap_controller().trigger_dwell_for_testing(t);
        assert_eq!(h.snap_controller().snap_type(), SnapType::Maximize);
        h.on_pointer_motion(t, p(650., 4.));
        assert_eq!(h.snap_controller().snap_type(), SnapType::None);
        h.snap_controller().trigger_dwell_for_testing(t);
        assert_eq!(h.snap_controller().snap_type(), SnapType::Maximize);
        h.on_pointer_button_released(t);
        assert_eq!(w.state_type(), State::Maximized);
    });
}
#[test]
fn source_scene_resize_coalesces_latest_motion_at_frame_and_release() {
    let f = Fixture::new(true);
    let w = f.window(Rect::new(100, 100, 300, 200));
    let h = f.manager.event_handler();
    f.edit(|t| {
        assert!(h.begin_resize(t, &w, ResizeEdge::Right, p(400., 200.), None));
        h.on_pointer_motion(t, p(420., 200.));
        assert_eq!(w.bounds().width(), 320);
        h.on_pointer_motion(t, p(450., 200.));
        h.on_pointer_motion(t, p(480., 200.));
        assert_eq!(w.bounds().width(), 320);
        f.manager.on_frame_started(t);
        assert_eq!(w.bounds().width(), 380);
        h.on_pointer_motion(t, p(500., 200.));
        h.on_pointer_button_released(t);
        assert_eq!(w.bounds().width(), 400);
        assert!(!h.is_dragging());
    });
    f.edit(|t| {
        assert!(h.begin_resize(t, &w, ResizeEdge::Right, p(500., 200.), None));
        h.on_pointer_motion(t, p(510., 200.));
        h.on_pointer_motion(t, p(530., 200.));
        assert_eq!(w.bounds().width(), 410);
    });
    let start = std::time::Instant::now();
    while w.bounds().width() != 430 {
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        f._main.event_loop().dispatch().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    f.edit(|t| {
        h.on_pointer_button_released(t);
        assert_eq!(w.bounds().width(), 430);
    });
}
