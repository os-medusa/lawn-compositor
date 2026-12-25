// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source wm_test.cpp application quit and QuitAll tests. Process actions are
// injected test callbacks; never signal an actual process.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::scene::Scene,
    wm::{
        quit_all::{CANCELLED_AFTER_MS, Outcome, QuitAll, QuitResult, UNRESPONSIVE_AFTER_MS},
        types::WindowType,
        window::Window,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
struct Fixture {
    main: MainLoop,
    _scene: Scene,
    tree: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    closed: Rc<RefCell<Vec<String>>>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let manager =
            WindowManager::new(tree.clone(), main.event_loop().clone(), Some(Seat::new()));
        tree.mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 1000, 800)))
            .unwrap();
        Self {
            main,
            _scene: scene,
            tree,
            manager,
            closed: Rc::default(),
        }
    }
    fn make(
        &self,
        title: &str,
        app: &str,
        pid: i64,
        parent: Option<Rc<Window>>,
        kind: WindowType,
    ) -> Rc<Window> {
        let closed = self.closed.clone();
        let name = title.to_owned();
        self.tree
            .mutate(|t| {
                let s = t.create_surface();
                self.manager
                    .create_window(
                        t,
                        Some(s),
                        WindowInit {
                            kind,
                            title: title.into(),
                            application_id: app.into(),
                            process_id: pid,
                            transient_parent: parent,
                            requested_size: Size::new(200, 100),
                            close_callback: Some(Rc::new(move || {
                                closed.borrow_mut().push(name.clone())
                            })),
                            ..Default::default()
                        },
                    )
                    .unwrap()
            })
            .unwrap()
    }
    fn window(&self, title: &str, app: &str, pid: i64) -> Rc<Window> {
        self.make(title, app, pid, None, WindowType::Normal)
    }
    fn edit(&self, f: impl FnOnce(&mut SurfaceHierarchy)) {
        self.tree.mutate(f).unwrap();
    }
    fn pump(&self) {
        for _ in 0..3 {
            self.main.event_loop().dispatch().unwrap();
        }
    }
    fn destroy(&self, w: &Window) {
        self.edit(|t| self.manager.destroy_window(t, w));
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.edit(|t| self.manager.shutdown(t));
    }
}
#[test]
fn source_quit_application_group_transient_and_guarded_termination() {
    let f = Fixture::new();
    let a = f.window("browser", "browser", 10);
    let b = f.window("browser 2", "Browser", 11);
    let prompt = f.make("prompt", "browser", 10, Some(a.clone()), WindowType::Normal);
    let _web = f.window("web app", "web-app", 10);
    let terminated = Rc::new(RefCell::new(vec![]));
    let out = terminated.clone();
    f.manager
        .set_terminate_process(Some(Rc::new(move |pid| out.borrow_mut().push(pid))));
    f.manager.set_quit_grace_period(Duration::ZERO);
    f.edit(|t| f.manager.quit_application(t, Some(&prompt)));
    assert_eq!(*f.closed.borrow(), ["browser", "browser 2"]);
    f.pump();
    assert!(terminated.borrow().is_empty());
    for w in [&prompt, &b, &a] {
        f.destroy(w);
    }
    f.closed.borrow_mut().clear();
    let other = f.window("other", "browser", 11);
    f.edit(|t| f.manager.quit_application(t, Some(&other)));
    f.destroy(&other);
    f.pump();
    assert_eq!(*terminated.borrow(), [11]);
    let own = f.window("own", "own", i64::from(std::process::id()));
    let forced = Rc::new(RefCell::new(vec![]));
    let out = forced.clone();
    f.manager
        .set_force_quit_process(Some(Rc::new(move |pid| out.borrow_mut().push(pid))));
    f.manager.force_quit(&own);
    assert!(forced.borrow().is_empty());
    let fake = f.window("fake", "fake", 20);
    f.manager.force_quit(&fake);
    assert_eq!(*forced.borrow(), [20]);
}
#[test]
fn source_quit_application_self_quit_and_shell_resolver() {
    let f = Fixture::new();
    let editor = f.window("editor", "editor", 40);
    let sheet = f.make(
        "sheet",
        "editor",
        40,
        Some(editor.clone()),
        WindowType::Normal,
    );
    let asked = Rc::new(RefCell::new(vec![]));
    let out = asked.clone();
    f.manager.set_application_quit(Some(Rc::new(move |w| {
        out.borrow_mut().push(w.id());
        w.application_id() == "editor"
    })));
    f.edit(|t| f.manager.quit_application(t, Some(&sheet)));
    assert_eq!(*asked.borrow(), [editor.id()]);
    assert!(f.closed.borrow().is_empty());
    f.manager.set_application_quit(None);
    let native = f.window("native", "terminal", 10);
    let _bundle = f.window("bundle", "terminal", 20);
    let untold = f.window("untold", "terminal", 30);
    f.manager
        .set_application_resolver(Some(Rc::new(|w| match w.process_id() {
            10 => "terminal.desktop".into(),
            20 => "/Applications/Terminal.app".into(),
            _ => String::new(),
        })));
    f.edit(|t| f.manager.quit_application(t, Some(&native)));
    assert_eq!(*f.closed.borrow(), ["native"]);
    f.closed.borrow_mut().clear();
    f.edit(|t| f.manager.quit_application(t, Some(&untold)));
    assert_eq!(*f.closed.borrow(), ["native", "bundle", "untold"]);
}
fn quit(f: &Fixture) -> (Rc<QuitAll>, Rc<Cell<i64>>, Rc<RefCell<Option<QuitResult>>>) {
    let now = Rc::new(Cell::new(0));
    let clock = now.clone();
    let q = QuitAll::new(&f.manager, Some(Rc::new(move || clock.get())));
    let done = Rc::new(RefCell::new(None));
    let result = done.clone();
    f.edit(|t| {
        assert!(q.start(t, move |_, r| {
            result.replace(Some(r.clone()));
        }))
    });
    (q, now, done)
}
#[test]
fn source_quit_all_last_window_and_new_window_single_request() {
    let f = Fixture::new();
    let a = f.window("a", "editor", 10);
    let b = f.window("b", "editor", 10);
    let (q, _, done) = quit(&f);
    assert!(q.is_running());
    assert_eq!(*f.closed.borrow(), ["a", "b"]);
    f.edit(|t| assert!(!q.start(t, |_, _| panic!("second request"))));
    let c = f.window("c", "editor", 10);
    f.edit(|t| q.update(t));
    f.edit(|t| q.update(t));
    assert_eq!(*f.closed.borrow(), ["a", "b", "c"]);
    f.destroy(&a);
    f.destroy(&b);
    f.pump();
    assert!(q.is_running());
    f.destroy(&c);
    f.pump();
    assert!(!q.is_running());
    assert_eq!(done.borrow().as_ref().unwrap().outcome, Outcome::Quit);
}
#[test]
fn source_quit_all_prompt_waits_then_strict_cancel_threshold() {
    let f = Fixture::new();
    let a = f.window("a", "editor", 10);
    let (q, now, done) = quit(&f);
    let prompt = f.make("prompt", "editor", 10, Some(a.clone()), WindowType::Normal);
    now.set(UNRESPONSIVE_AFTER_MS * 10);
    f.edit(|t| q.update(t));
    assert!(q.is_running());
    assert!(done.borrow().is_none());
    f.destroy(&prompt);
    now.set(now.get() + CANCELLED_AFTER_MS);
    f.edit(|t| q.update(t));
    assert!(q.is_running());
    now.set(now.get() + 1);
    f.edit(|t| q.update(t));
    assert_eq!(done.borrow().as_ref().unwrap().outcome, Outcome::Cancelled);
    assert_eq!(done.borrow().as_ref().unwrap().application_id, "editor");
}
#[test]
fn source_quit_all_strict_timeout_and_callback_may_restart() {
    let f = Fixture::new();
    let a = f.window("a", "editor", 10);
    let (q, now, done) = quit(&f);
    now.set(UNRESPONSIVE_AFTER_MS);
    f.edit(|t| q.update(t));
    assert!(q.is_running());
    now.set(now.get() + 1);
    f.edit(|t| q.update(t));
    assert_eq!(
        done.borrow().as_ref().unwrap().outcome,
        Outcome::Unresponsive
    );
    assert!(!q.is_running());
    f.destroy(&a);
    let next = q.clone();
    let completed = Rc::new(Cell::new(0));
    let c = completed.clone();
    f.edit(|t| {
        assert!(q.start(t, move |t, r| {
            assert_eq!(r.outcome, Outcome::Quit);
            c.set(c.get() + 1);
            let c2 = c.clone();
            assert!(next.start(t, move |_, r| {
                assert_eq!(r.outcome, Outcome::Quit);
                c2.set(c2.get() + 1);
            }));
        }))
    });
    assert_eq!(completed.get(), 2);
    assert!(!q.is_running());
}

#[test]
fn source_quit_all_prompt_descendant_waits_then_successfully_closes() {
    let f = Fixture::new();
    let app = f.window("app", "editor", 10);
    let (q, now, done) = quit(&f);
    let popup = f.make("popup", "editor", 10, Some(app.clone()), WindowType::Popup);
    let prompt = f.make(
        "prompt",
        "editor",
        10,
        Some(popup.clone()),
        WindowType::Normal,
    );
    now.set(100 * UNRESPONSIVE_AFTER_MS);
    f.edit(|t| q.update(t));
    assert!(q.is_running());
    assert!(done.borrow().is_none());
    f.destroy(&prompt);
    f.destroy(&popup);
    f.destroy(&app);
    f.pump();
    assert_eq!(done.borrow().as_ref().unwrap().outcome, Outcome::Quit);
}
