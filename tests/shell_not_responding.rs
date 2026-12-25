// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::scene::Scene,
    shell::notresponding::*,
    wm::{
        types::WindowRole,
        window::Window,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::{
    base::{desktop_entry::DesktopEntry, geometry::Rect},
    ui::{geometry::SizeF, keys},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
const PID: i64 = 4242; // no OS process is ever contacted
struct Fixture {
    main: MainLoop,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    _scene: Scene,
    sheets: Rc<NotRespondingSheets>,
    killed: Rc<Cell<u32>>,
    ended: Rc<RefCell<Vec<i64>>>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        scene.set_size(Rect::new(0, 0, 1440, 960).size());
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let manager = WindowManager::new(
            dispatcher.clone(),
            main.event_loop().clone(),
            Some(Seat::new()),
        );
        dispatcher
            .mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 1440, 960)))
            .unwrap();
        let ended = Rc::new(RefCell::new(vec![]));
        manager.set_force_quit_process(Some(Rc::new({
            let ended = ended.clone();
            move |pid| ended.borrow_mut().push(pid)
        })));
        // Simulated measurement returned by the source content host; the
        // window geometry below is real WM state, not text raster parity.
        let measure = Rc::new(|_: &NotRespondingView, width| {
            assert_eq!(width, 306.);
            ViewMeasurements {
                title_height: 20.,
                body_height: 36.,
                wait: SizeF {
                    width: 70.,
                    height: 28.,
                },
                force_quit: SizeF {
                    width: 94.,
                    height: 28.,
                },
            }
        });
        let zone = Cell::new(100);
        let sheets = NotRespondingSheets::new(
            dispatcher.clone(),
            main.event_loop().clone(),
            manager.clone(),
            Rc::new(|_| {
                Some(Rc::new(DesktopEntry {
                    name: "Terminal".into(),
                    icon: "utilities-terminal".into(),
                    ..Default::default()
                }))
            }),
            measure,
            Rc::new(move || {
                zone.set(zone.get() + 1);
                zone.get()
            }),
        );
        Self {
            main,
            dispatcher,
            manager,
            _scene: scene,
            sheets,
            killed: Rc::new(Cell::new(0)),
            ended,
        }
    }
    fn open(&self, t: &mut SurfaceHierarchy, bounds: Rect, pid: i64) -> Rc<Window> {
        let s = t.create_surface();
        // Original test maps a synthetic SHM buffer before creating the WM window.
        let bytes = bounds.width() * bounds.height() * 4;
        let file = std::fs::File::from(
            rustix::fs::memfd_create("notresponding-fixture", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap(),
        );
        file.set_len(bytes as u64).unwrap();
        let pool =
            lawn_compositor::compositor::shm_pool::ShmPool::create(file.into(), bytes).unwrap();
        let buffer: Rc<dyn lawn_compositor::compositor::surface::SurfaceBuffer> = Rc::new(
            pool.create_buffer(
                bounds.size(),
                0,
                bounds.width() * 4,
                lawn_compositor::render::texture::PixelFormat::Bgra8888,
            )
            .unwrap(),
        );
        t.surface_mut(s).unwrap().attach(
            Some(&buffer),
            lawn_toolkit::base::geometry::Point::default(),
        );
        t.commit(s);

        let w = self
            .manager
            .create_window(
                t,
                Some(s),
                WindowInit {
                    requested_size: bounds.size(),
                    application_id: "terminal".into(),
                    title: "scratch".into(),
                    process_id: pid,
                    ..Default::default()
                },
            )
            .unwrap();
        w.set_bounds(t, bounds);
        w.set_ping_callback(Some(Rc::new(|| {})));
        w.set_kill_callback(Some(Rc::new({
            let killed = self.killed.clone();
            move || killed.set(killed.get() + 1)
        })));
        self.manager.activation().activate(t, Some(&w));
        w
    }
    fn edit<T>(&self, f: impl FnOnce(&mut SurfaceHierarchy) -> T) -> T {
        self.dispatcher.mutate(f).unwrap()
    }
    fn flush(&self) {
        self.main.event_loop().dispatch().unwrap();
    }
}
#[test]
fn source_ping_hangs_a_native_sheet_and_wait_suppresses_close_until_responsive() {
    let f = Fixture::new();
    let bounds = Rect::new(292, 175, 856, 546);
    let parent = f.edit(|t| {
        let w = f.open(t, bounds, PID);
        w.ping();
        assert_eq!(f.sheets.sheet_count(), 0);
        w.set_responsive(t, false);
        w.ping(); // actual WindowHost callback while hierarchy is borrowed
        w
    });
    assert_eq!(f.sheets.sheet_count(), 1);
    let sheet = f.sheets.window(PID).unwrap();
    assert_eq!(sheet.role(), WindowRole::Sheet);
    assert_eq!(sheet.transient_parent().unwrap().id(), parent.id());
    assert_eq!(sheet.title(), "“Terminal” is not responding");
    let (view, layout) = f.sheets.view(PID).unwrap();
    assert_eq!(view.icon, "utilities-terminal");
    assert_eq!(view.initial_focus(), SheetAction::Wait);
    assert!(SheetAction::ForceQuit.primary() && SheetAction::ForceQuit.destructive());
    assert_eq!(view.title.text(), sheet.title());
    assert_eq!(layout.height, 140.);
    assert_eq!(
        layout.force_quit.x + layout.force_quit.width + 8.,
        layout.wait.x
    );
    assert_eq!(sheet.bounds(), Rect::new(520, 378, 400, 140));
    assert_eq!(
        f.manager.activation().active_window().unwrap().id(),
        sheet.id()
    );
    let surface = sheet.root_surface().unwrap();
    f.edit(|t| {
        assert!(!f.sheets.shortcut(t, PID, keys::ESCAPE, 1));
        assert!(f.sheets.shortcut(t, PID, keys::ESCAPE, 0));
        assert_eq!(f.sheets.sheet_count(), 0);
        assert!(f.sheets.is_waiting(PID));
        // Window object still owns its native surface until next loop turn.
        assert!(t.surface(surface).is_some());
        parent.request_close();
    });
    assert_eq!(f.killed.get(), 0);
    f.flush();
    f.edit(|t| {
        assert!(t.surface(surface).is_none());
        parent.request_close();
        parent.set_responsive(t, true);
        assert!(!f.sheets.is_waiting(PID));
        parent.set_responsive(t, false);
        parent.ping();
    });
    assert_eq!(f.sheets.sheet_count(), 1);
    f.edit(|t| assert!(f.sheets.shortcut(t, PID, keys::RETURN, 0)));
    assert!(f.sheets.is_waiting(PID));
}
#[test]
fn source_force_quit_invokes_only_injected_wm_callbacks() {
    let f = Fixture::new();
    f.edit(|t| {
        let w = f.open(t, Rect::new(292, 175, 856, 546), PID);
        w.set_responsive(t, false);
        w.request_close();
    });
    assert_eq!(f.sheets.sheet_count(), 1);
    assert_eq!(f.killed.get(), 0);
    f.edit(|t| f.sheets.action(t, PID, SheetAction::ForceQuit));
    assert_eq!(f.killed.get(), 1);
    assert_eq!(*f.ended.borrow(), [PID]);
    assert_eq!(f.sheets.sheet_count(), 0);
    assert!(!f.sheets.is_waiting(PID));
    f.flush();
}
#[test]
fn source_one_sheet_per_pid_reparents_and_disappears_on_any_response_or_parent_removal() {
    let f = Fixture::new();
    let (first, second) = f.edit(|t| {
        let first = f.open(t, Rect::new(100, 100, 500, 400), PID);
        let second = f.open(t, Rect::new(700, 300, 600, 500), PID);
        first.set_responsive(t, false);
        second.set_responsive(t, false);
        first.ping();
        (first, second)
    });
    assert_eq!(f.sheets.parent_window(PID), first.id());
    let sheet = f.sheets.window(PID).unwrap();
    f.edit(|_| second.ping());
    assert_eq!(f.sheets.sheet_count(), 1);
    assert_eq!(f.sheets.window(PID).unwrap().id(), sheet.id());
    assert_eq!(f.sheets.parent_window(PID), second.id());
    assert_eq!(sheet.transient_parent().unwrap().id(), second.id());
    assert_eq!(sheet.bounds().x(), 800);
    f.edit(|t| first.set_responsive(t, true));
    assert_eq!(f.sheets.sheet_count(), 0);
    f.edit(|_| second.ping());
    assert_eq!(f.sheets.sheet_count(), 1);
    f.edit(|t| f.manager.destroy_window(t, &second));
    assert_eq!(f.sheets.sheet_count(), 0);
    f.flush();
}
#[test]
fn source_unknown_pid_is_per_window_and_waiting_is_pruned_on_last_application_removal() {
    let f = Fixture::new();
    let (first, second) = f.edit(|t| {
        let first = f.open(t, Rect::new(100, 100, 500, 400), 0);
        let second = f.open(t, Rect::new(700, 300, 600, 500), 0);
        first.set_responsive(t, false);
        second.set_responsive(t, false);
        first.ping();
        second.ping();
        (first, second)
    });
    let first_app = NotRespondingSheets::application_of(&first);
    let second_app = NotRespondingSheets::application_of(&second);
    assert!(first_app < 0 && second_app < 0);
    assert_ne!(first_app, second_app);
    assert_eq!(f.sheets.sheet_count(), 2);
    f.edit(|t| {
        f.sheets.wait(t, first_app);
        assert!(f.sheets.is_waiting(first_app));
        f.manager.destroy_window(t, &first);
        assert!(!f.sheets.is_waiting(first_app));
    });
    assert_eq!(f.sheets.sheet_count(), 1);
}

#[test]
fn source_native_pointer_press_on_mapped_unresponsive_window_prompts() {
    use lawn_compositor::input::{
        evdev_codes as ev, event_sink::EventSink, input_manager::InputManager,
    };
    use lawn_toolkit::base::geometry::PointF;
    let f = Fixture::new();
    let input = InputManager::new(
        f.manager.seat().unwrap(),
        f.dispatcher.clone(),
        f.main.event_loop().clone(),
    );
    let sink: Rc<dyn EventSink> = f.manager.clone();
    input.set_event_sink(Some(&sink));
    let w = f.edit(|t| {
        input.set_bounds(t, Rect::new(0, 0, 1440, 960).size());
        f.open(t, Rect::new(292, 175, 856, 546), PID)
    });
    let click = |ts| {
        f.edit(|t| {
            input.on_pointer_motion_logical(t, ts, PointF::new(400., 400.));
            input.on_pointer_button(t, ts + 1, ev::BTN_LEFT, true);
            input.on_pointer_button(t, ts + 2, ev::BTN_LEFT, false);
        })
    };
    click(1);
    assert_eq!(f.sheets.sheet_count(), 0);
    f.edit(|t| w.set_responsive(t, false));
    click(4);
    assert_eq!(f.sheets.sheet_count(), 1);
    assert_eq!(f.sheets.parent_window(PID), w.id());
}
