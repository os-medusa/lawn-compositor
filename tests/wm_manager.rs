// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Original tests/wm_test.cpp scenarios with actual WindowManager, Seat,
// SurfaceHierarchy and native scene. Multi-output/desk/input integration
// is intentionally not exercised by these single-output tests.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::{node::NodeRef, scene::Scene},
    wm::{
        types::{ScreenEdge, WindowRole, WindowType},
        window::Window,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::geometry::{Point, Rect, Size};
use std::rc::Rc;

struct Fixture {
    _main: MainLoop,
    dispatcher: SurfaceDispatcher,
    scene: Scene,
    seat: Rc<Seat>,
    manager: Rc<WindowManager>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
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
            scene,
            seat,
            manager,
        }
    }
    fn window(&self, init: WindowInit) -> Rc<Window> {
        self.dispatcher
            .mutate(|t| {
                let id = t.create_surface();
                self.manager.create_window(t, Some(id), init).unwrap()
            })
            .unwrap()
    }
    fn edit(&self, f: impl FnOnce(&mut SurfaceHierarchy)) {
        self.dispatcher.mutate(f).unwrap();
    }
    fn order(&self) -> Vec<u64> {
        self.manager.windows().iter().map(|w| w.id()).collect()
    }
    fn nodes(&self) -> Vec<NodeRef> {
        self.scene.root().children()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.dispatcher
            .mutate(|t| self.manager.shutdown(t))
            .unwrap();
    }
}
fn init(w: i32, h: i32) -> WindowInit {
    WindowInit {
        requested_size: Size::new(w, h),
        ..Default::default()
    }
}
#[test]
fn actual_manager_centering_cascade_transient_and_workarea() {
    let f = Fixture::new();
    let a = f.window(WindowInit {
        application_id: "app".into(),
        position_managed: true,
        ..init(300, 200)
    });
    assert_eq!(a.bounds(), Rect::new(350, 300, 300, 200));
    let b = f.window(WindowInit {
        application_id: "app".into(),
        position_managed: true,
        ..init(300, 200)
    });
    assert_eq!(b.bounds(), Rect::new(382, 332, 300, 200));
    let c = f.window(WindowInit {
        transient_parent: Some(a.clone()),
        ..init(200, 100)
    });
    assert_eq!(c.bounds(), Rect::new(400, 350, 200, 100));
    let d = f.window(init(2000, 2000));
    assert_eq!(d.bounds(), Rect::new(0, 0, 1000, 800));
    f.edit(|t| {
        f.manager
            .set_exclusive_zone(t, 1, ScreenEdge::Bottom, 80, "", false);
        assert_eq!(f.manager.work_area(), Rect::new(0, 0, 1000, 720));
        a.maximize(t);
        assert_eq!(a.bounds(), Rect::new(0, 0, 1000, 720));
        f.manager.set_output_bounds(t, Rect::new(0, 0, 640, 480));
        assert_eq!(a.bounds(), Rect::new(0, 0, 640, 400));
    });
}
#[test]
fn actual_manager_activation_seat_focus_and_surface_owned_destruction() {
    let f = Fixture::new();
    let a = f.window(init(300, 200));
    let b = f.window(init(300, 200));
    let root = a.root_surface().unwrap();
    let broot = b.root_surface().unwrap();
    f.edit(|t| {
        a.activate(t);
        assert_eq!(f.seat.focused_surface(), Some(root));
        assert!(a.is_active());
        b.activate(t);
        assert_eq!(f.seat.focused_surface(), Some(broot));
        assert!(b.is_active() && !a.is_active());
        b.minimize(t);
        assert_eq!(f.seat.focused_surface(), Some(root));
        t.destroy_surface(root);
        assert!(a.is_retired());
        assert!(f.manager.window_by_id(a.id()).is_none());
        assert_eq!(f.seat.focused_surface(), None);
        b.restore(t);
        b.activate(t);
        assert_eq!(f.seat.focused_surface(), Some(broot));
        t.destroy_surface(broot);
        assert!(b.is_retired());
        assert!(f.manager.windows().is_empty());
        assert_eq!(f.seat.focused_surface(), None);
    });
}
#[test]
fn actual_scene_restack_preserves_closing_slots_and_panel_popup_order() {
    let f = Fixture::new();
    let a = f.window(init(300, 200));
    let b = f.window(init(300, 200));
    let panel = f.window(init(1000, 30));
    let dock = f.window(init(80, 700));
    f.edit(|t| {
        panel.set_role(t, WindowRole::Panel);
        dock.set_role(t, WindowRole::Dock);
    });
    let popup = f.window(WindowInit {
        kind: WindowType::Popup,
        transient_parent: Some(panel.clone()),
        origin: Point::new(100, 40),
        ..init(200, 300)
    });
    let sub = f.window(WindowInit {
        kind: WindowType::Popup,
        transient_parent: Some(popup.clone()),
        ..init(200, 300)
    });
    f.edit(|t| popup.set_under_panel(t, true));
    assert_eq!(
        f.order(),
        vec![a.id(), b.id(), popup.id(), sub.id(), panel.id(), dock.id()]
    );
    assert_eq!(
        f.nodes(),
        [
            a.node().unwrap(),
            b.node().unwrap(),
            popup.node().unwrap(),
            sub.node().unwrap(),
            panel.node().unwrap(),
            dock.node().unwrap()
        ]
    );
    f.edit(|t| popup.set_under_panel(t, false));
    assert_eq!(
        f.order(),
        vec![a.id(), b.id(), panel.id(), dock.id(), popup.id(), sub.id()]
    );
    let old = a.node().unwrap();
    f.edit(|t| {
        f.manager.destroy_window(t, &a);
        b.activate(t);
    });
    assert!(f.nodes().contains(&old));
    assert_eq!(f.nodes().iter().position(|n| *n == old), Some(0));
}
#[test]
fn source_remembered_position_and_resize_center() {
    let f = Fixture::new();
    let a = f
        .dispatcher
        .mutate(|t| {
            let id = t.create_surface();
            t.surface_mut(id).unwrap().set_restore_id("window".into());
            let w = f
                .manager
                .create_window(
                    t,
                    Some(id),
                    WindowInit {
                        application_id: "app".into(),
                        position_managed: true,
                        ..init(300, 200)
                    },
                )
                .unwrap();
            w.set_bounds(t, Rect::new(110, 120, 300, 200));
            f.manager.destroy_window(t, &w);
            let id = t.create_surface();
            t.surface_mut(id).unwrap().set_restore_id("window".into());
            t.surface_mut(id)
                .unwrap()
                .set_resize_anchor(lawn_compositor::compositor::surface::ResizeAnchor::Center);
            f.manager
                .create_window(
                    t,
                    Some(id),
                    WindowInit {
                        application_id: "app".into(),
                        position_managed: true,
                        ..init(200, 100)
                    },
                )
                .unwrap()
        })
        .unwrap();
    assert_eq!(a.bounds(), Rect::new(160, 170, 200, 100));
}
#[test]
fn actual_subsurface_and_auxiliary_owner_lookup_and_scene_slot() {
    let f = Fixture::new();
    let a = f.window(init(300, 200));
    let b = f.window(init(300, 200));
    f.edit(|t| {
        let root = a.root_surface().unwrap();
        let child = t.create_surface();
        t.create_subsurface(child, root).unwrap();
        assert_eq!(f.manager.window_for_surface(t, child).unwrap().id(), a.id());
        let auxiliary = t.create_surface();
        assert!(f.manager.window_for_surface(t, auxiliary).is_none());
        f.manager.set_auxiliary_surface(t, auxiliary, Some(&a));
        assert_eq!(
            f.manager.window_for_surface(t, auxiliary).unwrap().id(),
            a.id()
        );
        let auxnode = t.surface_node(auxiliary).unwrap();
        let nodes = f.nodes();
        assert_eq!(
            nodes,
            [a.node().unwrap(), auxnode.clone(), b.node().unwrap()]
        );
        a.activate(t);
        assert_eq!(
            f.nodes(),
            [b.node().unwrap(), a.node().unwrap(), auxnode.clone()]
        );
        f.manager.clear_surface_owner(t, auxiliary);
        assert!(f.manager.window_for_surface(t, auxiliary).is_none());
        assert_eq!(f.nodes(), [b.node().unwrap(), a.node().unwrap(), auxnode]);
    });
}
