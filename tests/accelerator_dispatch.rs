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
    compositor::fence_watch::SurfaceDispatcher,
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
    keyboard: RefCell<Vec<(Action, Accelerator)>>,
}
impl AcceleratorDelegate for Record {
    fn invoke(&self, a: Action) {
        self.actions.borrow_mut().push(a);
    }
    fn invoke_key(&self, a: Action, key: Accelerator) {
        self.keyboard.borrow_mut().push((a, key));
        self.invoke(a);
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
fn screenshot_requires_key_origin_and_never_repeats() {
    let f = F::new(SessionState::Active);
    for action in [
        TakeScreenshot,
        TakeScreenshotToClipboard,
        TakePartialScreenshot,
        TakePartialScreenshotToClipboard,
        StartCaptureMode,
        StopScreenRecording,
    ] {
        assert!(
            !f.tree
                .mutate(|t| f.c.perform_without_key(t, action))
                .unwrap()
        );
    }
    assert!(f.record.actions.borrow().is_empty());
    f.key(99, true);
    f.key(99, true); // repeated press while the same physical key is held
    f.key(99, false);
    f.chord(KEY_LEFTSHIFT, 99);
    assert_eq!(
        *f.record.actions.borrow(),
        [StartCaptureMode, TakeScreenshot]
    );
    let keys = f.record.keyboard.borrow();
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].1.keysym, xkbcommon::xkb::keysyms::KEY_Print);
    assert_eq!(keys[0].1.modifiers(), 0);
    assert_eq!(keys[1].1.modifiers(), SHIFT);
    assert!(!f.c.repeatable(keys[0].1));
    assert!(!f.c.repeatable(keys[1].1));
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
fn drag_test_buffer() -> Rc<dyn lawn_compositor::compositor::surface::SurfaceBuffer> {
    use lawn_compositor::{compositor::shm_pool::ShmPool, render::texture::PixelFormat};
    let size = Size::new(300, 200);
    let file = fs::File::from(
        rustix::fs::memfd_create("lawn-switch-drag", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    let bytes = size.width * size.height * 4;
    file.set_len(bytes as u64).unwrap();
    let pool = ShmPool::create(file.into(), bytes).unwrap();
    Rc::new(
        pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
            .unwrap(),
    )
}
fn map_drag_windows(
    f: &F,
    windows: &[&Window],
) -> Vec<Rc<dyn lawn_compositor::compositor::surface::SurfaceBuffer>> {
    use lawn_toolkit::base::geometry::Point;
    f._scene.set_size(Size::new(1000, 800));
    let buffers: Vec<_> = windows.iter().map(|_| drag_test_buffer()).collect();
    f.tree
        .mutate(|t| {
            for (window, buffer) in windows.iter().zip(&buffers) {
                let id = window.root_surface().unwrap();
                t.surface_mut(id)
                    .unwrap()
                    .attach(Some(buffer), Point::default());
                t.commit(id);
                window.set_bounds(t, Rect::new(30, 30, 300, 200));
            }
            f.wm.activation().activate(t, windows.last().copied());
        })
        .unwrap();
    buffers
}
fn start_native_drag(
    f: &F,
    origin: &Window,
) -> Rc<lawn_compositor::clipboard::selection::DataSource> {
    use lawn_compositor::{
        clipboard::selection::{DataSource, DataSourceDelegate},
        input::types::button_flag_from_evdev,
    };
    struct Data;
    impl DataSourceDelegate for Data {
        fn send(&self, _: &[u8], _: std::os::fd::OwnedFd) {}
    }
    let source = DataSource::new(Rc::new(Data));
    source.offer("text/plain");
    f.tree
        .mutate(|t| {
            f.input
                .on_pointer_motion_logical(t, 1, PointF::new(120., 120.));
            f.input.on_pointer_button(t, 2, BTN_LEFT, true);
            let root = origin.root_surface().unwrap();
            assert_eq!(f.seat.pointer_grab_surface(), Some(root));
            assert!(f.seat.drag().start(
                t,
                root,
                None,
                Some(source.clone()),
                3,
                button_flag_from_evdev(BTN_LEFT),
            ));
            assert_eq!(f.seat.drag().target(), Some(root));
        })
        .unwrap();
    source
}
#[test]
fn native_data_drag_cycles_apps_and_refreshes_stationary_drop_target() {
    use lawn_compositor::input::drag::DragOfferState;
    let f = F::new(SessionState::Active);
    let destination = f.window("destination");
    let origin = f.window("origin");
    let _buffers = map_drag_windows(&f, &[&destination, &origin]);
    let (_keyboard, client) = f.client(&origin);
    let cycle = f.c.context.cycle.as_ref().unwrap();
    // A modifier delivered before the grab still needs its matching release.
    f.key(KEY_LEFTALT, true);
    let source = start_native_drag(&f, &origin);
    let old_offer = f.seat.drag().create_offer(false).unwrap();
    old_offer.accept(Some(b"text/plain"));
    old_offer.set_actions(3, 2);

    f.key(KEY_TAB, true);
    f.key(KEY_TAB, false);
    assert!(cycle.is_cycling());
    // A destructive ordinary accelerator is not available in a data grab.
    f.chord(KEY_LEFTMETA, KEY_L);
    f.key(KEY_Q, true);
    f.key(KEY_Q, false);
    assert!(f.record.actions.borrow().is_empty());
    assert!(cycle.is_cycling());
    f.key(KEY_LEFTALT, false);
    assert!(!cycle.is_cycling());
    assert_eq!(
        f.wm.activation().active_window().unwrap().id(),
        destination.id()
    );
    assert!(f.seat.drag().grabs_input());
    assert_eq!(f.seat.drag().origin(), origin.root_surface());
    assert_eq!(f.seat.drag().target(), destination.root_surface());
    assert_eq!(old_offer.state(), DragOfferState::Cancelled);
    assert_eq!(client.0.take(), [(KEY_LEFTALT, true), (KEY_LEFTALT, false)]);

    let offer = f.seat.drag().create_offer(false).unwrap();
    offer.accept(Some(b"text/plain"));
    offer.set_actions(3, 2);
    assert!(f.seat.drag().target_accepts_drop());
    let _dropped = f
        .seat
        .drag()
        .dropped
        .connect(|offer| assert!(offer.finish()));
    f.tree
        .mutate(|t| f.input.on_pointer_button(t, 3, BTN_LEFT, false))
        .unwrap();
    assert_eq!(offer.state(), DragOfferState::Finished);
    assert!(!source.alive());
    assert!(!f.seat.drag().busy());
    assert!(f.seat.pressed_keys().is_empty());
}
#[test]
fn native_data_drag_escape_cancels_cycle_and_respects_shortcut_inhibitor() {
    struct Inhibitor(Option<SurfaceId>);
    impl ShortcutsInhibitorDelegate for Inhibitor {
        fn inhibited_surface(&self) -> Option<SurfaceId> {
            self.0
        }
        fn on_inhibitor_activated(&self) {}
        fn on_inhibitor_deactivated(&self) {}
    }
    let f = F::new(SessionState::Active);
    let destination = f.window("destination");
    let origin = f.window("origin");
    let _buffers = map_drag_windows(&f, &[&destination, &origin]);
    let (_keyboard, client) = f.client(&origin);
    let source = start_native_drag(&f, &origin);
    let cycle = f.c.context.cycle.as_ref().unwrap();
    let inhibitor: Rc<dyn ShortcutsInhibitorDelegate> = Rc::new(Inhibitor(origin.root_surface()));
    f.tree
        .mutate(|t| assert!(f.seat.shortcuts_inhibition().add(t, &*f.seat, &inhibitor)))
        .unwrap();
    assert!(f.seat.shortcuts_inhibition().is_active());
    f.chord(KEY_LEFTALT, KEY_TAB);
    assert!(!cycle.is_cycling());
    assert!(client.0.borrow().is_empty());
    f.tree
        .mutate(|t| f.seat.shortcuts_inhibition().remove(t, &inhibitor))
        .unwrap();

    let offer = f.seat.drag().create_offer(false).unwrap();
    offer.accept(Some(b"text/plain"));
    offer.set_actions(3, 1);
    assert_eq!(offer.action(), 1);
    f.key(KEY_LEFTALT, true);
    f.key(KEY_LEFTSHIFT, true);
    // Keep native drag action negotiation on the physical modifier state.
    assert_eq!(offer.action(), 2);
    f.key(KEY_TAB, true);
    f.key(KEY_TAB, false);
    assert!(cycle.is_cycling());
    f.key(KEY_ESC, true);
    f.key(KEY_ESC, false);
    f.key(KEY_LEFTSHIFT, false);
    f.key(KEY_LEFTALT, false);
    assert!(!cycle.is_cycling());
    assert!(!f.seat.drag().busy());
    assert!(!source.alive());
    assert_eq!(f.wm.activation().active_window().unwrap().id(), origin.id());
    assert!(client.0.borrow().is_empty());
    assert!(f.seat.pressed_keys().is_empty());
    f.tree
        .mutate(|t| f.input.on_pointer_button(t, 3, BTN_LEFT, false))
        .unwrap();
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

    // The actual single-shot timer can expire in a nested event-loop
    // dispatch while the hierarchy is held. First prove the deferred
    // repeat still runs exactly once if its admission remains current.
    f.key(115, true);
    let n = f.record.actions.borrow().len();
    f.tree
        .mutate(|_| {
            std::thread::sleep(Duration::from_millis(12));
            f.main.event_loop().dispatch().unwrap();
            assert_eq!(f.record.actions.borrow().len(), n);
        })
        .unwrap();
    assert_eq!(f.record.actions.borrow().len(), n + 1);
    assert_eq!(f.record.actions.borrow().last(), Some(&VolumeUp));
    f.key(115, false);

    // Releasing the physical key, pressing a different repeatable key,
    // or disabling repeat after the timeout but before its deferred
    // turn must revoke it. No extra dispatch or resurrected timer.
    for cancel in 0..3 {
        f.filter.set_key_repeat_settings(KeyRepeatSettings {
            enabled: true,
            delay: Duration::from_millis(4),
            interval: Duration::from_millis(3),
        });
        f.key(115, true);
        let before = f.record.actions.borrow().len();
        f.tree
            .mutate(|t| {
                std::thread::sleep(Duration::from_millis(12));
                f.main.event_loop().dispatch().unwrap();
                assert_eq!(f.record.actions.borrow().len(), before);
                match cancel {
                    0 => f.input.on_key(t, 2, 115, false, KeyboardModifierLayout::Pc),
                    1 => f.input.on_key(t, 2, 114, true, KeyboardModifierLayout::Pc),
                    _ => f.filter.set_key_repeat_settings(KeyRepeatSettings {
                        enabled: false,
                        delay: Duration::from_millis(4),
                        interval: Duration::from_millis(3),
                    }),
                };
            })
            .unwrap();
        let expected = before + usize::from(cancel == 1);
        assert_eq!(f.record.actions.borrow().len(), expected);
        if cancel == 1 {
            assert_eq!(f.record.actions.borrow().last(), Some(&VolumeDown));
            f.key(114, false);
        }
        if cancel != 0 {
            f.key(115, false);
        }
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(4));
            f.main.event_loop().dispatch().unwrap();
        }
        assert_eq!(f.record.actions.borrow().len(), expected);
    }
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

use lawn_compositor::{
    accelerators::{
        configuration::ConfigResult, filter::uses_positional_shortcuts, service::AcceleratorService,
    },
    compositor::sub_surface::SurfaceId,
    input::{
        keyboard::Keyboard,
        keyboard_delegate::{KeyboardDelegate, PressedKeys},
        shortcuts_inhibition::ShortcutsInhibitorDelegate,
        types::{KeyboardModifiers, ShortcutConvention},
    },
};
#[derive(Default)]
struct ClientKeys(RefCell<Vec<(u32, bool)>>);
impl KeyboardDelegate for ClientKeys {
    fn can_accept_keyboard_events_for_surface(&self, _: SurfaceId) -> bool {
        true
    }
    fn on_keyboard_enter(&self, _: SurfaceId, _: &PressedKeys) {}
    fn on_keyboard_leave(&self, _: SurfaceId) {}
    fn on_keyboard_key(&self, _: i64, code: u32, pressed: bool) -> u32 {
        self.0.borrow_mut().push((code, pressed));
        1
    }
    fn on_keyboard_modifiers(&self, _: KeyboardModifiers) {}
    fn on_key_repeat_settings_changed(&self, _: KeyRepeatSettings) {}
    fn on_keyboard_layout_updated(&self, _: &str) {}
}
impl F {
    fn layout(&self, layouts: &[&str], active: &str) {
        assert!(self.seat.set_keyboard_layouts(
            &layouts.iter().map(|x| x.to_string()).collect::<Vec<_>>(),
            active
        ));
        self.c
            .set_positional_lookup(uses_positional_shortcuts(&self.seat.xkb_tracker()));
    }
    fn client(&self, w: &Window) -> (Rc<Keyboard>, Rc<ClientKeys>) {
        let client = Rc::new(ClientKeys::default());
        let kb = self
            .tree
            .mutate(|t| {
                self.seat.set_focused_surface(t, w.root_surface(), false);
                Keyboard::new(t, &self.seat, client.clone())
            })
            .unwrap();
        (kb, client)
    }
    fn chord2(&self, m1: u32, m2: u32, key: u32) {
        self.key(m1, true);
        self.chord(m2, key);
        self.key(m1, false);
    }
}
#[test]
fn system_chords_across_scripts_keep_native_client_keymap() {
    use xkbcommon::xkb::keysyms::KEY_v;
    let f = F::new(SessionState::Active);
    let w = f.window("client");
    let (_kb, client) = f.client(&w);
    let seen = Rc::new(Cell::new(0));
    let observation = seen.clone();
    *f.filter.key_pressed.borrow_mut() = Some(Rc::new(move |a| {
        if a.evdev_code == KEY_V {
            observation.set(a.keysym)
        }
    }));
    let mut count = 0;
    for layout in ["ru", "gr", "ara", "il"] {
        for list in [vec![layout], vec!["us", layout], vec![layout, "us"]] {
            f.layout(&list, layout);
            let native = f.seat.xkb_tracker().base_keysym(KEY_V);
            assert_ne!(native, 0);
            assert_ne!(native, KEY_v);
            f.chord(KEY_LEFTMETA, KEY_V);
            count += 1;
            assert_eq!(f.record.actions.borrow().len(), count);
            assert_eq!(
                f.record.actions.borrow().last(),
                Some(&ToggleClipboardHistory)
            );
            assert_eq!(seen.get(), native);
            assert_eq!(
                client.0.take(),
                [(KEY_LEFTMETA, true), (KEY_LEFTMETA, false)]
            );
            f.key(KEY_V, true);
            f.key(KEY_V, false);
            assert_eq!(client.0.take(), [(KEY_V, true), (KEY_V, false)]);
            assert_eq!(f.seat.client_xkb_tracker().base_keysym(KEY_V), native);
            f.chord2(KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_V);
            assert_eq!(f.record.actions.borrow().len(), count);
            client.0.take();
        }
    }
    f.layout(&["gr"], "gr");
    f.chord2(KEY_LEFTMETA, KEY_RIGHTALT, KEY_V);
    assert_eq!(f.record.actions.borrow().len(), count);
    f.layout(&["ru", "us"], "ru");
    f.seat.set_shortcut_convention(ShortcutConvention::Command);
    f.c.configuration
        .borrow_mut()
        .set_convention(ShortcutConvention::Command);
    f.chord2(KEY_LEFTCTRL, KEY_LEFTALT, KEY_V);
    assert_eq!(f.record.actions.borrow().len(), count + 1);
    f.chord(KEY_LEFTALT, KEY_V);
    assert_eq!(f.record.actions.borrow().len(), count + 1);
}
#[test]
fn resolves_configured_azerty_and_dvorak_not_qwerty_punctuation() {
    let f = F::new(SessionState::Active);
    let service = AcceleratorService::new(f.c.clone(), Some(&f.seat), f.tree.clone());
    let mut cfg = f.c.configuration.borrow_mut();
    let slot = cfg.set_custom_command(None, "Test", "record only").unwrap();
    assert_eq!(
        cfg.add(slot, Accelerator::new(xkbcommon::xkb::keysyms::KEY_q, META)),
        ConfigResult::Success
    );
    drop(cfg);
    for active in ["fr", "ru"] {
        f.layout(&["ru", "fr"], active);
        let json = lawn_toolkit::base::json::Value::parse(&service.describe(KEY_A, 0)).unwrap();
        assert_eq!(json["keyName"].as_str(""), "q");
        let count = f.record.commands.borrow().len();
        f.chord(KEY_LEFTMETA, KEY_A);
        assert_eq!(f.record.commands.borrow().len(), count + 1);
        f.chord(KEY_LEFTMETA, KEY_Q);
        assert_eq!(f.record.commands.borrow().len(), count + 1);
    }
    for active in ["us-dvorak", "ru"] {
        f.layout(&["ru", "us-dvorak"], active);
        let count = f.record.actions.borrow().len();
        f.chord(KEY_LEFTMETA, KEY_DOT);
        assert_eq!(f.record.actions.borrow().len(), count + 1);
        f.chord(KEY_LEFTMETA, KEY_V);
        assert_eq!(f.record.actions.borrow().len(), count + 1);
    }
}
#[test]
fn explicit_native_binding_precedes_latin_and_recorded_binding_travels() {
    let f = F::new(SessionState::Active);
    let service = AcceleratorService::new(f.c.clone(), Some(&f.seat), f.tree.clone());
    f.layout(&["ru", "us"], "ru");
    let native = f.seat.xkb_tracker().base_keysym(KEY_V);
    let slot =
        f.c.configuration
            .borrow_mut()
            .set_custom_command(None, "Test", "record only")
            .unwrap();
    assert_eq!(
        f.c.configuration
            .borrow_mut()
            .add(slot, Accelerator::new(native, META)),
        ConfigResult::Success
    );
    f.chord(KEY_LEFTMETA, KEY_V);
    assert_eq!(f.record.commands.borrow().len(), 1);
    assert!(f.record.actions.borrow().is_empty());
    f.layout(&["ru", "us"], "us");
    f.chord(KEY_LEFTMETA, KEY_V);
    assert_eq!(*f.record.actions.borrow(), [ToggleClipboardHistory]);
    f.layout(&["ru", "us"], "ru");
    let json =
        lawn_toolkit::base::json::Value::parse(&service.add("toggle-app-list", KEY_K, 0, META))
            .unwrap();
    assert_eq!(json["result"].as_str(""), "success");
    for active in ["ru", "us"] {
        f.layout(&["ru", "us"], active);
        let n = f.record.actions.borrow().len();
        f.chord(KEY_LEFTMETA, KEY_K);
        assert_eq!(f.record.actions.borrow().len(), n + 1);
        assert_eq!(f.record.actions.borrow().last(), Some(&ToggleAppList));
    }
    assert_eq!(
        lawn_toolkit::base::json::Value::parse(&service.remove("toggle-app-list", KEY_k, META))
            .unwrap()["result"]
            .as_str(""),
        "success"
    );
}
#[test]
fn native_but_ineligible_binding_does_not_fall_back_to_clipboard() {
    let f = F::new(SessionState::Active);
    f.layout(&["ru"], "ru");
    assert_eq!(
        f.c.configuration.borrow_mut().add(
            CloseWindow.id(),
            Accelerator::new(f.seat.xkb_tracker().base_keysym(KEY_V), META)
        ),
        ConfigResult::Success
    );
    f.chord(KEY_LEFTMETA, KEY_V);
    assert!(f.record.actions.borrow().is_empty());
}
#[test]
fn repeat_stops_on_physical_release_after_switching_xkb_group() {
    let f = F::new(SessionState::Active);
    f.filter.set_key_repeat_settings(KeyRepeatSettings {
        enabled: true,
        delay: Duration::from_millis(4),
        interval: Duration::from_millis(3),
    });
    f.layout(&["ru", "us"], "ru");
    assert_eq!(
        f.c.configuration
            .borrow_mut()
            .add(VolumeUp.id(), Accelerator::new(KEY_j, META)),
        ConfigResult::Success
    );
    f.key(KEY_LEFTMETA, true);
    f.key(KEY_J, true);
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(3));
        f.main.event_loop().dispatch().unwrap();
    }
    assert!(f.record.actions.borrow().len() >= 2);
    f.layout(&["ru", "us"], "us");
    f.key(KEY_J, false);
    let n = f.record.actions.borrow().len();
    for _ in 0..4 {
        std::thread::sleep(Duration::from_millis(3));
        f.main.event_loop().dispatch().unwrap();
    }
    assert_eq!(f.record.actions.borrow().len(), n);
    f.key(KEY_LEFTMETA, false);
}
#[test]
fn focused_shortcut_inhibitor_receives_media_and_releases_on_meta_escape() {
    struct Inhibitor(Option<SurfaceId>, Cell<bool>);
    impl ShortcutsInhibitorDelegate for Inhibitor {
        fn inhibited_surface(&self) -> Option<SurfaceId> {
            self.0
        }
        fn on_inhibitor_activated(&self) {
            self.1.set(true)
        }
        fn on_inhibitor_deactivated(&self) {
            self.1.set(false)
        }
    }
    let f = F::new(SessionState::Active);
    let w = f.window("client");
    let (_kb, client) = f.client(&w);
    let i = Rc::new(Inhibitor(w.root_surface(), Cell::new(false)));
    let delegate: Rc<dyn ShortcutsInhibitorDelegate> = i.clone();
    f.tree
        .mutate(|t| assert!(f.seat.shortcuts_inhibition().add(t, &*f.seat, &delegate)))
        .unwrap();
    assert!(i.1.get());
    f.layout(&["ru", "us"], "ru");
    f.chord(KEY_LEFTMETA, KEY_V);
    assert!(f.record.actions.borrow().is_empty());
    assert_eq!(client.0.take().len(), 4);
    f.chord(KEY_LEFTMETA, 103);
    assert_eq!(w.state_type(), WindowStateType::Normal);
    f.chord(KEY_LEFTALT, KEY_TAB);
    assert!(!f.c.context.cycle.as_ref().unwrap().is_cycling());
    assert_eq!(client.0.take().len(), 8);
    f.key(115, true);
    f.key(115, false);
    assert_eq!(client.0.take().len(), 2);
    assert!(f.record.actions.borrow().is_empty());
    f.chord(KEY_LEFTMETA, KEY_ESC);
    assert!(!i.1.get());
    assert_eq!(
        client.0.take(),
        [(KEY_LEFTMETA, true), (KEY_LEFTMETA, false)]
    );
    f.chord(KEY_LEFTMETA, 103);
    assert_eq!(w.state_type(), WindowStateType::Maximized);
    f.tree
        .mutate(|t| {
            f.seat
                .shortcuts_inhibition()
                .on_pointer_pressed(t, &*f.seat, w.root_surface());
            assert!(i.1.get());
            f.seat.shortcuts_inhibition().remove(t, &delegate);
        })
        .unwrap();
    client.0.take();
    f.chord(KEY_LEFTMETA, KEY_ESC);
    assert_eq!(client.0.take().len(), 4);
}
#[test]
fn original_chromium_menu_zoom_matrix_on_live_xkb() {
    use ShortcutConvention::{Command, Pc};
    use lawn_compositor::accelerators::menu_shortcut::{
        MenuShortcutContext, MenuShortcutPress, menu_shortcut_can_match, pressed_key,
    };
    let f = F::new(SessionState::Active);
    let key = Rc::new(Cell::new(None));
    let seen = key.clone();
    *f.filter.key_pressed.borrow_mut() = Some(Rc::new(move |a| seen.set(Some(a))));
    let entries = |convention, modifiers: &[u32], code| {
        key.set(None);
        for &m in modifiers {
            f.key(m, true);
        }
        f.key(code, true);
        let a = key.get().unwrap();
        let mut result = String::new();
        if menu_shortcut_can_match(a.keysym, a.modifiers()) {
            let lookup = |k| f.c.configuration.borrow().find(k);
            let p = MenuShortcutPress::new(
                MenuShortcutContext {
                    convention,
                    terminal: false,
                    binds_command: false,
                    lookup: Some(&lookup),
                },
                pressed_key(&f.seat.xkb_tracker(), a.keysym, a.modifiers(), a.evdev_code),
            );
            for symbol in ["+", "-", "0", "?"] {
                if p.matches(symbol, CONTROL) {
                    result.push_str(symbol)
                }
            }
        }
        f.key(code, false);
        for &m in modifiers.iter().rev() {
            f.key(m, false);
        }
        result
    };
    let cmd = &[KEY_LEFTMETA][..];
    let ctrl = &[KEY_LEFTCTRL][..];
    for (conv, mods, code, expected) in [
        (Command, cmd, 13, "+"),
        (Command, &[KEY_LEFTMETA, KEY_LEFTSHIFT], 13, "+"),
        (Command, cmd, 78, "+"),
        (Command, cmd, 12, "-"),
        (Command, cmd, 74, "-"),
        (Command, cmd, KEY_0, "0"),
        (Command, ctrl, 13, ""),
        (Pc, ctrl, 13, "+"),
        (Pc, &[KEY_RIGHTCTRL, KEY_RIGHTSHIFT], 13, "+"),
        (Pc, ctrl, 12, "-"),
        (Command, &[KEY_LEFTMETA, KEY_LEFTSHIFT], KEY_SLASH, "?"),
        (Command, cmd, KEY_SLASH, ""),
    ] {
        assert_eq!(entries(conv, mods, code), expected);
    }
    f.key(KEY_NUMLOCK, true);
    f.key(KEY_NUMLOCK, false);
    assert_eq!(entries(Command, cmd, 78), "+");
    assert_eq!(entries(Command, cmd, 74), "-");
    f.key(KEY_NUMLOCK, true);
    f.key(KEY_NUMLOCK, false);
    f.layout(&["de"], "de");
    assert_eq!(entries(Command, cmd, KEY_RIGHTBRACE), "+");
    assert_eq!(entries(Command, cmd, KEY_SLASH), "-");
    assert_eq!(entries(Command, cmd, 13), "");
}
#[test]
fn fixed_size_window_keeps_original_state_but_can_exit_fullscreen() {
    let f = F::new(SessionState::Active);
    let w = f.window("fixed");
    w.set_resizable(false);
    f.chord(KEY_LEFTMETA, 103);
    assert_eq!(w.state_type(), WindowStateType::Normal);
    f.chord(KEY_LEFTMETA, KEY_F);
    assert_eq!(w.state_type(), WindowStateType::Normal);
    f.tree.mutate(|t| w.set_fullscreen(t, true)).unwrap();
    assert_eq!(w.state_type(), WindowStateType::Fullscreen);
    f.chord(KEY_LEFTMETA, KEY_F);
    assert_eq!(w.state_type(), WindowStateType::Normal);
}
#[test]
fn swallowed_keys_and_system_releases_never_reach_keyboard_client() {
    let f = F::new(SessionState::Active);
    let w = f.window("client");
    let (_kb, client) = f.client(&w);
    f.chord(KEY_LEFTMETA, 103);
    assert_eq!(
        client.0.take(),
        [(KEY_LEFTMETA, true), (KEY_LEFTMETA, false)]
    );
    f.chord(KEY_LEFTCTRL, KEY_C);
    assert_eq!(
        client.0.take(),
        [
            (KEY_LEFTCTRL, true),
            (KEY_C, true),
            (KEY_C, false),
            (KEY_LEFTCTRL, false)
        ]
    );
    f.key(115, true);
    f.key(115, false);
    f.chord(KEY_LEFTSHIFT, 224);
    for code in [113, 248, 230] {
        f.key(code, true);
        f.key(code, false);
    }
    assert_eq!(
        client.0.take(),
        [(KEY_LEFTSHIFT, true), (KEY_LEFTSHIFT, false)]
    );
    assert_eq!(
        *f.record.actions.borrow(),
        [
            VolumeUp,
            VolumeMuteToggle,
            MicrophoneMuteToggle,
            KeyboardBrightnessUp
        ]
    );
    f.key(164, true);
    f.key(164, false);
    assert!(client.0.take().is_empty());
    assert_eq!(f.record.actions.borrow().last(), Some(&MediaPlayPause));
}

#[test]
fn real_desk_shortcuts_add_switch_send_pin_remove_in_both_conventions() {
    let f = F::new(SessionState::Active);
    let w = f.window("desk-app");
    let d = f.wm.desks();
    let check_assignment =
        |index: i32| assert_eq!(d.desk_of(&w).unwrap().id(), d.desk_at(index).unwrap().id());
    f.chord2(KEY_LEFTMETA, KEY_LEFTSHIFT, 13);
    assert_eq!((d.desks().len(), d.active_desk_index()), (2, 1));
    assert!(!w.is_visible());
    f.chord(KEY_LEFTMETA, 26);
    assert_eq!(d.active_desk_index(), 0);
    assert_eq!(f.wm.activation().active_window().unwrap().id(), w.id());
    f.chord2(KEY_LEFTMETA, KEY_LEFTSHIFT, 27);
    assert_eq!(d.active_desk_index(), 0);
    check_assignment(1);
    f.chord2(KEY_LEFTMETA, KEY_LEFTSHIFT, 3);
    assert_eq!(d.active_desk_index(), 1);
    assert_eq!(f.wm.activation().active_window().unwrap().id(), w.id());
    f.chord2(KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_A);
    assert!(d.is_visible_on_all_desks(&w));
    f.chord2(KEY_LEFTMETA, KEY_LEFTSHIFT, KEY_A);
    check_assignment(1);
    f.chord2(KEY_LEFTMETA, KEY_LEFTSHIFT, 12);
    assert_eq!(d.desks().len(), 1);
    assert!(w.is_visible());
    f.seat.set_shortcut_convention(ShortcutConvention::Command);
    f.c.configuration
        .borrow_mut()
        .set_convention(ShortcutConvention::Command);
    f.chord2(KEY_LEFTCTRL, KEY_LEFTALT, 13);
    assert_eq!((d.desks().len(), d.active_desk_index()), (2, 1));
    f.chord2(KEY_LEFTCTRL, KEY_LEFTALT, 26);
    assert_eq!(d.active_desk_index(), 0);
    f.chord2(KEY_LEFTCTRL, KEY_LEFTALT, 3);
    assert_eq!(d.active_desk_index(), 1);
    f.chord2(KEY_LEFTCTRL, KEY_LEFTALT, 2);
    f.chord(KEY_LEFTCTRL, 106);
    f.chord(KEY_LEFTCTRL, 3);
    assert_eq!(d.active_desk_index(), 0);
    f.key(KEY_LEFTCTRL, true);
    f.chord2(KEY_LEFTALT, KEY_LEFTSHIFT, 27);
    f.key(KEY_LEFTCTRL, false);
    check_assignment(1);
    f.chord2(KEY_LEFTCTRL, KEY_LEFTALT, 12);
    assert_eq!(d.desks().len(), 1);
}
#[test]
fn real_overview_blocks_window_chords_until_exiting() {
    use lawn_compositor::scene::overview_node::OverviewNode;
    use lawn_compositor::wm::overview::overview_controller::State;
    let f = F::new(SessionState::Active);
    let o = f.wm.overview();
    let node = f
        ._scene
        .root()
        .add_child(OverviewNode::create(Some(Box::new(|| 0))))
        .unwrap();
    o.set_nodes(Some(node), None);
    let w = f.window("ordinary");
    let closed = Rc::new(Cell::new(0));
    let n = closed.clone();
    w.set_close_callback(Some(Rc::new(move || n.set(n.get() + 1))));
    assert!(f.tree.mutate(|t| o.enter(t)).unwrap());
    f.chord(KEY_LEFTMETA, 103);
    f.chord(KEY_LEFTALT, 62);
    assert_eq!(w.state_type(), WindowStateType::Normal);
    assert_eq!(closed.get(), 0);
    f.chord(KEY_LEFTMETA, KEY_TAB);
    assert_eq!(o.state(), State::Exiting);
    f.chord(KEY_LEFTMETA, 103);
    assert_eq!(w.state_type(), WindowStateType::Maximized);
    f.tree.mutate(|t| o.exit_immediately(t)).unwrap();
    o.set_nodes(None, None);
}
