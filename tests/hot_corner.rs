// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Port of tests/hot_corner_test.cpp.
use lawn_compositor::accelerators::{
    accelerator::*,
    actions::Action::{self, *},
    hot_corner::*,
    hot_corner_settings::HotCornerSettings,
};
use lawn_toolkit::base::{
    geometry::{Point, PointF, Rect},
    settings::Settings,
};
use std::{cell::RefCell, rc::Rc};
fn left() -> Rect {
    Rect::new(0, 0, 1000, 800)
}
fn fixture() -> (HotCornerController, Rc<RefCell<Vec<Action>>>) {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let saved = calls.clone();
    let c = HotCornerController::new(None, move |a| {
        saved.borrow_mut().push(a);
        true
    });
    c.on_pointer_moved(PointF::new(500., 400.), false);
    c.set_outputs(&[left()]);
    for (k, act) in [
        (HotCorner::TopLeft, ToggleOverview),
        (HotCorner::BottomRight, ToggleShowDesktop),
    ] {
        c.set_binding(
            k,
            HotCornerBinding {
                action: Some(act),
                modifiers: 0,
            },
        )
    }
    (c, calls)
}
#[test]
fn one_output_has_four_corners() {
    let (c, _) = fixture();
    assert_eq!(
        c.corners().iter().map(|(_, p)| *p).collect::<Vec<_>>(),
        [(0, 0), (999, 0), (0, 799), (999, 799)].map(|(x, y)| Point::new(x, y))
    );
}
#[test]
fn shared_corners_ignored() {
    let (c, _) = fixture();
    c.set_outputs(&[left(), Rect::new(1000, 0, 1000, 800)]);
    use HotCorner::*;
    assert_eq!(
        c.corners(),
        [
            (TopLeft, 0, 0),
            (BottomLeft, 0, 799),
            (TopRight, 1999, 0),
            (BottomRight, 1999, 799)
        ]
        .map(|(k, x, y)| (k, Point::new(x, y)))
    );
}
#[test]
fn taller_output_keeps_corner() {
    let (c, _) = fixture();
    c.set_outputs(&[left(), Rect::new(1000, 0, 1000, 1000)]);
    assert!(
        c.corners()
            .contains(&(HotCorner::BottomLeft, Point::new(1000, 999)))
    );
}
#[test]
fn fires_on_arrival() {
    let (c, calls) = fixture();
    c.on_pointer_moved(PointF::new(10., 10.), false);
    assert!(calls.borrow().is_empty());
    c.on_pointer_moved(PointF::new(0., 0.), false);
    c.on_pointer_moved(PointF::new(999.5, 799.5), false);
    assert_eq!(*calls.borrow(), [ToggleOverview, ToggleShowDesktop]);
}
#[test]
fn once_per_visit() {
    let (c, calls) = fixture();
    for (x, y) in [(0., 0.), (3., 5.), (8., 8.), (0., 0.)] {
        c.on_pointer_moved(PointF::new(x, y), false)
    }
    assert_eq!(calls.borrow().len(), 1);
    c.on_pointer_moved(PointF::new(9., 0.), false);
    c.on_pointer_moved(PointF::default(), false);
    assert_eq!(calls.borrow().len(), 2);
}
#[test]
fn drag_uses_visit_up() {
    let (c, calls) = fixture();
    c.on_pointer_moved(PointF::default(), true);
    c.on_pointer_moved(PointF::default(), false);
    assert!(calls.borrow().is_empty());
    c.on_pointer_moved(PointF::new(9., 0.), false);
    c.on_pointer_moved(PointF::default(), false);
    assert_eq!(calls.borrow().len(), 1);
}
#[test]
fn no_action_does_nothing() {
    let (c, calls) = fixture();
    c.on_pointer_moved(PointF::new(999., 0.), false);
    c.on_pointer_moved(PointF::new(0., 799.), false);
    assert!(calls.borrow().is_empty());
}
#[test]
fn required_modifier_must_be_held() {
    let (c, calls) = fixture();
    c.set_binding(
        HotCorner::TopLeft,
        HotCornerBinding {
            action: Some(ToggleOverview),
            modifiers: ALT,
        },
    );
    c.on_pointer_moved(PointF::default(), false);
    assert!(calls.borrow().is_empty());
}
#[test]
fn corner_already_under_pointer_waits() {
    let (c, calls) = fixture();
    c.on_pointer_moved(PointF::default(), false);
    calls.borrow_mut().clear();
    c.set_outputs(&[left()]);
    c.on_pointer_moved(PointF::default(), false);
    assert!(calls.borrow().is_empty());
}
#[test]
fn settings_persist_masked_modifiers() {
    let dir = std::env::temp_dir().join(format!(
        "lawn-accelerator-hot-corners-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("compositor.conf");
    {
        let s = HotCornerSettings::new(Some(file.clone()));
        assert!(s.binding(HotCorner::TopLeft).action.is_none());
        s.set_corner("top-left", "toggle-overview", 0);
        s.set_corner("bottom-right", "lock-screen", (CONTROL | ALT_GR) as i32);
        s.set_corner("nowhere", "lock-screen", 0);
        assert_eq!(s.binding(HotCorner::BottomRight).modifiers, CONTROL);
    }
    let s = HotCornerSettings::new(Some(file.clone()));
    assert_eq!(s.binding(HotCorner::TopLeft).action, Some(ToggleOverview));
    assert_eq!(
        s.binding(HotCorner::BottomRight),
        HotCornerBinding {
            action: Some(LockScreen),
            modifiers: CONTROL
        }
    );
    s.set_corner("top-left", "no-such-action", 0);
    assert!(s.binding(HotCorner::TopLeft).action.is_none());
    let raw = Settings::new(file.clone());
    assert!(!raw.contains("HotCorners/TopLeft"));
    assert_eq!(
        raw.string_value("HotCorners/BottomRight", ""),
        "lock-screen"
    );
    std::fs::remove_file(file).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
#[test]
fn real_input_manager_and_window_manager_drive_the_runtime() {
    use lawn_compositor::{
        compositor::fence_watch::SurfaceDispatcher,
        core::main_loop::MainLoop,
        input::{input_manager::InputManager, seat::Seat},
        scene::{node::Node, scene::Scene},
        wm::window_manager::WindowManager,
    };
    use lawn_toolkit::base::geometry::Size;
    let ev = MainLoop::new().unwrap();
    let scene = Scene::default();
    let node = scene.root().add_child(Node::new("surfaces")).unwrap();
    let dispatcher = node
        .with(|n| SurfaceDispatcher::with_surface_container(ev.event_loop().clone(), n))
        .unwrap();
    let seat = Seat::new();
    let input = InputManager::new(seat.clone(), dispatcher.clone(), ev.event_loop().clone());
    let wm = WindowManager::new(dispatcher.clone(), ev.event_loop().clone(), Some(seat));
    let file = std::env::temp_dir().join(format!("lawn-hot-runtime-{}.conf", std::process::id()));
    let settings = HotCornerSettings::new(Some(file.clone()));
    settings.set_corner("bottom-right", "toggle-overview", 0);
    let actions = Rc::new(RefCell::new(Vec::new()));
    let act = actions.clone();
    dispatcher
        .mutate(|t| {
            wm.set_output_bounds(t, left());
            input.set_bounds(t, Size::new(1000, 800));
        })
        .unwrap();
    let runtime = HotCornerRuntime::attach(&settings, &input, &wm, move |a| {
        act.borrow_mut().push(a);
        true
    });
    assert!(
        runtime
            .controller
            .corners()
            .contains(&(HotCorner::BottomRight, Point::new(999, 799)))
    );
    dispatcher
        .mutate(|t| input.on_pointer_motion_logical(t, 1, PointF::new(999., 799.)))
        .unwrap();
    assert_eq!(*actions.borrow(), [ToggleOverview]);
    settings.set_corner("bottom-right", "toggle-show-desktop", 0);
    let r = Rect::new(0, 0, 150, 88);
    dispatcher
        .mutate(|t| {
            wm.set_output_bounds(t, r);
            input.set_bounds(t, Size::new(150, 88));
            input.on_pointer_motion_logical(t, 2, PointF::new(40., 40.));
            input.on_pointer_motion_logical(t, 3, PointF::new(149., 87.));
        })
        .unwrap();
    assert_eq!(*actions.borrow(), [ToggleOverview, ToggleShowDesktop]);
    drop(runtime);
    dispatcher
        .mutate(|t| {
            input.on_pointer_motion_logical(t, 4, PointF::new(40., 40.));
            input.on_pointer_motion_logical(t, 5, PointF::new(149., 87.));
        })
        .unwrap();
    assert_eq!(actions.borrow().len(), 2);
    std::fs::remove_file(file).unwrap();
}
#[test]
fn hot_corner_wm_action_runs_before_pointer_sink_with_live_tree() {
    use lawn_compositor::{
        accelerators::{
            configuration::AcceleratorConfiguration,
            controller::{AcceleratorController, CommandContext},
        },
        compositor::fence_watch::SurfaceDispatcher,
        core::main_loop::MainLoop,
        input::{event_sink::EventSink, input_manager::InputManager, seat::Seat},
        scene::scene::Scene,
        wm::window_manager::{WindowInit, WindowManager},
    };
    use lawn_toolkit::base::geometry::Size;
    struct Next(Rc<WindowManager>, Rc<std::cell::Cell<bool>>);
    impl EventSink for Next {
        fn on_pointer_motion(&self, _: i64, _: PointF) -> bool {
            self.1.set(self.0.show_desktop().is_active());
            false
        }
    }
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let d = SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    let wm = WindowManager::new(d.clone(), main.event_loop().clone(), Some(seat.clone()));
    let input = InputManager::new(seat, d.clone(), main.event_loop().clone());
    d.mutate(|t| {
        wm.set_output_bounds(t, left());
        input.set_bounds(t, Size::new(1000, 800));
        let root = t.create_surface();
        wm.create_window(
            t,
            Some(root),
            WindowInit {
                requested_size: Size::new(200, 100),
                ..Default::default()
            },
        )
        .unwrap();
    })
    .unwrap();
    let path = std::env::temp_dir().join(format!("lawn-tree-corner-{}.conf", std::process::id()));
    let set = HotCornerSettings::new(Some(path.clone()));
    set.set_corner("bottom-right", "toggle-show-desktop", 0);
    let cfg = Rc::new(RefCell::new(AcceleratorConfiguration::new(Some(
        path.clone(),
    ))));
    let c = AcceleratorController::new(
        cfg,
        CommandContext {
            manager: Some(wm.clone()),
            ..Default::default()
        },
    );
    let _runtime = HotCornerRuntime::attach_in_tree(&set, &input, &wm, move |t, a| {
        c.perform_without_key(t, a)
    });
    let seen = Rc::new(std::cell::Cell::new(false));
    let next: Rc<dyn EventSink> = Rc::new(Next(wm.clone(), seen.clone()));
    input.set_event_sink(Some(&next));
    d.mutate(|t| input.on_pointer_motion_logical(t, 17, PointF::new(999., 799.)))
        .unwrap();
    assert!(wm.show_desktop().is_active());
    assert!(seen.get());
    std::fs::remove_file(path).unwrap();
}
