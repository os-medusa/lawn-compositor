// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// CompositorShell keyboard/accelerator owner wiring with controlled callbacks.
use lawn_compositor::{
    accelerators::{
        actions::Action,
        configuration::AcceleratorConfiguration,
        controller::CommandContext,
        delegate::AcceleratorDelegate,
        hot_corner_settings::HotCornerSettings,
        runtime::{AuthKeyboardHooks, ShortcutRuntime},
    },
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    input::{
        event_sink::EventSink,
        input_manager::InputManager,
        keyboard_settings::KeyboardSettings,
        seat::Seat,
        types::{KeyRepeatSettings, KeyboardModifierLayout, ShortcutConvention},
    },
    scene::scene::Scene,
    wm::window_manager::{WindowInit, WindowManager},
};
use lawn_toolkit::base::{
    geometry::{PointF, Rect, Size},
    uuid::Uuid,
};
use std::{
    cell::{Cell, RefCell},
    fs,
    rc::Rc,
    time::Duration,
};
#[derive(Default)]
struct Recorder(RefCell<Vec<Action>>);
impl AcceleratorDelegate for Recorder {
    fn invoke(&self, a: Action) {
        self.0.borrow_mut().push(a);
    }
    fn run_command(&self, _: &str) {
        panic!("test never registers a shell command")
    }
}
struct Next(Rc<Cell<u32>>);
impl EventSink for Next {
    fn on_key(&self, _: i64, _: u32, _: bool) -> bool {
        self.0.set(self.0.get() + 1);
        false
    }
}
#[test]
fn subscriptions_keep_real_input_seat_filter_wm_and_auth_in_sync() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let tree = SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    let wm = WindowManager::new(tree.clone(), main.event_loop().clone(), Some(seat.clone()));
    let input = InputManager::new(seat.clone(), tree.clone(), main.event_loop().clone());
    let r = Rect::new(0, 0, 1200, 900);
    tree.mutate(|t| {
        wm.set_output_bounds(t, r);
        input.set_bounds(t, r.size());
        let id = t.create_surface();
        wm.create_window(
            t,
            Some(id),
            WindowInit {
                requested_size: Size::new(200, 100),
                ..Default::default()
            },
        )
        .unwrap();
    })
    .unwrap();
    let path =
        std::env::temp_dir().join(format!("lawn-shortcut-runtime-{}.conf", Uuid::generate()));
    let settings =
        KeyboardSettings::with_system_files(Some(path.clone()), &[] as &[std::path::PathBuf]);
    let corner = HotCornerSettings::new(Some(path.clone()));
    corner.set_corner("top-right", "toggle-show-desktop", 0);
    let cfg = Rc::new(RefCell::new(AcceleratorConfiguration::new(Some(
        path.clone(),
    ))));
    let seen = Rc::new(Cell::new(0));
    let next: Rc<dyn EventSink> = Rc::new(Next(seen.clone()));
    input.set_event_sink(Some(&next));
    let repeat = Rc::new(RefCell::new(Vec::new()));
    let rp = repeat.clone();
    let conventions = Rc::new(RefCell::new(Vec::new()));
    let cc = conventions.clone();
    let rec = Rc::new(Recorder::default());
    let runtime = ShortcutRuntime::attach(
        main.event_loop(),
        tree.clone(),
        &input,
        settings.clone(),
        cfg.clone(),
        Some(corner),
        CommandContext {
            manager: Some(wm.clone()),
            delegate: Some(rec.clone()),
            ..Default::default()
        },
        false,
        true,
        AuthKeyboardHooks {
            repeat: Some(Rc::new(move |r| rp.borrow_mut().push(r))),
            convention: Some(Rc::new(move |c| cc.borrow_mut().push(c))),
        },
    );
    assert_eq!(seat.shortcut_convention(), ShortcutConvention::Command);
    assert_eq!(cfg.borrow().convention(), ShortcutConvention::Command);
    assert_eq!(*conventions.borrow(), [ShortcutConvention::Command]);
    assert_eq!(*repeat.borrow(), [KeyRepeatSettings::default()]);
    settings.set_repeat_delay(321);
    assert_eq!(seat.key_repeat_settings().delay, Duration::from_millis(321));
    assert_eq!(repeat.borrow().len(), 2);
    assert!(settings.set_shortcut_convention("pc"));
    assert_eq!(seat.shortcut_convention(), ShortcutConvention::Pc);
    assert_eq!(cfg.borrow().convention(), ShortcutConvention::Pc);
    assert!(settings.set_layouts(&["us".into(), "de".into()]));
    assert!(
        !runtime
            .controller
            .configuration
            .borrow()
            .uses_positional_lookup()
    );
    tree.mutate(|t| {
        for (c, p) in [(125, true), (57, true), (57, false), (125, false)] {
            input.on_key(t, 9, c, p, KeyboardModifierLayout::Pc);
        }
        input.on_pointer_motion_logical(t, 10, PointF::new(1199., 0.));
    })
    .unwrap();
    assert_eq!(settings.layout(), "de");
    assert!(cfg.borrow().uses_positional_lookup());
    assert!(wm.show_desktop().is_active());
    assert!(rec.0.borrow().is_empty());
    // The owner assembles the native non-login input chain. The actual overview
    // consumes this otherwise unbound key; it must not reach the next handler.
    use lawn_compositor::scene::overview_node::OverviewNode;
    let node = scene
        .root()
        .add_child(OverviewNode::create(Some(Box::new(|| 0))))
        .unwrap();
    wm.overview().set_nodes(Some(node), None);
    tree.mutate(|t| {
        if wm.show_desktop().is_active() {
            wm.show_desktop().toggle(t, false);
        }
        assert!(wm.overview().enter(t));
        let n = seen.get();
        input.on_key(t, 11, 30, true, KeyboardModifierLayout::Pc);
        input.on_key(t, 12, 30, false, KeyboardModifierLayout::Pc);
        assert_eq!(seen.get(), n);
        wm.overview().exit_immediately(t);
        input.on_key(t, 13, 30, true, KeyboardModifierLayout::Pc);
        input.on_key(t, 14, 30, false, KeyboardModifierLayout::Pc);
        assert_eq!(seen.get(), n + 2);
    })
    .unwrap();
    drop(runtime);
    assert!(Rc::ptr_eq(&input.event_sink().unwrap(), &next));
    let n = conventions.borrow().len();
    settings.set_shortcut_convention("command");
    assert_eq!(conventions.borrow().len(), n);
    fs::remove_file(path).unwrap();
}
