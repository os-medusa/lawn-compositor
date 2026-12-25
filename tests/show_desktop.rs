// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source tests/show_desktop_test.cpp, actual WM/input/scene and SHM.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher, shm_pool::ShmPool, sub_surface::SurfaceHierarchy,
        surface::SurfaceBuffer,
    },
    core::main_loop::MainLoop,
    input::{evdev_codes as ev, event_sink::EventSink, input_manager::InputManager, seat::Seat},
    render::texture::PixelFormat,
    scene::scene::Scene,
    wm::{
        types::{WindowRole, WindowType, center_pixel},
        window::Window,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::geometry::{Point, PointF, Rect};
use std::{fs::File, rc::Rc};
fn output() -> Rect {
    Rect::new(0, 0, 1000, 800)
}
struct Fixture {
    _main: MainLoop,
    _scene: Scene,
    tree: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    input: Rc<InputManager>,
    desktop: Rc<Window>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        scene.set_size(output().size());
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let manager =
            WindowManager::new(tree.clone(), main.event_loop().clone(), Some(seat.clone()));
        let input = InputManager::new(seat, tree.clone(), main.event_loop().clone());
        let sink: Rc<dyn EventSink> = manager.clone();
        input.set_event_sink(Some(&sink));
        tree.mutate(|t| {
            manager.set_output_bounds(t, output());
            input.set_bounds(t, output().size());
        })
        .unwrap();
        let desktop = Self::make(&tree, &manager, output(), WindowType::Normal);
        tree.mutate(|t| desktop.set_role(t, WindowRole::Desktop))
            .unwrap();
        Self {
            _main: main,
            _scene: scene,
            tree,
            manager,
            input,
            desktop,
        }
    }
    fn make(
        tree: &SurfaceDispatcher,
        manager: &Rc<WindowManager>,
        bounds: Rect,
        kind: WindowType,
    ) -> Rc<Window> {
        let size = bounds.size();
        let bytes = size.width * size.height * 4;
        let file = File::from(
            rustix::fs::memfd_create("show-desktop-test", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
        );
        file.set_len(bytes as u64).unwrap();
        let pool = ShmPool::create(file.into(), bytes).unwrap();
        let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
            pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
                .unwrap(),
        );
        tree.mutate(|t| {
            let surface = t.create_surface();
            t.surface_mut(surface)
                .unwrap()
                .attach(Some(&buffer), Point::default());
            t.commit(surface);
            let w = manager
                .create_window(
                    t,
                    Some(surface),
                    WindowInit {
                        kind,
                        requested_size: size,
                        ..Default::default()
                    },
                )
                .unwrap();
            w.set_bounds(t, bounds);
            w
        })
        .unwrap()
    }
    fn window(&self, bounds: Rect) -> Rc<Window> {
        Self::make(&self.tree, &self.manager, bounds, WindowType::Normal)
    }
    fn edit(&self, f: impl FnOnce(&mut SurfaceHierarchy)) {
        self.tree.mutate(f).unwrap();
    }
    fn enter(&self) {
        self.edit(|t| self.manager.show_desktop().enter(t, false));
    }
    fn finish(&self, now: f64) {
        self.edit(|t| {
            self.manager.on_frame_started_at(t, now);
            self.manager.on_frame_started_at(t, now + 250.);
        });
    }
    fn click(&self, p: PointF) {
        self.edit(|t| {
            self.input.on_pointer_motion_logical(t, 0, p);
            self.input.on_pointer_button(t, 1, ev::BTN_LEFT, true);
            self.input.on_pointer_button(t, 2, ev::BTN_LEFT, false);
        });
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.tree.mutate(|t| self.manager.shutdown(t)).unwrap();
    }
}
#[test]
fn source_show_desktop_nearer_side_sliver_and_reversal() {
    let f = Fixture::new();
    let left = f.window(Rect::new(100, 100, 300, 200));
    let right = f.window(Rect::new(600, 300, 300, 200));
    f.enter();
    f.finish(1000.);
    assert!(f.manager.show_desktop().is_active());
    assert_eq!(left.bounds(), Rect::new(100, 100, 300, 200));
    assert_eq!(left.presentation_offset(), Point::new(-388, 0));
    assert_eq!(right.presentation_offset(), Point::new(388, 0));
    assert_eq!(f.desktop.presentation_offset(), Point::default());
    assert_eq!(
        f.manager.activation().active_window().unwrap().id(),
        f.desktop.id()
    );
    f.edit(|t| f.manager.show_desktop().toggle(t, false));
    f.finish(2000.);
    assert!(!f.manager.show_desktop().is_moved_aside(&left));
    assert_eq!(left.presentation_offset(), Point::default());
    f.enter();
    f.edit(|t| {
        f.manager.on_frame_started_at(t, 3000.);
        f.manager.on_frame_started_at(t, 3125.);
    });
    let mid = left.presentation_offset().x;
    assert!(mid < 0 && mid > -388);
    f.edit(|t| f.manager.show_desktop().toggle(t, false));
    f.finish(4000.);
    assert_eq!(left.presentation_offset(), Point::default());
    assert!(!f.manager.show_desktop().is_moved_aside(&left));
}
#[test]
fn source_show_desktop_empty_overview_hidden_minimized_popup_and_shell_excluded() {
    let f = Fixture::new();
    f.enter();
    assert!(!f.manager.show_desktop().is_active());
    let ordinary = f.window(Rect::new(100, 100, 300, 200));
    f.edit(|t| f.manager.show_desktop().enter(t, true));
    assert!(!f.manager.show_desktop().is_active());
    struct Locked;
    impl lawn_compositor::input::session_gate::SessionGate for Locked {
        fn restricts_input(&self) -> bool {
            true
        }
        fn input_root(&self) -> Option<lawn_compositor::scene::node::NodeRef> {
            None
        }
        fn allows_focus(
            &self,
            _: Option<lawn_compositor::compositor::sub_surface::SurfaceId>,
        ) -> bool {
            false
        }
        fn allows_activation(&self) -> bool {
            false
        }
    }
    f.manager.set_session_gate(Some(Rc::new(Locked)));
    f.enter();
    assert!(!f.manager.show_desktop().is_active());
    f.manager.set_session_gate(None);

    let dock = f.window(Rect::new(200, 720, 600, 75));
    let hidden = f.window(Rect::new(100, 100, 300, 200));
    let minimized = f.window(Rect::new(100, 100, 300, 200));
    let popup = Fixture::make(
        &f.tree,
        &f.manager,
        Rect::new(200, 200, 100, 50),
        WindowType::Popup,
    );
    f.edit(|t| {
        dock.set_role(t, WindowRole::Dock);
        hidden.set_hidden(t, true);
        minimized.minimize(t);
    });
    f.enter();
    f.finish(1000.);
    assert!(f.manager.show_desktop().is_moved_aside(&ordinary));
    for w in [&dock, &hidden, &minimized, &popup, &f.desktop] {
        assert!(!f.manager.show_desktop().is_moved_aside(w));
        assert_eq!(w.presentation_offset(), Point::default());
    }
}
#[test]
fn source_show_desktop_dialog_sheet_follow_transient_and_bounds() {
    let f = Fixture::new();
    let parent = f.window(Rect::new(500, 100, 400, 300));
    let dialog = f.window(Rect::new(300, 150, 200, 100));
    let sheet = f.window(Rect::new(550, 100, 300, 150));
    f.edit(|t| {
        dialog.set_transient_parent(t, Some(&parent));
        sheet.set_role(t, WindowRole::Sheet);
        sheet.set_transient_parent(t, Some(&parent));
    });
    f.enter();
    f.finish(1000.);
    assert!(f.manager.show_desktop().is_moved_aside(&sheet));
    assert_eq!(parent.presentation_offset(), dialog.presentation_offset());
    assert_eq!(parent.presentation_offset(), sheet.presentation_offset());
    f.edit(|t| parent.set_bounds(t, Rect::new(100, 100, 400, 300)));
    assert_eq!(parent.presentation_offset(), Point::new(-488, 0));
    assert_eq!(parent.presentation_offset(), dialog.presentation_offset());
    assert_eq!(parent.presentation_offset(), sheet.presentation_offset());
    f.edit(|t| {
        f.manager
            .show_desktop()
            .on_desk_switch_animation_launching(t)
    });
    for w in [&parent, &dialog, &sheet] {
        assert_eq!(w.presentation_offset(), Point::default());
    }
}
#[test]
fn source_show_desktop_click_sliver_and_empty_desktop_and_activation() {
    let f = Fixture::new();
    let first = f.window(Rect::new(100, 100, 300, 200));
    let second = f.window(Rect::new(150, 150, 300, 200));
    f.edit(|t| f.manager.activation().activate(t, Some(&second)));
    f.enter();
    f.finish(1000.);
    f.click(PointF::new(500., 650.));
    assert!(f.manager.show_desktop().is_active());
    f.click(PointF::new(6., 120.));
    assert!(!f.manager.show_desktop().is_active());
    assert_eq!(
        f.manager.activation().active_window().unwrap().id(),
        first.id()
    );
    f.finish(2000.);
    assert_eq!(first.presentation_offset(), Point::default());
    assert_eq!(second.presentation_offset(), Point::default());
    f.enter();
    f.finish(3000.);
    f.edit(|t| f.manager.activation().activate(t, Some(&second)));
    assert!(!f.manager.show_desktop().is_active());
    f.finish(4000.);
}
#[test]
fn source_show_desktop_old_resize_region_and_release_minimized_closed_window() {
    let f = Fixture::new();
    let left = f.window(Rect::new(100, 100, 300, 200));
    let right = f.window(Rect::new(600, 300, 300, 200));
    let outside = PointF::new(
        f64::from(left.bounds().right() + 1),
        f64::from(center_pixel(left.bounds()).y),
    );
    f.edit(|t| {
        t.surface_mut(left.root_surface().unwrap())
            .unwrap()
            .set_server_resize(true)
    });
    assert!(
        f.tree
            .read(|t| f.manager.resize_handle_at(t, outside, false).is_some())
    );
    f.enter();
    f.finish(1000.);
    assert!(
        f.tree
            .read(|t| f.manager.resize_handle_at(t, outside, false).is_none())
    );
    f.click(outside);
    assert!(f.manager.show_desktop().is_active());
    f.edit(|t| {
        left.minimize(t);
        f.manager.destroy_window(t, &right);
    });
    assert!(!f.manager.show_desktop().is_moved_aside(&left));
    assert!(!f.manager.show_desktop().is_moved_aside(&right));
    assert_eq!(left.presentation_offset(), Point::default());
    assert!(f.manager.show_desktop().is_active());
    f.edit(|t| f.manager.show_desktop().on_desk_activation_changed(t));
    assert!(!f.manager.show_desktop().is_active());
}
