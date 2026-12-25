// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Controller-level cases of original accelerator_switching_test.cpp.
// Physical accelerator filtering and the production switcher view are separate.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::scene::Scene,
    wm::{
        types::WindowRole,
        window::Window,
        window_cycle_controller::{
            Direction, SHOW_DELAY_MS, WindowCycleController, WindowCycleView,
        },
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::geometry::{PointF, Rect, Size};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};
use xkbcommon::xkb::keysyms::*;
struct Fixture {
    main: MainLoop,
    _scene: Scene,
    tree: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    seat: Rc<Seat>,
    cycle: Rc<WindowCycleController>,
    closed: Rc<Cell<usize>>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        scene.set_size(Size::new(1000, 800));
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let manager =
            WindowManager::new(tree.clone(), main.event_loop().clone(), Some(seat.clone()));
        tree.mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 1000, 800)))
            .unwrap();
        let cycle = WindowCycleController::new(&manager);
        Self {
            main,
            _scene: scene,
            tree,
            manager,
            seat,
            cycle,
            closed: Rc::new(Cell::new(0)),
        }
    }
    fn edit(&self, f: impl FnOnce(&mut SurfaceHierarchy)) {
        self.tree.mutate(f).unwrap();
    }
    fn window(&self, app: &str, bounds: Rect) -> Rc<Window> {
        let counter = self.closed.clone();
        self.tree
            .mutate(|t| {
                let root = t.create_surface();
                let w = self
                    .manager
                    .create_window(
                        t,
                        Some(root),
                        WindowInit {
                            application_id: app.into(),
                            requested_size: bounds.size(),
                            close_callback: Some(Rc::new(move || counter.set(counter.get() + 1))),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                w.set_bounds(t, bounds);
                w
            })
            .unwrap()
    }
    fn activate(&self, w: &Window) {
        self.edit(|t| self.manager.activation().activate(t, Some(w)));
    }
    fn active(&self) -> u64 {
        self.manager.activation().active_window().unwrap().id()
    }
    fn entries(&self) -> Vec<u64> {
        self.cycle.entries().iter().map(|w| w.id()).collect()
    }
    fn forward(&self) {
        self.edit(|t| self.cycle.handle_cycle_window(t, Direction::Forward));
    }
    fn complete(&self) {
        self.edit(|t| self.cycle.complete_cycling(t));
    }
    fn key(&self, key: u32) {
        self.edit(|t| assert!(self.cycle.on_key(t, key, true)));
    }
    fn move_pointer(&self, location: PointF) {
        self.edit(|t| self.seat.on_pointer_motion(t, 1, location, None));
        self.cycle.on_pointer_motion(location);
    }
    fn destroy(&self, w: &Window) {
        self.edit(|t| self.manager.destroy_window(t, w));
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.edit(|t| {
            self.cycle.cancel_cycling(t);
            self.manager.shutdown(t);
        });
    }
}
fn r(x: i32, y: i32) -> Rect {
    Rect::new(x, y, 300, 200)
}
#[derive(Default)]
struct View {
    calls: RefCell<Vec<String>>,
    entries: RefCell<Vec<u64>>,
    shown: Cell<bool>,
    output: RefCell<String>,
}
impl WindowCycleView for View {
    fn show_window_cycle(&self, entries: &[Rc<Window>], selected: usize, output: &str) {
        self.entries
            .replace(entries.iter().map(|w| w.id()).collect());
        self.shown.set(true);
        self.calls.borrow_mut().push(format!("show {selected}"));
        self.output.replace(output.into());
    }
    fn select_window_cycle_entry(&self, index: usize) {
        self.calls.borrow_mut().push(format!("select {index}"));
    }
    fn hide_window_cycle(&self) {
        self.shown.set(false);
        self.calls.borrow_mut().push("hide".into());
    }
    fn window_cycle_view_contains(&self, location: PointF) -> bool {
        self.shown.get()
            && location.x >= 0.
            && location.x < (100 * self.entries.borrow().len()) as f64
            && location.y >= 600.
            && location.y < 700.
    }
    fn window_cycle_entry_at(&self, location: PointF) -> i32 {
        if self.window_cycle_view_contains(location) {
            (location.x / 100.) as i32
        } else {
            -1
        }
    }
}
fn view(f: &Fixture) -> Rc<View> {
    let view = Rc::new(View::default());
    let native: Rc<dyn WindowCycleView> = view.clone();
    f.cycle.set_view(Some(&native));
    view
}
#[test]
fn source_window_cycle_groups_hidden_applications_and_brings_all_forward() {
    let f = Fixture::new();
    let editor = f.window("editor", r(0, 0));
    let editor2 = f.window("EDITOR", r(50, 50));
    let viewer = f.window("viewer", r(100, 100));
    for w in [&editor2, &editor, &viewer] {
        f.activate(w);
    }
    f.edit(|t| f.manager.hide_application(t, Some(&editor)));
    assert!(editor.is_hidden() && editor2.is_hidden());
    f.forward();
    assert_eq!(f.entries(), [viewer.id(), editor.id()]);
    assert_eq!(f.cycle.selected_index(), 1);
    assert!(editor.is_hidden());
    f.complete();
    assert!(!editor.is_hidden() && !editor2.is_hidden());
    assert_eq!(f.active(), editor.id());
    let order: Vec<_> = f.manager.windows().iter().map(|w| w.id()).collect();
    assert!(
        order.iter().position(|id| *id == viewer.id())
            < order.iter().position(|id| *id == editor2.id())
    );
    assert!(
        order.iter().position(|id| *id == editor2.id())
            < order.iter().position(|id| *id == editor.id())
    );
}
#[test]
fn source_window_cycle_returns_to_modal_and_restores_minimized_target() {
    let f = Fixture::new();
    let parent = f.window("one", r(0, 0));
    let other = f.window("two", r(50, 50));
    let dialog = f.window("one", r(60, 60));
    f.edit(|t| {
        assert!(dialog.set_transient_parent(t, Some(&parent)));
        dialog.set_modal(t, true);
    });
    f.activate(&other);
    f.activate(&dialog);
    f.forward();
    f.complete();
    assert_eq!(f.active(), other.id());
    f.forward();
    f.complete();
    assert_eq!(f.active(), dialog.id());
    let alone = f.window("three", r(80, 80));
    f.edit(|t| alone.minimize(t));
    f.activate(&other);
    f.edit(|t| f.cycle.handle_cycle_window(t, Direction::Backward));
    assert!(f.cycle.is_cycling());
    // Select the minimized group's representative by directional stepping.
    for _ in 0..f.entries().len() {
        if f.entries()[f.cycle.selected_index()] == alone.id() {
            break;
        }
        f.key(KEY_Right);
    }
    assert_eq!(f.entries()[f.cycle.selected_index()], alone.id());
    f.complete();
    assert!(!alone.state().is_minimized());
    assert_eq!(f.active(), alone.id());
}
#[test]
fn source_window_cycle_blocks_drag_and_secure_session_allows_fullscreen() {
    use lawn_compositor::wm::toplevel_event_handler::DragResult;
    use lawn_compositor::{
        compositor::sub_surface::SurfaceId, input::session_gate::SessionGate, scene::node::NodeRef,
    };
    let f = Fixture::new();
    let one = f.window("one", r(0, 0));
    let two = f.window("two", r(50, 50));
    f.activate(&one);
    f.activate(&two);
    f.edit(|t| {
        assert!(
            f.manager
                .event_handler()
                .begin_move(t, &two, PointF::new(100., 60.), None)
        )
    });
    f.forward();
    assert!(!f.cycle.is_cycling());
    f.edit(|t| {
        f.manager
            .event_handler()
            .complete_drag(t, DragResult::Success)
    });
    struct Locked;
    impl SessionGate for Locked {
        fn restricts_input(&self) -> bool {
            true
        }
        fn input_root(&self) -> Option<NodeRef> {
            None
        }
        fn allows_focus(&self, _: Option<SurfaceId>) -> bool {
            false
        }
        fn allows_activation(&self) -> bool {
            false
        }
    }
    f.manager.set_session_gate(Some(Rc::new(Locked)));
    f.forward();
    assert!(!f.cycle.is_cycling());
    f.manager.set_session_gate(None);
    f.edit(|t| two.set_fullscreen(t, true));
    f.forward();
    f.complete();
    assert_eq!(f.active(), one.id());
}
#[test]
fn source_window_cycle_removes_representative_and_last_entry_without_dangling_view() {
    let f = Fixture::new();
    let v = view(&f);
    let a = f.window("a", r(0, 0));
    let a2 = f.window("a", r(50, 50));
    let b = f.window("b", r(100, 100));
    for w in [&a, &a2, &b] {
        f.activate(w);
    }
    f.forward();
    f.cycle.show_view_now_for_testing();
    assert_eq!(f.entries(), [b.id(), a2.id()]);
    f.destroy(&a2);
    assert_eq!(f.entries(), [b.id(), a.id()]);
    assert_eq!(f.cycle.selected_index(), 1);
    f.destroy(&a);
    assert_eq!(f.entries(), [b.id()]);
    assert_eq!(f.cycle.selected_index(), 0);
    assert!(f.cycle.is_cycling());
    f.destroy(&b);
    assert!(!f.cycle.is_cycling());
    assert!(f.entries().is_empty());
    assert!(!v.shown.get());
    assert_eq!(v.calls.borrow().last().unwrap(), "hide");
}
#[test]
fn source_window_cycle_native_timer_delayed_view_selection_and_quick_release() {
    let f = Fixture::new();
    let v = view(&f);
    let a = f.window("a", r(0, 0));
    let b = f.window("b", r(50, 50));
    f.activate(&a);
    f.activate(&b);
    f.forward();
    f.complete();
    assert!(v.calls.borrow().is_empty());
    assert_eq!(f.active(), a.id());
    f.cycle
        .set_output_resolver(Some(Rc::new(|| "eDP-1".into())));
    f.forward();
    assert!(!v.shown.get());
    let start = Instant::now();
    while !v.shown.get() {
        assert!(start.elapsed() < Duration::from_secs(1));
        std::thread::sleep(Duration::from_millis(4));
        f.main.event_loop().dispatch().unwrap();
    }
    assert!(start.elapsed() >= Duration::from_millis(SHOW_DELAY_MS - 15));
    assert_eq!(v.output.borrow().as_str(), "eDP-1");
    f.forward();
    f.complete();
    assert_eq!(*v.calls.borrow(), ["show 1", "select 0", "hide"]);
}
#[test]
fn source_window_cycle_pointer_threshold_outside_and_click_before_view() {
    let f = Fixture::new();
    let _view = view(&f);
    let a = f.window("a", r(0, 0));
    let b = f.window("b", r(400, 0));
    let c = f.window("c", r(0, 300));
    for w in [&a, &b, &c] {
        f.activate(w);
    }
    f.move_pointer(PointF::new(52., 652.));
    f.forward();
    f.cycle.show_view_now_for_testing();
    f.move_pointer(PointF::new(55., 654.));
    assert_eq!(f.cycle.selected_index(), 1);
    f.move_pointer(PointF::new(250., 650.));
    assert_eq!(f.cycle.selected_index(), 2);
    f.move_pointer(PointF::new(450., 50.));
    f.edit(|t| assert!(f.cycle.on_pointer_button_pressed(t, PointF::new(450., 50.))));
    assert!(f.cycle.is_cycling());
    assert_eq!(f.active(), c.id());
    f.move_pointer(PointF::new(150., 650.));
    f.edit(|t| {
        assert!(
            f.cycle
                .on_pointer_button_pressed(t, PointF::new(150., 650.))
        )
    });
    assert!(!f.cycle.is_cycling());
    assert_eq!(f.active(), b.id());
    f.forward();
    f.edit(|t| {
        assert!(
            !f.cycle
                .on_pointer_button_pressed(t, PointF::new(150., 650.))
        )
    });
    assert!(!f.cycle.is_cycling());
}
#[test]
fn source_window_cycle_q_h_direction_escape_and_forward_from_desktop() {
    let f = Fixture::new();
    let a = f.window("editor", r(0, 0));
    let b = f.window("viewer", r(50, 50));
    f.activate(&a);
    f.activate(&b);
    f.forward();
    f.edit(|t| assert!(f.cycle.on_key(t, KEY_h, false)));
    assert!(!a.is_hidden());
    f.key(KEY_h);
    assert!(a.is_hidden());
    assert!(!b.is_hidden());
    f.key(KEY_h);
    assert!(!a.is_hidden());
    f.key(KEY_q);
    assert_eq!(f.closed.get(), 1);
    assert!(f.cycle.is_cycling());
    f.key(KEY_Left);
    assert_eq!(f.cycle.selected_index(), 0);
    f.key(KEY_Right);
    assert_eq!(f.cycle.selected_index(), 1);
    f.destroy(&a);
    assert_eq!(f.entries(), [b.id()]);
    f.key(KEY_Escape);
    assert!(!f.cycle.is_cycling());
    assert_eq!(f.active(), b.id());
    f.edit(|t| assert!(!f.cycle.on_key(t, KEY_h, true)));
    let desktop = f.window("desktop", r(0, 0));
    f.edit(|t| desktop.set_role(t, WindowRole::Desktop));
    f.activate(&desktop);
    f.forward();
    assert_eq!(f.cycle.selected_index(), 0);
    f.complete();
    assert_eq!(f.active(), b.id());
}

#[test]
fn source_window_cycle_replaces_view_and_removes_earlier_group() {
    let f = Fixture::new();
    let first = view(&f);
    let a = f.window("editor", r(0, 0));
    let b = f.window("viewer", r(50, 50));
    f.activate(&a);
    f.activate(&b);
    f.forward();
    f.cycle.show_view_now_for_testing();
    assert_eq!(f.cycle.selected_index(), 1);
    assert!(first.shown.get());
    let second = Rc::new(View::default());
    let as_view: Rc<dyn WindowCycleView> = second.clone();
    f.cycle.set_view(Some(&as_view));
    assert_eq!(*first.calls.borrow(), ["show 1", "hide"]);
    assert_eq!(*second.calls.borrow(), ["show 1"]);
    assert_eq!(second.output.borrow().as_str(), "");
    f.destroy(&b);
    assert_eq!(f.entries(), [a.id()]);
    assert_eq!(f.cycle.selected_index(), 0);
    assert_eq!(*second.calls.borrow(), ["show 1", "show 0"]);
    f.complete();
    assert_eq!(f.active(), a.id());
    assert_eq!(*second.calls.borrow(), ["show 1", "show 0", "hide"]);
}
