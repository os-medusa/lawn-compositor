// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    input::{
        evdev_codes::BTN_LEFT, event_sink::EventSink, input_manager::InputManager, seat::Seat,
        types::KeyboardModifierLayout,
    },
    scene::scene::Scene,
    wm::{
        demo_controller::DemoController,
        types::{ResizeEdge, WindowStateType},
        window::Window,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::geometry::{Point, PointF, Rect, Size};
use std::{
    rc::Rc,
    time::{Duration, Instant},
};
struct F {
    main: MainLoop,
    _scene: Scene,
    t: SurfaceDispatcher,
    m: Rc<WindowManager>,
    i: Rc<InputManager>,
    d: Rc<DemoController>,
}
impl F {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let size = Size::new(1400, 1000);
        scene.set_size(size);
        let t = SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let m = WindowManager::new(t.clone(), main.event_loop().clone(), Some(seat.clone()));
        let i = InputManager::new(seat, t.clone(), main.event_loop().clone());
        let sink: Rc<dyn EventSink> = m.clone();
        i.set_event_sink(Some(&sink));
        t.mutate(|tree| {
            m.set_output_bounds(tree, Rect::from(size));
            i.set_bounds(tree, size);
        })
        .unwrap();
        let d = DemoController::new(&m, &i, main.event_loop());
        Self {
            main,
            _scene: scene,
            t,
            m,
            i,
            d,
        }
    }
    fn window(&self, x: i32) -> Rc<Window> {
        self.t
            .mutate(|t| {
                let id = t.create_surface();
                let w = self
                    .m
                    .create_window(
                        t,
                        Some(id),
                        WindowInit {
                            requested_size: Size::new(300, 240),
                            origin: Point::new(x, 100),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                w.set_bounds(t, Rect::new(x, 100, 300, 240));
                self.m.activation().activate(t, Some(&w));
                w
            })
            .unwrap()
    }
    fn key(&self, code: u32) {
        self.t
            .mutate(|t| {
                self.i.on_key(t, 1, code, true, KeyboardModifierLayout::Pc);
                self.i.on_key(t, 2, code, false, KeyboardModifierLayout::Pc);
            })
            .unwrap()
    }
    fn wait(&self, p: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(3);
        while !p() {
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
#[test]
fn development_keys_only_when_owner_installs_and_target_actual_manager() {
    let f = F::new();
    let a = f.window(100);
    let b = f.window(550);
    f.key(59);
    assert_eq!(b.state_type(), WindowStateType::Normal, "not installed");
    f.d.install();
    f.key(59);
    assert_eq!(b.state_type(), WindowStateType::Maximized);
    f.key(60);
    assert_eq!(b.state_type(), WindowStateType::Normal);
    f.key(61);
    assert_eq!(b.state_type(), WindowStateType::Minimized);
    f.key(62);
    assert_eq!(b.state_type(), WindowStateType::Normal);
    f.t.mutate(|t| f.m.activation().activate(t, Some(&b)))
        .unwrap();
    f.key(63);
    assert_eq!(b.state_type(), WindowStateType::Fullscreen);
    f.key(63);
    assert_eq!(b.state_type(), WindowStateType::Normal);
    f.t.mutate(|t| f.i.warp_pointer(t, PointF::new(560., 120.)))
        .unwrap();
    f.key(64);
    assert!(f.m.event_handler().is_dragging());
    f.t.mutate(|t| {
        f.i.on_pointer_motion_absolute(t, 3, PointF::new(610., 160.));
        f.i.on_pointer_button(t, 4, BTN_LEFT, true);
        f.i.on_pointer_button(t, 5, BTN_LEFT, false);
    })
    .unwrap();
    assert!(!f.m.event_handler().is_dragging());
    f.key(65);
    assert_eq!(f.m.event_handler().dragged_edge(), ResizeEdge::BottomRight);
    f.t.mutate(|t| {
        f.i.on_pointer_motion_absolute(t, 6, PointF::new(650., 190.));
        f.i.on_pointer_button(t, 7, BTN_LEFT, true);
        f.i.on_pointer_button(t, 8, BTN_LEFT, false);
    })
    .unwrap();
    f.key(66);
    assert_eq!(b.transient_parent().unwrap().id(), a.id());
    f.key(66);
    assert!(b.transient_parent().is_none());
    f.key(67);
    assert_eq!(f.m.activation().active_window().unwrap().id(), a.id());
}
#[test]
fn twenty_timed_steps_wait_for_windows_and_use_real_input_wm() {
    let f = F::new();
    f.d.install();
    f.d.start_script(2);
    for _ in 0..5 {
        std::thread::sleep(Duration::from_millis(2));
        f.main.event_loop().dispatch().unwrap();
    }
    assert_eq!(f.d.script_steps_completed(), 0);
    let a = f.window(100);
    let b = f.window(620);
    f.wait(|| f.d.script_steps_completed() >= 1);
    let target = f.m.activation().active_window().unwrap();
    let old = target.bounds();
    f.wait(|| f.d.script_steps_completed() >= 6);
    assert_ne!(target.bounds().top_left(), old.top_left());
    f.wait(|| f.d.script_steps_completed() >= 11);
    assert_ne!(target.bounds().size(), old.size());
    f.wait(|| f.d.script_steps_completed() >= 12);
    assert_eq!(target.state_type(), WindowStateType::Maximized);
    f.wait(|| f.d.script_steps_completed() >= 14);
    assert_eq!(target.state_type(), WindowStateType::Fullscreen);
    f.wait(|| !f.d.is_script_running());
    assert_eq!(f.d.script_steps_completed(), 20);
    assert!(!a.state().is_minimized() && !b.state().is_minimized());
    assert!(a.transient_parent().is_none() && b.transient_parent().is_none());
    assert!(!f.m.event_handler().is_dragging());
}
#[test]
fn demo_script_revalidates_target_destroyed_mid_run() {
    let f = F::new();
    f.d.install();
    let a = f.window(100);
    let b = f.window(620);
    f.d.start_script(2);
    f.wait(|| f.d.script_steps_completed() >= 1);
    let target = f.m.activation().active_window().unwrap();
    f.t.mutate(|t| f.m.destroy_window(t, &target)).unwrap();
    f.wait(|| !f.d.is_script_running());
    assert_eq!(f.d.script_steps_completed(), 20);
    assert_eq!(f.m.windows().len(), 1);
    let left = f.m.windows().pop().unwrap();
    assert!(left.id() == a.id() || left.id() == b.id());
    assert!(!left.is_retired());
}
