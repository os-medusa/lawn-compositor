// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy, surface::MenuAddress,
    },
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::scene::Scene,
    shell::common::{task_windows::*, wm_task_windows::WmTaskWindows},
    wm::{
        types::WindowRole,
        window::Window,
        window_manager::{ShellWindowMetadata, WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::{cell::RefCell, rc::Rc};
struct Fixture {
    _main: MainLoop,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    _scene: Scene,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let manager = WindowManager::new(
            dispatcher.clone(),
            main.event_loop().clone(),
            Some(Seat::new()),
        );
        dispatcher
            .mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 1000, 800)))
            .unwrap();
        Self {
            _main: main,
            dispatcher,
            manager,
            _scene: scene,
        }
    }
    fn open(&self, t: &mut SurfaceHierarchy, app: &str, title: &str, pid: i64) -> Rc<Window> {
        let s = t.create_surface();
        self.manager
            .create_window(
                t,
                Some(s),
                WindowInit {
                    requested_size: Size::new(200, 100),
                    application_id: app.into(),
                    title: title.into(),
                    process_id: pid,
                    ..Default::default()
                },
            )
            .unwrap()
    }
}
#[test]
fn source_announces_application_windows_only_and_exact_changes() {
    let f = Fixture::new();
    f.dispatcher
        .mutate(|t| {
            let before = f.open(t, "org.example.Before", "Before", 10);
            let tasks = WmTaskWindows::new(t, f.manager.clone());
            assert_eq!(tasks.windows(), [before.id()]);
            let added = Rc::new(RefCell::new(vec![]));
            let _a = tasks.signals().window_added.connect({
                let a = added.clone();
                move |id| a.borrow_mut().push(id)
            });
            let editor = f.open(t, "org.example.Editor", "Draft", 42);
            let s = t.create_surface();
            f.manager.set_shell_metadata(
                t,
                s,
                ShellWindowMetadata {
                    role: WindowRole::Dock,
                    ..Default::default()
                },
            );
            let dock = f
                .manager
                .create_window(
                    t,
                    Some(s),
                    WindowInit {
                        requested_size: Size::new(200, 100),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_eq!(*added.borrow(), [editor.id()]);
            assert!(tasks.window(dock.id()).is_none());
            let info = tasks.window(editor.id()).unwrap();
            assert_eq!(info.app_id, "org.example.Editor");
            assert_eq!(info.title, "Draft");
            assert_eq!(info.pid, 42);
            assert!(info.is_task_list_window());
            let changes = Rc::new(RefCell::new(vec![]));
            let _c = tasks.signals().window_changed.connect({
                let c = changes.clone();
                move |v| c.borrow_mut().push(v)
            });
            editor.set_title(t, "Draft 2");
            assert_eq!(changes.borrow().last(), Some(&(editor.id(), TITLE_CHANGE)));
            let root = editor.root_surface().unwrap();
            let source = t.surface_mut(root).unwrap().add_menu_source();
            t.set_menu_address(
                root,
                source,
                MenuAddress {
                    service: "org.example.Editor".into(),
                    path: "/Menu".into(),
                },
            );
            assert_eq!(
                changes.borrow().last(),
                Some(&(editor.id(), APPLICATION_MENU_CHANGE))
            );
            assert_eq!(tasks.window(editor.id()).unwrap().menu_path, "/Menu");
            editor.set_responsive(t, false);
            assert_eq!(
                changes.borrow().last(),
                Some(&(editor.id(), RESPONSIVE_CHANGE))
            );
            editor.set_icon_file(t, "test-icon");
            assert_eq!(changes.borrow().last(), Some(&(editor.id(), ICON_CHANGE)));
            let gone = Rc::new(RefCell::new(vec![]));
            let _g = tasks.signals().window_removed.connect({
                let gone = gone.clone();
                move |id| gone.borrow_mut().push(id)
            });
            f.manager.destroy_window(t, &editor);
            assert_eq!(*gone.borrow(), [editor.id()]);
            assert!(tasks.window(editor.id()).is_none());
            assert_eq!(tasks.windows(), [before.id()]);
        })
        .unwrap();
}
#[test]
fn source_task_history_skips_offlist_and_uses_transient_root() {
    let f = Fixture::new();
    f.dispatcher
        .mutate(|t| {
            let tasks = WmTaskWindows::new(t, f.manager.clone());
            let editor = f.open(t, "org.example.Editor", "Draft", 10);
            let viewer = f.open(t, "org.example.Viewer", "Picture", 11);
            tasks.activate(t, editor.id());
            assert_eq!(tasks.active_window(), editor.id());
            let dialog = f.open(t, "", "Log out?", 12);
            t.set_skip_taskbar(dialog.root_surface().unwrap(), true);
            f.manager.activation().activate(t, Some(&dialog));
            assert_eq!(tasks.active_window(), editor.id());
            tasks.activate(t, viewer.id());
            assert_eq!(tasks.active_window(), viewer.id());
            t.set_skip_taskbar(viewer.root_surface().unwrap(), true);
            assert_eq!(tasks.active_window(), editor.id());
            let child = f.open(t, "org.example.Editor", "Save", 10);
            assert!(child.set_transient_parent(t, Some(&editor)));
            let nested = f.open(t, "org.example.Editor", "Replace?", 10);
            assert!(nested.set_transient_parent(t, Some(&child)));
            f.manager.activation().activate(t, Some(&nested));
            assert_eq!(tasks.active_window(), editor.id());
            f.manager.activation().activate(t, None);
            assert_eq!(tasks.active_window(), 0);
        })
        .unwrap();
}
#[test]
fn source_task_minimize_restore_hide_and_safe_observer_retirement() {
    let f = Fixture::new();
    f.dispatcher
        .mutate(|t| {
            let tasks = WmTaskWindows::new(t, f.manager.clone());
            let w = f.open(t, "org.example.Editor", "Draft", 42);
            let viewer = f.open(t, "org.example.Viewer", "Picture", 43);
            let changes = Rc::new(RefCell::new(vec![]));
            let _c = tasks.signals().window_changed.connect({
                let c = changes.clone();
                move |v| c.borrow_mut().push(v)
            });
            tasks.activate(t, viewer.id());
            assert_eq!(tasks.active_window(), viewer.id());
            tasks.minimize(t, viewer.id());
            assert!(tasks.window(viewer.id()).unwrap().minimized);
            assert!(
                changes
                    .borrow()
                    .iter()
                    .any(|(id, flags)| *id == viewer.id() && flags & STATE_CHANGE != 0)
            );
            tasks.activate(t, viewer.id());
            assert!(!tasks.window(viewer.id()).unwrap().minimized);
            assert_eq!(tasks.active_window(), viewer.id());
            tasks.set_hidden(t, w.id(), true);
            assert!(tasks.window(w.id()).unwrap().hidden);
            let weak = Rc::downgrade(&tasks);
            drop(tasks);
            assert!(weak.upgrade().is_none());
            w.set_title(t, "After drop");
            t.set_skip_taskbar(w.root_surface().unwrap(), true);
        })
        .unwrap();
}
