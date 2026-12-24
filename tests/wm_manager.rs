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

#[allow(unsafe_code)]
fn shell_test_buffer(size: Size) -> Rc<dyn lawn_compositor::compositor::surface::SurfaceBuffer> {
    use lawn_compositor::{compositor::shm_pool::ShmPool, render::texture::PixelFormat};
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"lawn-sheet-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    let bytes = size.width * size.height * 4;
    file.set_len(bytes as u64).unwrap();
    let pool = ShmPool::create(file.into(), bytes).unwrap();
    Rc::new(
        pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
            .unwrap(),
    )
}
#[test]
fn source_sheet_follows_parent_presented_geometry_and_visibility() {
    use lawn_compositor::wm::window_manager::ShellWindowMetadata;
    let f = Fixture::new();
    let parent = f.window(init(400, 300));
    let other = f.window(init(300, 200));
    let original = shell_test_buffer(Size::new(400, 300));
    let resized = shell_test_buffer(Size::new(500, 300));
    f.edit(|t| {
        parent.set_bounds(t, Rect::new(100, 100, 400, 300));
        let root = parent.root_surface().unwrap();
        t.surface_mut(root)
            .unwrap()
            .attach(Some(&original), Point::default());
        t.commit(root);
        let surface = t.create_surface();
        f.manager.set_shell_metadata(
            t,
            surface,
            ShellWindowMetadata {
                role: WindowRole::Sheet,
                parent_window: parent.id(),
                ..Default::default()
            },
        );
        let sheet = f
            .manager
            .create_window(t, Some(surface), init(200, 80))
            .unwrap();
        assert_eq!(sheet.transient_parent().unwrap().id(), parent.id());
        assert_eq!(
            lawn_compositor::wm::window_modality_controller::modal_transient(&parent)
                .unwrap()
                .id(),
            sheet.id()
        );
        assert_eq!(sheet.bounds(), Rect::new(200, 210, 200, 80));
        parent.set_bounds(t, Rect::new(300, 200, 500, 300));
        assert_eq!(sheet.bounds(), Rect::new(400, 310, 200, 80));
        t.surface_mut(root)
            .unwrap()
            .attach(Some(&resized), Point::default());
        t.commit(root);
        assert_eq!(sheet.bounds(), Rect::new(450, 310, 200, 80));
        sheet.set_bounds(
            t,
            Rect::from_origin_size(sheet.bounds().top_left(), Size::new(300, 120)),
        );
        assert_eq!(sheet.bounds(), Rect::new(400, 290, 300, 120));
        f.manager.raise(t, &other);
        f.manager.raise(t, &parent);
        assert_eq!(f.order(), vec![other.id(), parent.id(), sheet.id()]);
        parent.minimize(t);
        assert!(!sheet.is_visible());
        parent.restore(t);
        assert!(sheet.is_visible());
        // Destroying shell metadata does not change the mapped role or sheet.
        f.manager.clear_shell_metadata(t, surface);
        assert!(f.manager.shell_metadata(surface).is_none());
        assert_eq!(sheet.role(), WindowRole::Sheet);
    });
}
#[test]
fn source_sheet_rejects_shell_popup_and_self_parent_metadata() {
    use lawn_compositor::wm::window_manager::ShellWindowMetadata;
    let f = Fixture::new();
    let panel = f.window(init(800, 30));
    let popup = f.window(WindowInit {
        kind: WindowType::Popup,
        ..init(100, 100)
    });
    f.edit(|t| {
        panel.set_role(t, WindowRole::Panel);
        let surface = t.create_surface();
        f.manager.set_shell_metadata(
            t,
            surface,
            ShellWindowMetadata {
                role: WindowRole::Sheet,
                parent_window: panel.id(),
                ..Default::default()
            },
        );
        let w = f
            .manager
            .create_window(t, Some(surface), init(200, 80))
            .unwrap();
        assert!(w.transient_parent().is_none() && !w.is_modal());
        for id in [popup.id(), w.id(), 0] {
            f.manager.set_shell_metadata(
                t,
                surface,
                ShellWindowMetadata {
                    role: WindowRole::Sheet,
                    parent_window: id,
                    ..Default::default()
                },
            );
            assert!(w.transient_parent().is_none() && !w.is_modal());
        }
        t.destroy_surface(surface);
        assert!(f.manager.shell_metadata(surface).is_none());
    });
}
#[test]
fn source_metadata_applies_before_window_added_and_live_root_only() {
    use lawn_compositor::wm::{
        types::{FocusPolicy, PanelBehavior},
        window_manager::ShellWindowMetadata,
        window_manager_observer::WindowManagerObserver,
    };
    use std::cell::{Cell, RefCell};
    struct Observe {
        manager: std::rc::Weak<WindowManager>,
        added: RefCell<Vec<(WindowRole, Rect, bool, i32)>>,
        removed: Cell<u32>,
    }
    impl WindowManagerObserver for Observe {
        fn on_window_added(&self, _: &mut SurfaceHierarchy, w: &Window) {
            assert!(self.manager.upgrade().unwrap().has_window(w));
            self.added.borrow_mut().push((
                w.role(),
                w.bounds(),
                w.is_protected_from_control(),
                w.edge_reach(),
            ));
        }
        fn on_window_removed(&self, _: &mut SurfaceHierarchy, w: &Window) {
            assert!(!self.manager.upgrade().unwrap().has_window(w));
            assert!(!w.is_retired());
            self.removed.set(self.removed.get() + 1);
        }
    }
    let f = Fixture::new();
    let obs = Rc::new(Observe {
        manager: Rc::downgrade(&f.manager),
        added: RefCell::default(),
        removed: Cell::new(0),
    });
    let erased: Rc<dyn WindowManagerObserver> = obs.clone();
    f.manager.add_observer(&erased);
    f.edit(|t| {
        let surface = t.create_surface();
        let metadata = ShellWindowMetadata {
            role: WindowRole::Panel,
            focus_policy: FocusPolicy::NoFocus,
            panel_behavior: PanelBehavior::WindowsCanCover,
            position: Point::new(10, 20),
            has_position: true,
            protected_from_control: true,
            edge_reach: 12,
            ..Default::default()
        };
        f.manager.set_shell_metadata(t, surface, metadata.clone());
        let w = f
            .manager
            .create_window(
                t,
                Some(surface),
                WindowInit {
                    decorated: true,
                    ..init(300, 40)
                },
            )
            .unwrap();
        assert_eq!(
            obs.added.borrow().as_slice(),
            [(WindowRole::Panel, Rect::new(10, 20, 300, 40), true, 12)]
        );
        assert!(!w.is_decorated() && !w.is_resizable());
        assert_eq!(w.focus_policy(), FocusPolicy::NoFocus);
        assert_eq!(w.panel_behavior(), PanelBehavior::WindowsCanCover);
        let child = t.create_surface();
        t.create_subsurface(child, surface).unwrap();
        f.manager.set_shell_metadata(
            t,
            child,
            ShellWindowMetadata {
                role: WindowRole::Desktop,
                ..Default::default()
            },
        );
        assert_eq!(w.role(), WindowRole::Panel);
        f.manager.set_shell_metadata(
            t,
            surface,
            ShellWindowMetadata {
                role: WindowRole::Dock,
                position: Point::new(50, 700),
                has_position: true,
                ..metadata
            },
        );
        assert_eq!(w.bounds(), Rect::new(50, 700, 300, 40));
        assert_eq!(w.role(), WindowRole::Dock);
        f.manager.clear_shell_metadata(t, surface);
        assert_eq!(w.role(), WindowRole::Dock);
        assert!(f.manager.shell_metadata(surface).is_none());
        t.destroy_surface(child);
        assert!(f.manager.shell_metadata(child).is_none());
        t.destroy_surface(surface);
        assert_eq!(obs.removed.get(), 1);
    });
}
#[test]
fn source_output_areas_signals_dock_yield_and_placement_resting_area() {
    use lawn_compositor::{
        compositor::output_scale::OutputScale, wm::window_manager_observer::WindowManagerObserver,
    };
    use std::cell::Cell;
    #[derive(Default)]
    struct Observe {
        output: Cell<usize>,
        zones: Cell<usize>,
    }
    impl WindowManagerObserver for Observe {
        fn on_outputs_changed(&self, _: &mut SurfaceHierarchy) {
            self.output.set(self.output.get() + 1);
        }
        fn on_exclusive_zones_changed(&self, _: &mut SurfaceHierarchy) {
            self.zones.set(self.zones.get() + 1);
        }
    }
    let f = Fixture::new();
    let obs = Rc::new(Observe::default());
    let erased: Rc<dyn WindowManagerObserver> = obs.clone();
    f.manager.add_observer(&erased);
    let first = f.window(init(300, 200));
    let dock = f.window(init(400, 80));
    f.edit(|t| {
        dock.set_role(t, WindowRole::Dock);
        f.manager
            .set_exclusive_zone(t, 101, ScreenEdge::Bottom, 80, "", true);
        assert_eq!(obs.zones.get(), 1);
        assert_eq!(f.manager.work_area(), Rect::new(0, 0, 1000, 720));
        f.manager
            .set_exclusive_zone(t, 101, ScreenEdge::Bottom, 80, "", true);
        assert_eq!(obs.zones.get(), 1);
        let area = &f.manager.output_areas()[0];
        assert_eq!(area.work_area, Rect::new(0, 0, 1000, 720));
        assert_eq!(area.name, "Cutefish-1");
        assert!(area.primary);
        first.maximize(t);
        f.manager.update_work_areas(t);
        assert_eq!(obs.zones.get(), 2);
        assert_eq!(first.bounds(), Rect::new(0, 0, 1000, 800));
        assert_eq!(
            f.manager.output_areas()[0].work_area,
            Rect::new(0, 0, 1000, 720)
        );
        f.manager.update_work_areas(t);
        assert_eq!(obs.zones.get(), 2);
        f.manager.set_dock_hidden(&dock, true);
        let hidden = f.manager.create_window(t, None, init(300, 200)).unwrap();
        assert_eq!(hidden.bounds(), Rect::new(350, 300, 300, 200));
        f.manager.set_dock_hidden(&dock, false);
        let resting = f.manager.create_window(t, None, init(300, 200)).unwrap();
        assert_eq!(resting.bounds(), Rect::new(350, 260, 300, 200));
        first.restore(t);
        f.manager.update_work_areas(t);
        assert_eq!(f.manager.work_area(), Rect::new(0, 0, 1000, 720));
        f.manager
            .set_output_scale(t, OutputScale::from_numerator(180).unwrap());
        assert_eq!(obs.output.get(), 1);
        assert_eq!(f.manager.output_areas()[0].scale, 1.5);
        f.manager.set_output_bounds(t, Rect::new(100, 50, 800, 600));
        assert_eq!(obs.output.get(), 2);
        f.manager.set_output_bounds(t, Rect::new(100, 50, 800, 600));
        assert_eq!(obs.output.get(), 2);
        f.manager.clear_exclusive_zone(t, 101);
        assert_eq!(obs.zones.get(), 4);
    });
}
#[test]
fn source_borrowed_keyboard_grab_preserves_activation_and_releases() {
    let f = Fixture::new();
    let a = f.window(init(300, 200));
    let b = f.window(init(300, 200));
    let picker = f.window(init(100, 100));
    f.edit(|t| {
        a.activate(t);
        picker.set_role(t, WindowRole::Picker);
        f.manager.set_keyboard_grab(t, &picker);
        assert!(a.is_active());
        assert_eq!(f.seat.focused_surface(), picker.root_surface());
        assert!(f.seat.focus_is_borrowed());
        b.activate(t);
        assert!(b.is_active());
        assert!(f.manager.keyboard_grab().is_none());
        assert_eq!(f.seat.focused_surface(), b.root_surface());
        assert!(!f.seat.focus_is_borrowed());
        f.manager.set_keyboard_grab(t, &picker);
        picker.set_hidden(t, true);
        assert_eq!(f.seat.focused_surface(), b.root_surface());
        assert!(!f.seat.focus_is_borrowed());
        picker.set_hidden(t, false);
        f.manager.set_keyboard_grab(t, &picker);
        let root = picker.root_surface().unwrap();
        t.destroy_surface(root);
        assert!(f.manager.keyboard_grab().is_none());
        assert_eq!(f.seat.focused_surface(), b.root_surface());
    });
}
#[test]
fn source_hide_and_hide_others_act_on_whole_applications() {
    let f = Fixture::new();
    let make = |process_id, application_id: &str| {
        f.window(WindowInit {
            process_id,
            application_id: application_id.into(),
            ..init(200, 100)
        })
    };
    let editor = make(10, "editor");
    let editor2 = make(11, "editor");
    let viewer = make(10, "viewer");
    let tool = make(0, "tool");
    let tool2 = make(0, "Tool");
    let shell = make(0, "");
    let anonymous = make(20, "");
    let anonymous2 = make(20, "");
    let anonymous3 = make(21, "");
    f.edit(|t| {
        shell.set_role(t, WindowRole::Panel);
        f.manager.hide_other_applications(t, Some(&editor));
        assert!(!editor.is_hidden() && !editor2.is_hidden());
        assert!(viewer.is_hidden() && tool.is_hidden());
        viewer.set_hidden(t, false);
        tool.set_hidden(t, false);
        tool2.set_hidden(t, false);
        f.manager.hide_application(t, Some(&tool));
        assert!(tool.is_hidden() && tool2.is_hidden());
        assert!(!viewer.is_hidden());
        f.manager.hide_application(t, Some(&editor2));
        assert!(editor.is_hidden());
        f.manager.hide_other_applications(t, None);
        assert!(viewer.is_hidden());
        assert!(!shell.is_hidden());
        f.manager.unhide_application(t, Some(&editor));
        assert!(!editor.is_hidden() && !editor2.is_hidden());
        assert!(viewer.is_hidden());
        f.manager.unhide_application(t, Some(&anonymous));
        assert!(!anonymous.is_hidden() && !anonymous2.is_hidden());
        assert!(anonymous3.is_hidden());
        f.manager.set_application_resolver(Some(Rc::new(|w| {
            if matches!(w.application_id().as_str(), "editor" | "viewer") {
                "resolved".into()
            } else {
                String::new()
            }
        })));
        f.manager.unhide_application(t, Some(&editor));
        assert!(!viewer.is_hidden());
    });
}
