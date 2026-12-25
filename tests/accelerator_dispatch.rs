// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source dispatch/cycle tests. OS-facing actions are only recorded by a controlled delegate.
use lawn_compositor::{
    accelerators::{
        accelerator::*,
        actions::Action::{self, *},
        configuration::AcceleratorConfiguration,
        controller::{AcceleratorController, CommandContext, Restriction},
        delegate::{AcceleratorDelegate, DBusAcceleratorDelegate, DelegateCall},
        filter::AcceleratorFilter,
        layout_chord::LayoutSwitch,
    },
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    core::main_loop::MainLoop,
    input::{
        evdev_codes::*,
        event_sink::EventSink,
        input_manager::InputManager,
        keyboard_settings::KeyboardSettings,
        seat::Seat,
        types::{KeyRepeatSettings, KeyboardModifierLayout},
    },
    scene::scene::Scene,
    session::{session_controller::SessionController, session_state::SessionState},
    wm::{
        types::WindowStateType,
        window::Window,
        window_cycle_controller::WindowCycleController,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::{
    geometry::{PointF, Rect, Size},
    uuid::Uuid,
};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::PathBuf,
    rc::Rc,
    time::Duration,
};
use xkbcommon::xkb::keysyms::{KEY_Up, KEY_j, KEY_k, KEY_space};
#[derive(Default)]
struct Record {
    actions: RefCell<Vec<Action>>,
    commands: RefCell<Vec<String>>,
}
impl AcceleratorDelegate for Record {
    fn invoke(&self, a: Action) {
        self.actions.borrow_mut().push(a);
    }
    fn run_command(&self, s: &str) {
        self.commands.borrow_mut().push(s.into());
    }
}
#[derive(Default)]
struct Next {
    keys: RefCell<Vec<(u32, bool)>>,
    touch: Cell<usize>,
}
impl EventSink for Next {
    fn on_key(&self, _: i64, k: u32, p: bool) -> bool {
        self.keys.borrow_mut().push((k, p));
        false
    }
    fn on_touch_down(&self, _: i64, _: i32, _: PointF) -> bool {
        self.touch.set(self.touch.get() + 1);
        true
    }
}
struct F {
    main: MainLoop,
    _scene: Scene,
    tree: SurfaceDispatcher,
    wm: Rc<WindowManager>,
    seat: Rc<Seat>,
    input: Rc<InputManager>,
    c: Rc<AcceleratorController>,
    filter: Rc<AcceleratorFilter>,
    record: Rc<Record>,
    next: Rc<Next>,
    path: PathBuf,
    settings: Rc<KeyboardSettings>,
}
impl F {
    fn new(state: SessionState) -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let wm = WindowManager::new(tree.clone(), main.event_loop().clone(), Some(seat.clone()));
        let input = InputManager::new(seat.clone(), tree.clone(), main.event_loop().clone());
        tree.mutate(|t| {
            wm.set_output_bounds(t, Rect::new(0, 0, 1000, 800));
            input.set_bounds(t, Size::new(1000, 800));
        })
        .unwrap();
        let path =
            std::env::temp_dir().join(format!("lawn-input-dispatch-{}.conf", Uuid::generate()));
        let mut cfg = AcceleratorConfiguration::new(Some(path.clone()));
        cfg.initialize();
        let record = Rc::new(Record::default());
        let session = SessionController::new(None, None, state);
        let c = AcceleratorController::new(
            Rc::new(RefCell::new(cfg)),
            CommandContext {
                manager: Some(wm.clone()),
                cycle: Some(WindowCycleController::new(&wm)),
                session: Some(session),
                delegate: Some(record.clone()),
                ..Default::default()
            },
        );
        let next = Rc::new(Next::default());
        let settings = KeyboardSettings::with_system_files(Some(path.clone()), &[] as &[PathBuf]);
        settings.attach_seat_layouts(&seat);
        let layout = LayoutSwitch::for_settings(&seat, &settings);
        let filter = AcceleratorFilter::new(
            main.event_loop(),
            tree.clone(),
            seat.clone(),
            c.clone(),
            Some(layout),
            Some(next.clone()),
        );
        filter.install(&input);
        Self {
            main,
            _scene: scene,
            tree,
            wm,
            seat,
            input,
            c,
            filter,
            record,
            next,
            path,
            settings,
        }
    }
    fn window(&self, app: &str) -> Rc<Window> {
        self.tree
            .mutate(|t| {
                let id = t.create_surface();
                let w = self
                    .wm
                    .create_window(
                        t,
                        Some(id),
                        WindowInit {
                            application_id: app.into(),
                            requested_size: Size::new(300, 200),
                            ..Default::default()
                        },
                    )
                    .unwrap();
                w.set_bounds(t, Rect::new(30, 30, 300, 200));
                self.wm.activation().activate(t, Some(&w));
                w
            })
            .unwrap()
    }
    fn key(&self, k: u32, p: bool) {
        self.tree
            .mutate(|t| self.input.on_key(t, 1, k, p, KeyboardModifierLayout::Pc))
            .unwrap();
    }
    fn chord(&self, m: u32, k: u32) {
        self.key(m, true);
        self.key(k, true);
        self.key(k, false);
        self.key(m, false);
    }
}
impl Drop for F {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}
#[test]
fn meta_alone_after_keyboard_and_pointer_suppression() {
    let f = F::new(SessionState::Active);
    f.key(KEY_LEFTMETA, true);
    f.key(KEY_LEFTMETA, false);
    assert_eq!(*f.record.actions.borrow(), [ToggleAppList]);
    f.chord(KEY_LEFTMETA, KEY_A);
    assert_eq!(f.record.actions.borrow().len(), 1);
    f.key(KEY_LEFTMETA, true);
    f.tree
        .mutate(|t| {
            f.filter
                .pointer_button_in_tree(t, 1, PointF::default(), BTN_LEFT, true);
            f.filter
                .pointer_button_in_tree(t, 1, PointF::default(), BTN_LEFT, false);
        })
        .unwrap();
    f.key(KEY_LEFTMETA, false);
    assert_eq!(f.record.actions.borrow().len(), 1);
}
#[test]
fn window_maximize_snap_restore_fullscreen_minimize_close() {
    let f = F::new(SessionState::Active);
    let w = f.window("app");
    let closed = Rc::new(Cell::new(0));
    let c = closed.clone();
    w.set_close_callback(Some(Rc::new(move || c.set(c.get() + 1))));
    f.chord(KEY_LEFTMETA, 103);
    assert_eq!(w.state_type(), WindowStateType::Maximized);
    f.chord(KEY_LEFTMETA, 103);
    assert_eq!(w.state_type(), WindowStateType::Normal);
    f.chord(KEY_LEFTALT, 26);
    assert_eq!(w.state_type(), WindowStateType::PrimarySnapped);
    f.chord(KEY_LEFTALT, 26);
    assert_eq!(w.state_type(), WindowStateType::Normal);
    f.chord(KEY_LEFTMETA, KEY_F);
    assert_eq!(w.state_type(), WindowStateType::Fullscreen);
    f.chord(KEY_LEFTMETA, KEY_F);
    assert_eq!(w.state_type(), WindowStateType::Normal);
    f.chord(KEY_LEFTALT, 62);
    assert_eq!(closed.get(), 1);
    f.chord(KEY_LEFTALT, 12);
    assert_eq!(w.state_type(), WindowStateType::Minimized);
}
#[test]
fn media_and_screenshot_paths_are_controlled_and_consume_system_events() {
    let f = F::new(SessionState::Active);
    f.key(115, true);
    f.key(115, false);
    assert_eq!(*f.record.actions.borrow(), [VolumeUp]);
    assert!(f.next.keys.borrow().is_empty());
    f.key(99, true);
    f.key(99, false);
    assert_eq!(*f.record.actions.borrow(), [VolumeUp, StartCaptureMode]);
    f.chord(KEY_LEFTMETA, KEY_V);
    assert_eq!(
        f.record.actions.borrow().last(),
        Some(&ToggleClipboardHistory)
    );
    f.key(KEY_A, true);
    f.key(KEY_A, false);
    assert!(f.next.keys.borrow().contains(&(KEY_A, true)));
}
#[test]
fn secure_only_system_or_layout_not_normal_shortcuts() {
    let f = F::new(SessionState::Locked);
    assert!(
        f.tree
            .mutate(|t| f.filter.secure_key_in_tree(t, 1, 115, true))
            .unwrap()
    );
    assert_eq!(*f.record.actions.borrow(), [VolumeUp]);
    assert!(
        !f.tree
            .mutate(|t| f.filter.secure_key_in_tree(t, 2, KEY_F1, true))
            .unwrap()
    );
    assert!(
        !f.tree
            .mutate(|t| f.c.perform_without_key(t, StartCaptureMode))
            .unwrap()
    );
}
#[test]
fn without_window_swallowed_but_prevented_not_performed() {
    let f = F::new(SessionState::Active);
    let a = Accelerator::new(KEY_Up, META);
    f.tree
        .mutate(|t| {
            assert_eq!(
                f.c.restriction(t, ToggleMaximized),
                Restriction::PreventProcessingAndPropagation
            );
            assert!(f.c.process(t, a));
            assert!(!f.c.perform_without_key(t, ToggleMaximized));
            f.c.set_prevent_processing(true);
            assert!(!f.c.process(t, a));
            assert!(!f.c.perform_without_key(t, VolumeUp));
        })
        .unwrap();
    assert!(f.record.actions.borrow().is_empty());
}
#[test]
fn alt_tab_releases_accept_and_escape_cancels_real_mru() {
    let f = F::new(SessionState::Active);
    let first = f.window("first");
    let second = f.window("second");
    f.key(KEY_LEFTALT, true);
    f.key(KEY_TAB, true);
    f.key(KEY_TAB, false);
    assert!(f.c.context.cycle.as_ref().unwrap().is_cycling());
    f.key(KEY_LEFTALT, false);
    assert_eq!(f.wm.activation().active_window().unwrap().id(), first.id());
    f.key(KEY_LEFTALT, true);
    f.key(KEY_TAB, true);
    f.key(KEY_TAB, false);
    f.key(KEY_ESC, true);
    f.key(KEY_ESC, false);
    f.key(KEY_LEFTALT, false);
    assert_eq!(f.wm.activation().active_window().unwrap().id(), first.id());
    assert_ne!(first.id(), second.id());
}
#[test]
fn fullscreen_keeps_nonmeta_but_meta_and_preferred_can_run() {
    let f = F::new(SessionState::Active);
    let w = f.window("reader");
    let x = Accelerator::new(KEY_k, ALT);
    let y = Accelerator::new(KEY_j, META);
    f.c.configuration
        .borrow_mut()
        .add(ToggleClipboardHistory.id(), x);
    f.c.configuration
        .borrow_mut()
        .add(ToggleClipboardHistory.id(), y);
    f.chord(KEY_LEFTMETA, KEY_F);
    assert!(w.state().is_fullscreen());
    f.chord(KEY_LEFTALT, KEY_K);
    assert!(f.record.actions.borrow().is_empty());
    f.chord(KEY_LEFTMETA, KEY_J);
    assert_eq!(*f.record.actions.borrow(), [ToggleClipboardHistory]);
}
#[test]
fn touch_chains_to_original_event_sink() {
    let f = F::new(SessionState::Active);
    assert!(
        f.tree
            .mutate(|t| f.filter.touch_down_in_tree(t, 4, 0, PointF::default()))
            .unwrap()
    );
    assert_eq!(f.next.touch.get(), 1);
}
#[test]
fn super_space_changes_native_layout_without_launchpad_side_effect() {
    let f = F::new(SessionState::Active);
    assert!(f.settings.set_layouts(&["us".into(), "de".into()]));
    f.chord(KEY_LEFTMETA, 57);
    assert_eq!(f.seat.xkb_tracker().layout_name(), "de");
    assert!(f.record.actions.borrow().is_empty());
}
#[test]
fn repeated_system_key_and_stop_after_release() {
    let f = F::new(SessionState::Active);
    f.filter.set_key_repeat_settings(KeyRepeatSettings {
        enabled: true,
        delay: Duration::from_millis(4),
        interval: Duration::from_millis(3),
    });
    f.key(115, true);
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(3));
        f.main.event_loop().dispatch().unwrap();
    }
    let n = f.record.actions.borrow().len();
    assert!(n >= 2);
    f.key(115, false);
    for _ in 0..3 {
        std::thread::sleep(Duration::from_millis(3));
        f.main.event_loop().dispatch().unwrap();
    }
    assert_eq!(f.record.actions.borrow().len(), n);
}
#[test]
fn custom_command_never_spawns_without_supplied_launcher() {
    let f = F::new(SessionState::Active);
    let k = Accelerator::new(KEY_space, ALT);
    let mut c = f.c.configuration.borrow_mut();
    let slot = c
        .set_custom_command(None, "Fixture", "marker only")
        .unwrap();
    c.add(slot, k);
    drop(c);
    f.chord(KEY_LEFTALT, 57);
    assert_eq!(*f.record.commands.borrow(), ["marker only"]);
    let count = Rc::new(Cell::new(0));
    let saved = count.clone();
    let mut delegate =
        DBusAcceleratorDelegate::with_connection(|| panic!("test should not open a bus"));
    delegate.run_command("ignored");
    delegate.launch_command = Some(Rc::new(move |args| {
        assert_eq!(args, ["/bin/sh", "-c", "marker only"]);
        saved.set(saved.get() + 1);
    }));
    delegate.run_command("marker only");
    assert_eq!(count.get(), 1);
    let toggle = count.clone();
    delegate.launchpad_toggle = Some(Rc::new(move || toggle.set(toggle.get() + 1)));
    delegate.invoke(ToggleAppList);
    assert_eq!(count.get(), 2);
    assert_eq!(
        DelegateCall::for_action(TakePartialScreenshotToClipboard)
            .unwrap()
            .flag,
        Some(true)
    );
    assert_eq!(
        DelegateCall::for_action(StopScreenRecording)
            .unwrap()
            .method,
        "stopRecording"
    );
}
