// Copyright 2019 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in LICENSE.chromium and LICENSE.
// Port of Cutefish tests/desks_test.cpp; no screenshotter in this fixture.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher, shm_pool::ShmPool, sub_surface::SurfaceHierarchy,
        surface::SurfaceBuffer,
    },
    core::main_loop::MainLoop,
    input::seat::Seat,
    render::texture::PixelFormat,
    scene::scene::Scene,
    wm::{
        desks::{
            Desk, DesksCreationRemovalSource::*, DesksObserver, DesksSwitchSource::*,
            desk_preferences::DeskPreferences,
        },
        types::WindowRole,
        window::Window,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::geometry::{Point, Rect, Size};
use std::{cell::RefCell, fs::File, rc::Rc};
struct Fixture {
    _main: MainLoop,
    _scene: Scene,
    tree: SurfaceDispatcher,
    m: Rc<WindowManager>,
    pool: Rc<ShmPool>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let output = Rect::new(0, 0, 1000, 800);
        scene.set_size(output.size());
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let m = WindowManager::new(tree.clone(), main.event_loop().clone(), Some(Seat::new()));
        tree.mutate(|t| m.set_output_bounds(t, output)).unwrap();
        let file = File::from(
            rustix::fs::memfd_create("desks-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
        );
        file.set_len(1 << 20).unwrap();
        let pool = ShmPool::create(file.into(), 1 << 20).unwrap();
        Self {
            _main: main,
            _scene: scene,
            tree,
            m,
            pool,
        }
    }
    fn edit<R>(&self, f: impl FnOnce(&mut SurfaceHierarchy) -> R) -> R {
        self.tree.mutate(f).unwrap()
    }
    fn window(&self) -> Rc<Window> {
        self.make(None, true)
    }
    fn make(&self, parent: Option<Rc<Window>>, activate: bool) -> Rc<Window> {
        let size = Size::new(300, 200);
        let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
            self.pool
                .create_buffer(size, 0, size.width * 4, PixelFormat::Bgrx8888)
                .unwrap(),
        );
        self.edit(|t| {
            let id = t.create_surface();
            t.surface_mut(id)
                .unwrap()
                .attach(Some(&buffer), Point::default());
            t.commit(id);
            let w = self
                .m
                .create_window(
                    t,
                    Some(id),
                    WindowInit {
                        requested_size: size,
                        application_id: "app".into(),
                        transient_parent: parent,
                        ..Default::default()
                    },
                )
                .unwrap();
            if activate {
                self.m.activation().activate(t, Some(&w));
            }
            w
        })
    }
    fn d(&self, i: i32) -> Rc<Desk> {
        self.m.desks().desk_at(i).unwrap()
    }
    fn add(&self, n: usize) {
        for _ in 0..n {
            self.m.desks().new_desk(Keyboard, "").unwrap();
        }
    }
    fn activate(&self, i: i32) {
        self.edit(|t| {
            self.m
                .desks()
                .activate_desk(t, &self.d(i), DeskSwitchShortcut)
        });
    }
    fn active(&self) -> Option<u64> {
        self.m.activation().active_window().map(|w| w.id())
    }
    fn desk(&self, w: &Window) -> Option<i32> {
        self.m
            .desks()
            .desk_of(w)
            .map(|d| self.m.desks().desk_index(&d))
    }
    fn remove(&self, i: i32) {
        self.edit(|t| self.m.desks().remove_desk(t, &self.d(i), Keyboard));
    }
    fn send(&self, w: &Window, i: i32) {
        self.edit(|t| self.m.desks().send_to_desk_at_index(t, w, i));
    }
}
#[derive(Default)]
struct Observer(RefCell<Vec<String>>);
impl DesksObserver for Observer {
    fn on_desk_reordered(&self, a: i32, b: i32) {
        self.0.borrow_mut().push(format!("reorder:{a}->{b}"));
    }
    fn on_desk_name_changed(&self, d: &Desk) {
        self.0.borrow_mut().push(format!("name:{}", d.name()));
    }
    fn on_desk_added(&self, d: &Desk) {
        self.0.borrow_mut().push(format!("added:{}", d.name()));
    }
    fn on_desk_switch_animation_launching(&self) {
        self.0.borrow_mut().push("launch".into())
    }
    fn on_desk_switch_animation_finished(&self) {
        self.0.borrow_mut().push("finished".into())
    }
    fn on_desk_activation_changed(&self, _: &Desk, _: &Desk) {
        self.0.borrow_mut().push("activated".into())
    }
}
#[test]
fn one_active_and_at_most_eight() {
    let f = Fixture::new();
    let d = f.m.desks();
    assert_eq!(d.desks().len(), 1);
    assert!(!d.can_remove_desks());
    f.add(7);
    assert!(!d.can_create_desks());
    assert!(d.new_desk(Api, "").is_none());
    assert!(f.d(0).is_active());
    assert!(!f.d(1).is_active());
    assert_ne!(f.d(0).id(), f.d(1).id());
    assert!(Rc::ptr_eq(&f.d(3), &d.desk_by_id(f.d(3).id()).unwrap()));
}
#[test]
fn reorder_keeps_windows_and_active_identity() {
    let f = Fixture::new();
    let w = f.window();
    f.add(2);
    let ids = [f.d(0).id(), f.d(1).id(), f.d(2).id()];
    let d = f.m.desks();
    let o = Rc::new(Observer::default());
    let obs: Rc<dyn DesksObserver> = o.clone();
    d.add_observer(&obs);
    d.reorder_desk(0, 2);
    assert_eq!(
        d.desks().iter().map(|d| d.id()).collect::<Vec<_>>(),
        [ids[1], ids[2], ids[0]]
    );
    assert_eq!(f.desk(&w), Some(2));
    assert!(w.is_visible());
    assert_eq!(d.active_desk_index(), 2);
    for (a, b) in [(1, 1), (0, 3), (-1, 0)] {
        d.reorder_desk(a, b);
    }
    assert_eq!(*o.0.borrow(), ["reorder:0->2"]);
    d.remove_observer(&obs);
}
#[test]
fn new_windows_go_to_active_desk_and_leave_screen_with_it() {
    let f = Fixture::new();
    f.add(1);
    let w = f.window();
    assert_eq!(f.desk(&w), Some(0));
    f.activate(1);
    assert!(w.is_desk_hidden() && !w.is_visible() && w.target_visibility());
    assert!(!w.is_hidden() && !w.state().is_minimized());
    assert!(!w.node().unwrap().with(|n| n.is_visible()).unwrap());
    assert!(f.edit(|t| t.is_hidden(w.root_surface().unwrap())));
    assert_eq!(f.active(), None);
    let second = f.window();
    assert_eq!(f.desk(&second), Some(1));
    f.activate(0);
    assert!(w.is_visible() && !second.is_visible());
    assert_eq!(f.active(), Some(w.id()));
}
#[test]
fn activating_a_window_on_another_desk_switches_to_it() {
    let f = Fixture::new();
    f.add(1);
    let a = f.window();
    f.activate(1);
    let b = f.window();
    assert_eq!(f.active(), Some(b.id()));
    f.edit(|t| f.m.activation().activate(t, Some(&a)));
    assert_eq!(f.active(), Some(a.id()));
    assert!(f.d(0).is_active() && a.is_visible() && !b.is_visible() && !b.is_active());
}
#[test]
fn switcher_lists_windows_on_every_desk() {
    let f = Fixture::new();
    f.add(1);
    let a = f.window();
    f.activate(1);
    let b = f.window();
    let cycle = f.edit(|t| f.m.mru_tracker().build_window_list_for_cycling(t));
    assert_eq!(
        cycle.iter().map(|w| w.id()).collect::<Vec<_>>(),
        [b.id(), a.id()]
    );
}
#[test]
fn next_activation_stays_on_active_desk() {
    let f = Fixture::new();
    f.add(1);
    let a = f.window();
    f.activate(1);
    let b = f.window();
    f.edit(|t| f.m.destroy_window(t, &b));
    assert!(f.d(1).is_active() && !a.is_visible());
    assert_eq!(f.active(), None);
}
#[test]
fn dialogs_go_where_parents_are() {
    let f = Fixture::new();
    f.add(1);
    let p = f.window();
    f.activate(1);
    let c = f.make(Some(p.clone()), false);
    assert_eq!(f.desk(&c), Some(0));
    assert!(!c.is_visible() && f.d(1).is_active());
    f.activate(0);
    assert!(c.is_visible());
    f.send(&p, 1);
    assert_eq!(f.desk(&c), Some(1));
    assert!(!c.is_visible() && !p.is_visible());
    f.edit(|t| f.m.destroy_window(t, &p));
    assert_eq!(f.desk(&c), Some(1));
    assert!(!c.is_visible());
}
#[test]
fn sending_a_window_keeps_user_here() {
    let f = Fixture::new();
    f.add(2);
    let stays = f.window();
    let sent = f.window();
    assert_eq!(f.active(), Some(sent.id()));
    f.send(&sent, 2);
    assert!(f.d(0).is_active() && !sent.is_visible());
    assert_eq!(f.desk(&sent), Some(2));
    assert_eq!(f.active(), Some(stays.id()));
    f.edit(|t| stays.minimize(t));
    f.send(&stays, 2);
    assert!(!stays.state().is_minimized());
    f.activate(2);
    assert!(stays.is_visible());
    assert_eq!(f.m.windows().last().unwrap().id(), stays.id());
}
#[test]
fn removing_a_desk_hands_windows_to_active_desk() {
    let f = Fixture::new();
    f.add(2);
    let left = f.window();
    f.activate(1);
    let removed = f.window();
    f.activate(0);
    f.remove(1);
    assert_eq!(f.m.desks().desks().len(), 2);
    assert_eq!(f.desk(&removed), Some(0));
    assert!(removed.is_visible());
    assert_eq!(f.active(), Some(left.id()));
    let stack = f.m.windows();
    assert_eq!(
        stack.iter().map(|w| w.id()).collect::<Vec<_>>(),
        [removed.id(), left.id()]
    );
    assert_eq!(
        f.edit(|t| f
            .m
            .mru_tracker()
            .build_mru_window_list(t)
            .last()
            .unwrap()
            .id()),
        removed.id()
    );
}
#[test]
fn removing_active_goes_left_or_right_from_first() {
    let f = Fixture::new();
    f.add(2);
    let a = f.window();
    f.activate(1);
    let b = f.window();
    f.remove(1);
    assert!(f.d(0).is_active() && a.is_visible() && b.is_visible());
    f.remove(0);
    assert_eq!(f.m.desks().desks().len(), 1);
    assert!(f.d(0).is_active() && a.is_visible() && b.is_visible());
    assert_eq!(f.desk(&a), Some(0));
    assert_eq!(f.desk(&b), Some(0));
}
#[test]
fn pinned_and_floating_windows_remain_visible() {
    let f = Fixture::new();
    f.add(1);
    let p = f.window();
    f.edit(|t| f.m.desks().set_visible_on_all_desks(t, &p, true));
    assert_eq!(f.desk(&p), None);
    f.activate(1);
    assert!(p.is_visible());
    f.edit(|t| f.m.desks().set_visible_on_all_desks(t, &p, false));
    assert_eq!(f.desk(&p), Some(1));
    let floating = f.window();
    f.edit(|t| floating.set_always_on_top(t, true));
    assert_eq!(f.desk(&floating), None);
    f.activate(0);
    assert!(floating.is_visible() && !p.is_visible());
    f.edit(|t| floating.set_always_on_top(t, false));
    assert_eq!(f.desk(&floating), Some(0));
}
#[test]
fn shell_windows_are_on_no_desk() {
    let f = Fixture::new();
    f.add(1);
    let w = f.window();
    f.edit(|t| w.set_role(t, WindowRole::Dock));
    assert_eq!(f.desk(&w), None);
    f.activate(1);
    assert!(w.is_visible());
}
#[test]
fn minimized_and_hidden_keep_their_state() {
    let f = Fixture::new();
    f.add(1);
    let a = f.window();
    let b = f.window();
    f.edit(|t| {
        a.minimize(t);
        b.set_hidden(t, true);
    });
    f.activate(1);
    f.activate(0);
    assert!(a.state().is_minimized() && !a.is_visible());
    assert!(b.is_hidden() && !b.is_visible());
    assert_eq!(f.active(), None);
}
#[test]
fn desk_names_and_observer_order() {
    let f = Fixture::new();
    let o = Rc::new(Observer::default());
    let obs: Rc<dyn DesksObserver> = o.clone();
    let d = f.m.desks();
    d.add_observer(&obs);
    let desk = f.d(0);
    assert!(desk.name().is_empty());
    d.set_desk_name(&desk, " Work ");
    assert_eq!(desk.name(), "Work");
    assert!(desk.is_name_set_by_user());
    d.set_desk_name(&desk, "");
    assert!(!desk.is_name_set_by_user());
    assert_eq!(d.new_desk(Api, "Play").unwrap().name(), "Play");
    assert_eq!(*o.0.borrow(), ["name:Work", "name:", "added:", "name:Play"]);
    d.remove_observer(&obs);
}
#[test]
fn no_screenshots_switches_immediately() {
    let f = Fixture::new();
    f.add(1);
    let o = Rc::new(Observer::default());
    let obs: Rc<dyn DesksObserver> = o.clone();
    f.m.desks().add_observer(&obs);
    f.activate(1);
    assert!(f.d(1).is_active() && !f.m.desks().are_desks_being_modified());
    assert_eq!(*o.0.borrow(), ["launch", "finished", "activated"]);
}
#[test]
fn preferences_persist_across_sessions() {
    let dir = std::env::temp_dir().join(format!(
        "lawn-desks-{}",
        lawn_toolkit::base::uuid::Uuid::generate()
    ));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("compositor.conf");
    {
        let f = Fixture::new();
        let _p = f.edit(|t| DeskPreferences::with_file(t, f.m.desks(), &path));
        f.add(2);
        f.m.desks().set_desk_name(&f.d(2), "Music");
        f.activate(1);
    }
    {
        let f = Fixture::new();
        let _p = f.edit(|t| DeskPreferences::with_file(t, f.m.desks(), &path));
        assert_eq!(f.m.desks().desks().len(), 3);
        assert_eq!(f.m.desks().active_desk_index(), 1);
        assert!(f.d(0).name().is_empty());
        assert_eq!(f.d(2).name(), "Music");
    }
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
#[test]
fn cycling_keeps_parent_of_modal_dialog() {
    let f = Fixture::new();
    let p = f.window();
    let d = f.window();
    f.edit(|t| {
        assert!(d.set_transient_parent(t, Some(&p)));
        d.set_modal(t, true);
    });
    let cycle = f.edit(|t| f.m.mru_tracker().build_window_list_for_cycling(t));
    assert_eq!(cycle.iter().map(|w| w.id()).collect::<Vec<_>>(), [p.id()]);
    assert_eq!(f.m.activation().activatable_for(&p).unwrap().id(), d.id());
}
#[test]
fn drag_carries_window_without_showing_left_window() {
    use lawn_compositor::wm::toplevel_event_handler::DragResult;
    use lawn_toolkit::base::geometry::PointF;
    let f = Fixture::new();
    f.add(1);
    let dragged = f.window();
    let left = f.window();
    f.edit(|t| {
        f.m.activation().activate(t, Some(&dragged));
        assert!(
            f.m.event_handler()
                .begin_move(t, &dragged, PointF::new(150., 10.), None)
        );
    });
    f.activate(1);
    assert_eq!(f.desk(&dragged), Some(1));
    assert!(dragged.is_visible() && !left.is_visible());
    f.edit(|t| f.m.event_handler().complete_drag(t, DragResult::Success));
    assert!(dragged.is_visible());
}
#[test]
fn minimized_window_restored_from_another_desk_is_live() {
    use lawn_compositor::scene::window_animation::{AnimationType, WindowAnimation};
    let f = Fixture::new();
    f.add(1);
    let first = f.window();
    let animation = first
        .node()
        .unwrap()
        .with(|n| n.behavior::<WindowAnimation>())
        .flatten()
        .unwrap();
    f.edit(|t| first.minimize(t));
    assert_eq!(animation.animation_type(), AnimationType::Minimize);
    f.activate(1);
    let _other = f.window();
    f.edit(|t| {
        first.restore(t);
        f.m.activation().activate(t, Some(&first));
    });
    assert!(first.is_visible());
    assert_ne!(animation.animation_type(), AnimationType::Minimize);
    assert!(!animation.is_running() && !animation.is_holding());
}
