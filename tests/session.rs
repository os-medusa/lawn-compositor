// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::main_loop::MainLoop,
    input::{event_sink::EventSink, session_gate::SessionGate},
    scene::{node::Node, scene::Scene},
    session::{
        secure_container::{SecureContainer, SecureOutput},
        session_controller::{SessionController, SessionDelegate},
        session_state::{SessionObserver, SessionState},
    },
};
use lawn_toolkit::base::{
    geometry::{Rect, Size},
    uuid::Uuid,
};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::PathBuf,
    rc::Rc,
};
#[derive(Default)]
struct Delegate {
    blocked: Cell<u32>,
    unblocked: Cell<u32>,
}
impl SessionDelegate for Delegate {
    fn on_session_blocked(&self) {
        self.blocked.set(self.blocked.get() + 1);
    }
    fn on_session_unblocked(&self) {
        self.unblocked.set(self.unblocked.get() + 1);
    }
}
#[derive(Default)]
struct Observer {
    states: RefCell<Vec<SessionState>>,
    outputs: Cell<u32>,
    sleep: RefCell<Vec<bool>>,
    seat: RefCell<Vec<bool>>,
}
impl SessionObserver for Observer {
    fn on_session_state_changed(&self, state: SessionState) {
        self.states.borrow_mut().push(state);
    }
    fn on_session_outputs_changed(&self) {
        self.outputs.set(self.outputs.get() + 1);
    }
    fn on_session_sleeping_changed(&self, sleeping: bool) {
        self.sleep.borrow_mut().push(sleeping);
    }
    fn on_session_seat_active_changed(&self, active: bool) {
        self.seat.borrow_mut().push(active);
    }
}
struct Fixture {
    _main: MainLoop,
    _scene: Scene,
    directory: PathBuf,
    secure: Rc<SecureContainer>,
    session: Rc<SessionController>,
    delegate: Rc<Delegate>,
}
fn output(name: &str, x: i32) -> SecureOutput {
    SecureOutput {
        name: name.into(),
        bounds: Rect::new(x, 0, 16, 16),
        scale: 1.,
        primary: x == 0,
        pixel_size: Size::new(16, 16),
    }
}
impl Fixture {
    fn new(state: SessionState) -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let root = scene.root().add_child(Node::new("secure")).unwrap();
        let directory =
            std::env::temp_dir().join(format!("lawn-session-test-{}", Uuid::generate()));
        fs::create_dir(&directory).unwrap();
        let settings = directory.join("services.conf");
        fs::write(
            &settings,
            "[Appearance]\nBackgroundType=1\nBackgroundColor=#000000\n",
        )
        .unwrap();
        let secure = SecureContainer::with_settings(root, main.event_loop(), settings);
        let delegate = Rc::new(Delegate::default());
        let session = SessionController::new(Some(secure.clone()), Some(delegate.clone()), state);
        Self {
            _main: main,
            _scene: scene,
            directory,
            secure,
            session,
            delegate,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}
#[test]
fn source_session_lock_unlock_only_complete_on_presented_frames_and_relock() {
    let f = Fixture::new(SessionState::Active);
    let s = &f.session;
    s.set_outputs(vec![output("a", 0), output("b", 16)]);
    assert!(!s.request_unlock());
    assert!(s.request_lock());
    assert_eq!(s.state(), SessionState::Locking);
    assert!(s.restricts_input() && !s.allows_focus(None) && !s.allows_activation());
    assert!(!s.allows_capture() && !s.allows_direct_scanout());
    assert!(s.input_root().is_none());
    assert!(!s.request_lock() && !s.request_unlock());
    s.notify_output_presented("a");
    assert_eq!(s.state(), SessionState::Locking);
    s.notify_output_presented("b");
    assert_eq!(s.state(), SessionState::Locked);
    assert_eq!(f.delegate.blocked.get(), 1);
    assert!(s.request_unlock());
    assert_eq!(s.state(), SessionState::Unlocking);
    s.notify_output_presented("a");
    assert!(!s.allows_activation());
    assert!(s.request_lock());
    assert_eq!(s.state(), SessionState::Locking);
    assert!(f.secure.is_settled(0.));
    s.notify_output_presented("b");
    assert_eq!(s.state(), SessionState::Locking);
    s.notify_output_presented("a");
    assert_eq!(s.state(), SessionState::Locked);
    assert!(s.request_unlock());
    s.notify_frame_presented();
    assert_eq!(s.state(), SessionState::Active);
    assert!(
        s.allows_capture()
            && s.allows_direct_scanout()
            && s.allows_activation()
            && s.allows_focus(None)
    );
    assert_eq!(f.delegate.unblocked.get(), 1);
    assert!(!f.secure.node().with(|n| n.is_visible()).unwrap());
}
#[test]
fn supervised_shell_admission_tracks_independent_sleep_and_native_seat_epochs() {
    let f = Fixture::new(SessionState::Active);
    let s = &f.session;
    let observer = Rc::new(Observer::default());
    let erased: Rc<dyn SessionObserver> = observer.clone();
    s.add_observer(&erased);
    assert!(s.seat_active() && s.allows_supervised_shell());

    let active = s.transition_epoch();
    s.set_sleeping(true);
    assert_eq!(s.transition_epoch(), active + 1);
    assert!(!s.allows_supervised_shell());
    s.set_sleeping(true);
    assert_eq!(s.transition_epoch(), active + 1);
    s.set_seat_active(false);
    assert_eq!(s.transition_epoch(), active + 2);
    assert!(!s.seat_active());
    s.set_seat_active(false);
    assert_eq!(s.transition_epoch(), active + 2);
    s.set_sleeping(false);
    assert_eq!(s.transition_epoch(), active + 3);
    assert!(!s.is_sleeping() && !s.allows_supervised_shell());
    s.set_seat_active(true);
    assert_eq!(s.transition_epoch(), active + 4);
    assert!(s.allows_supervised_shell());
    assert_eq!(*observer.sleep.borrow(), vec![true, false]);
    assert_eq!(*observer.seat.borrow(), vec![false, true]);
    assert_eq!(*observer.states.borrow(), vec![SessionState::Active]);

    s.set_outputs(vec![output("a", 0)]);
    assert!(s.request_lock());
    s.set_seat_active(false);
    s.notify_frame_presented(); // inactive route cannot settle the transition
    assert_eq!(s.state(), SessionState::Locking);
    s.set_seat_active(true);
    s.notify_frame_presented();
    assert_eq!(s.state(), SessionState::Locked);
    assert!(!s.allows_supervised_shell());
    s.set_auth_ui_presented(true);
    assert!(s.auth_ui_presented());
    s.set_seat_active(false);
    assert!(!s.auth_ui_presented());
    s.set_auth_ui_presented(true); // no lit credential UI while inactive
    assert!(!s.auth_ui_presented());
    assert!(!s.request_unlock());
    s.set_seat_active(true);
    assert!(!s.auth_ui_presented());
    assert!(!s.allows_supervised_shell());
}
#[test]
fn source_session_output_changes_remove_only_stale_presentation_and_never_pass_empty_layout() {
    let f = Fixture::new(SessionState::Active);
    let s = &f.session;
    let a = output("a", 0);
    let b = output("b", 16);
    s.set_outputs(vec![a.clone(), b.clone()]);
    assert!(s.request_lock());
    s.notify_output_presented("a");
    s.set_outputs(vec![]);
    assert_eq!(s.state(), SessionState::Locking);
    s.set_outputs(vec![a.clone(), b.clone()]);
    s.notify_output_presented("b");
    assert_eq!(s.state(), SessionState::Locking);
    s.notify_output_presented("a");
    assert_eq!(s.state(), SessionState::Locked);
    assert!(s.request_unlock());
    s.notify_output_presented("a");
    let changed = SecureOutput {
        bounds: Rect::new(0, 0, 18, 16),
        ..a.clone()
    };
    s.set_outputs(vec![changed.clone(), b.clone()]);
    s.notify_output_presented("b");
    assert_eq!(s.state(), SessionState::Unlocking);
    s.set_outputs(vec![b.clone()]);
    assert_eq!(s.state(), SessionState::Active);
    assert!(s.request_lock());
    s.set_outputs(vec![b.clone(), a.clone()]);
    s.notify_output_presented("b");
    assert_eq!(s.state(), SessionState::Locking);
    s.set_outputs(vec![b]);
    assert_eq!(s.state(), SessionState::Locked);
}
#[test]
fn source_session_login_gate_observers_and_sleep_notifications() {
    let f = Fixture::new(SessionState::Login);
    let s = &f.session;
    assert!(s.is_blocked() && f.secure.node().with(|n| n.is_visible()).unwrap());
    assert_eq!(f.delegate.blocked.get(), 1);
    let observer = Rc::new(Observer::default());
    let erased: Rc<dyn SessionObserver> = observer.clone();
    let id = s.add_observer(&erased);
    assert_eq!(id, s.add_observer(&erased));
    assert_eq!(*observer.states.borrow(), vec![SessionState::Login]);
    s.set_outputs(vec![output("panel", 0)]);
    assert_eq!(observer.outputs.get(), 1);
    s.set_sleeping(true);
    s.set_sleeping(true);
    s.set_sleeping(false);
    assert_eq!(*observer.sleep.borrow(), vec![true, false]);
    assert!(!s.request_lock());
    assert!(s.request_unlock());
    assert!(!s.request_lock()); // not a locked session's unlock
    struct Auth;
    impl EventSink for Auth {}
    let auth: Rc<dyn EventSink> = Rc::new(Auth);
    s.set_auth_input(Some(&auth));
    assert!(Rc::ptr_eq(&auth, &s.secure_input().unwrap()));
    drop(auth);
    assert!(s.secure_input().is_none());
    s.notify_output_presented("panel");
    assert_eq!(s.state(), SessionState::Active);
    assert_eq!(
        *observer.states.borrow(),
        vec![
            SessionState::Login,
            SessionState::Unlocking,
            SessionState::Active
        ]
    );
    s.remove_observer(id);
    assert!(s.request_lock());
    assert_eq!(observer.states.borrow().len(), 3);
}

#[test]
fn source_session_teardown_native_focus_touch_selections_and_cursor_restore() {
    use lawn_compositor::{
        clipboard::selection::{DataSource, DataSourceDelegate},
        compositor::{
            fence_watch::SurfaceDispatcher, shell_buffer::ShellBitmapBuffer, surface::SurfaceBuffer,
        },
        input::{
            cursor_shape::CursorShape, evdev_codes::KEY_A, input_manager::InputManager, seat::Seat,
        },
        render::output_scheduler::monotonic_now,
        session::session_teardown::SessionTeardown,
        wm::window_manager::{WindowInit, WindowManager},
    };
    use lawn_toolkit::{
        base::geometry::{Point, PointF},
        ui::bitmap::{Bitmap, Format},
    };
    struct Source;
    impl DataSourceDelegate for Source {
        fn send(&self, _: &[u8], _: std::os::fd::OwnedFd) {}
    }
    let f = Fixture::new(SessionState::Active);
    // Separate native scene with real surface container and secure shield.
    let scene = Scene::default();
    scene.set_size(Size::new(160, 120));
    let dispatcher =
        SurfaceDispatcher::with_surface_container(f._main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    let manager = WindowManager::new(
        dispatcher.clone(),
        f._main.event_loop().clone(),
        Some(seat.clone()),
    );
    let input = InputManager::new(
        seat.clone(),
        dispatcher.clone(),
        f._main.event_loop().clone(),
    );
    let sink: Rc<dyn EventSink> = manager.clone();
    input.set_event_sink(Some(&sink));
    let teardown = SessionTeardown::new(dispatcher.clone(), &seat, &manager, Some(&input));
    let cursor_calls = Rc::new(Cell::new(0));
    teardown.set_cursor_reset(Some(Rc::new({
        let n = cursor_calls.clone();
        move || n.set(n.get() + 1)
    })));
    let abort_calls = Rc::new(Cell::new(0));
    teardown.set_capture_abort(Some(Rc::new({
        let n = abort_calls.clone();
        move || n.set(n.get() + 1)
    })));
    let secure_node = scene.root().add_child(Node::new("secure")).unwrap();
    let secure = SecureContainer::with_settings(
        secure_node,
        f._main.event_loop(),
        f.directory.join("services.conf"),
    );
    let session = SessionController::new(
        Some(secure.clone()),
        Some(teardown.clone()),
        SessionState::Active,
    );
    seat.set_session_gate(Some(session.clone()));
    manager.set_session_gate(Some(session.clone()));
    let clipboard = DataSource::new(Rc::new(Source));
    let primary = DataSource::new(Rc::new(Source));
    clipboard.offer(b"text/plain");
    primary.offer(b"text/plain");
    assert!(seat.selection().set_source(Some(clipboard.clone())));
    assert!(seat.primary_selection().set_source(Some(primary.clone())));
    dispatcher
        .mutate(|t| {
            manager.set_output_bounds(t, Rect::new(0, 0, 160, 120));
            input.set_bounds(t, Size::new(160, 120));
            session.set_outputs_in_tree(
                t,
                vec![SecureOutput {
                    name: "panel".into(),
                    bounds: Rect::new(0, 0, 160, 120),
                    scale: 1.,
                    primary: true,
                    pixel_size: Size::new(160, 120),
                }],
            );
            let root = t.create_surface();
            let mut image = Bitmap::new(80, 60, Format::Argb32Premultiplied);
            image.fill(0xff203040);
            let buffer: Rc<dyn SurfaceBuffer> = ShellBitmapBuffer::new(image);
            t.surface_mut(root)
                .unwrap()
                .attach(Some(&buffer), Point::default());
            t.commit(root);
            let w = manager
                .create_window(
                    t,
                    Some(root),
                    WindowInit {
                        requested_size: Size::new(80, 60),
                        ..Default::default()
                    },
                )
                .unwrap();
            w.set_bounds(t, Rect::new(10, 10, 80, 60));
            w.activate(t);
            assert_eq!(seat.focused_surface(), Some(root));
            seat.set_cursor_override(Some(CursorShape::Grabbing));
            seat.set_compositor_cursor_shape(CursorShape::Pointer);
            seat.update_key_state(KEY_A, true);
            seat.on_touch_down(t, monotonic_now(), 1, PointF::new(25., 25.));
            assert!(seat.touch_point_on(t, Some(root), None).is_some());
            assert!(session.request_lock_in_tree(t));
            assert_eq!(session.state(), SessionState::Locking);
            assert!(seat.touch_point_on(t, Some(root), None).is_none());
            assert!(seat.focused_surface().is_none());
            assert!(manager.activation().active_window().is_none());
            assert!(seat.selection().is_isolated() && seat.primary_selection().is_isolated());
            assert!(
                seat.selection().source().is_none() && seat.primary_selection().source().is_none()
            );
            assert!(seat.cursor_override().is_none());
            assert_eq!(seat.compositor_cursor_shape(), CursorShape::Default);
            assert!(seat.pressed_keys().contains_key(&KEY_A));
            assert!(!seat.key_suppressed(KEY_A));
            assert_eq!(abort_calls.get(), 1);
            assert_eq!(cursor_calls.get(), 1);
            w.activate(t);
            assert!(seat.focused_surface().is_none());
            session.notify_output_presented_in_tree(t, "panel");
            assert_eq!(session.state(), SessionState::Locked);
            assert!(session.request_unlock_in_tree(t));
            assert!(seat.selection().is_isolated());
            session.notify_output_presented_in_tree(t, "panel");
            assert_eq!(session.state(), SessionState::Active);
            assert_eq!(seat.focused_surface(), Some(root));
            assert!(Rc::ptr_eq(&seat.selection().source().unwrap(), &clipboard));
            assert!(Rc::ptr_eq(
                &seat.primary_selection().source().unwrap(),
                &primary
            ));
            assert_eq!(cursor_calls.get(), 2);
            assert!(seat.update_key_state(KEY_A, false));
            // Actual pointer drag and active icon use must retire before the lock
            // can be presented, and a new ordinary drag must be refused.
            let icon = t.create_surface();
            let mut icon_image = Bitmap::new(12, 12, Format::Argb32Premultiplied);
            icon_image.fill(0xff112233);
            let icon_buffer: Rc<dyn SurfaceBuffer> = ShellBitmapBuffer::new(icon_image);
            t.surface_mut(icon)
                .unwrap()
                .attach(Some(&icon_buffer), Point::default());
            t.commit(icon);
            let icon_layer = scene.root().add_child(Node::new("drag icon")).unwrap();
            seat.set_drag_icon_container(Some(icon_layer.clone()));
            let drag_source = DataSource::new(Rc::new(Source));
            drag_source.offer(b"text/plain");
            assert!(
                seat.drag()
                    .start(t, root, Some(icon), Some(drag_source.clone()), 7, 1)
            );
            assert!(seat.drag().active() && t.has_role(icon));
            assert!(session.request_lock_in_tree(t));
            assert!(!seat.drag().busy() && t.has_role(icon) && !drag_source.alive());
            assert!(!t.auxiliary_role_active(
                icon,
                lawn_compositor::compositor::sub_surface::AuxiliaryRoleKind::DragIcon
            ));
            assert!(icon_layer.with(|n| n.children().is_empty()).unwrap());
            let refused = DataSource::new(Rc::new(Source));
            assert!(
                !seat
                    .drag()
                    .start(t, root, Some(icon), Some(refused.clone()), 7, 1)
            );
            assert!(refused.alive() && !refused.used());
            session.notify_output_presented_in_tree(t, "panel");
            assert!(session.request_unlock_in_tree(t));
            session.notify_output_presented_in_tree(t, "panel");
            // A direct owner request outside hierarchy uses its dispatcher.
        })
        .unwrap();
    assert!(session.request_lock());
    assert!(seat.selection().is_isolated());
    session.notify_frame_presented();
    assert!(session.request_unlock());
    session.notify_frame_presented();
    assert!(!seat.selection().is_isolated());
    dispatcher.mutate(|t| manager.shutdown(t)).unwrap();
    seat.set_session_gate(None);
    manager.set_session_gate(None);
}

#[test]
fn source_session_teardown_fallback_stays_on_visible_desk_and_initial_login_isolates() {
    use lawn_compositor::{
        compositor::fence_watch::SurfaceDispatcher,
        input::seat::Seat,
        session::session_teardown::SessionTeardown,
        wm::window_manager::{WindowInit, WindowManager},
    };
    let f = Fixture::new(SessionState::Active);
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(f._main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    let manager = WindowManager::new(
        dispatcher.clone(),
        f._main.event_loop().clone(),
        Some(seat.clone()),
    );
    let teardown = SessionTeardown::new(dispatcher.clone(), &seat, &manager, None);
    let session = SessionController::new(
        Some(f.secure.clone()),
        Some(teardown.clone()),
        SessionState::Active,
    );
    seat.set_session_gate(Some(session.clone()));
    manager.set_session_gate(Some(session.clone()));
    dispatcher
        .mutate(|t| {
            manager.set_output_bounds(t, Rect::new(0, 0, 100, 100));
            session.set_outputs_in_tree(t, vec![output("panel", 0)]);
            let make = |t: &mut lawn_compositor::compositor::sub_surface::SurfaceHierarchy| {
                let id = t.create_surface();
                manager
                    .create_window(
                        t,
                        Some(id),
                        WindowInit {
                            requested_size: Size::new(60, 60),
                            ..Default::default()
                        },
                    )
                    .unwrap()
            };
            let visible = make(t);
            let other_desk = make(t);
            let active = make(t);
            other_desk.set_desk_hidden(t, true);
            active.activate(t);
            assert_eq!(
                manager.activation().active_window().unwrap().id(),
                active.id()
            );
            assert!(session.request_lock_in_tree(t));
            t.destroy_surface(active.root_surface().unwrap());
            session.notify_output_presented_in_tree(t, "panel");
            assert!(session.request_unlock_in_tree(t));
            session.notify_output_presented_in_tree(t, "panel");
            assert_eq!(
                manager.activation().active_window().unwrap().id(),
                visible.id()
            );
            assert!(other_desk.is_desk_hidden());
        })
        .unwrap();
    seat.set_session_gate(None);
    manager.set_session_gate(None);
    let login = SessionController::new(Some(f.secure.clone()), Some(teardown), SessionState::Login);
    seat.set_session_gate(Some(login.clone()));
    manager.set_session_gate(Some(login.clone()));
    assert!(seat.selection().is_isolated() && seat.primary_selection().is_isolated());
    login.set_outputs(vec![output("panel", 0)]);
    assert!(login.request_unlock());
    login.notify_frame_presented();
    assert!(!seat.selection().is_isolated() && !seat.primary_selection().is_isolated());
    dispatcher.mutate(|t| manager.shutdown(t)).unwrap();
    seat.set_session_gate(None);
    manager.set_session_gate(None);
}

#[test]
fn source_mirror_destinations_share_first_mode_pixels_and_each_acknowledge_presentation() {
    use lawn_compositor::{
        compositor::output_scale::OutputScale,
        display::display_types::{
            AppliedConfiguration, DisplayId, DisplayMode, DisplayRotation, DisplaySnapshot,
            LogicalDisplay,
        },
    };
    let f = Fixture::new(SessionState::Active);
    let panel = DisplayId::new("panel");
    let projector = DisplayId::new("projector");
    let physical = |id: DisplayId, pixels| DisplaySnapshot {
        session_id: id,
        current_mode: Some(DisplayMode {
            pixel_size: pixels,
            ..Default::default()
        }),
        ..Default::default()
    };
    let logical = LogicalDisplay {
        id: panel.clone(),
        destinations: vec![panel.clone(), projector.clone()],
        wayland_name: "WL-1".into(),
        bounds: Rect::new(0, 0, 1235, 823),
        scale: OutputScale::from_numerator(210).unwrap(),
        primary: true,
        ..Default::default()
    };
    let applied = AppliedConfiguration {
        physical_displays: vec![
            physical(panel, Size::new(2160, 1440)),
            physical(projector, Size::new(1920, 1080)),
        ],
        logical_displays: vec![logical.clone()],
        ..Default::default()
    };
    let sizes = Rc::new(RefCell::new(vec![]));
    f.secure.set_picture_loader(Some(Rc::new({
        let sizes = sizes.clone();
        move |_, _, pixels, done| {
            sizes.borrow_mut().push(pixels);
            done(None);
            None
        }
    })));
    // Select a synthetic picture path for the real loader, without any file decode.
    let settings = f.directory.join("picture.conf");
    fs::write(
        &settings,
        "[Appearance]\nBackgroundType=0\nWallpaper=/synthetic.jpg\n",
    )
    .unwrap();
    f.secure.set_settings_file(settings, false);
    f.session.set_display_configuration(&applied);
    let outputs = f.secure.outputs();
    assert_eq!(outputs.len(), 2);
    assert_eq!(outputs[0].name, "panel");
    assert_eq!(outputs[1].name, "projector");
    assert!(
        outputs
            .iter()
            .all(|out| out.pixel_size == Size::new(2160, 1440))
    );
    assert_eq!(*sizes.borrow(), vec![Size::new(2160, 1440); 2]);
    assert!(f.session.request_lock());
    f.session.notify_output_presented("panel");
    assert_eq!(f.session.state(), SessionState::Locking);
    f.session.notify_output_presented("projector");
    assert_eq!(f.session.state(), SessionState::Locked);
    let rotated = AppliedConfiguration {
        logical_displays: vec![LogicalDisplay {
            rotation: DisplayRotation::Rotate90,
            ..logical
        }],
        ..applied
    };
    f.session.set_display_configuration(&rotated);
    assert!(
        f.secure
            .outputs()
            .iter()
            .all(|out| out.pixel_size == Size::new(1440, 2160))
    );
}

#[test]
fn unavailable_lock_and_previous_phase_or_unknown_head_cannot_certify() {
    use lawn_compositor::compositor::fence_watch::SurfaceDispatcher;
    let f = Fixture::new(SessionState::Active);
    let s = &f.session;
    let tree = SurfaceDispatcher::new(f._main.event_loop().clone());
    s.set_outputs(vec![output("a", 0), output("b", 16)]);
    s.set_lock_available(false);
    assert!(!s.request_lock());
    assert_eq!(s.state(), SessionState::Active);
    s.set_lock_available(true);
    assert!(s.request_lock());
    let locking = s.transition_epoch();
    tree.mutate(|t| {
        s.notify_output_presented_for_epoch_in_tree(t, "bogus", locking);
        s.notify_output_presented_for_epoch_in_tree(t, "a", locking);
        assert_eq!(s.state(), SessionState::Locking);
        s.notify_output_presented_for_epoch_in_tree(t, "b", locking);
    })
    .unwrap();
    assert_eq!(s.state(), SessionState::Locked);
    assert!(s.request_unlock());
    let unlocking = s.transition_epoch();
    tree.mutate(|t| {
        s.notify_output_presented_for_epoch_in_tree(t, "a", locking);
        s.notify_output_presented_for_epoch_in_tree(t, "b", locking);
        assert_eq!(s.state(), SessionState::Unlocking);
        s.notify_output_presented_for_epoch_in_tree(t, "a", unlocking);
    })
    .unwrap();
    assert_eq!(s.state(), SessionState::Unlocking);
    s.set_outputs(vec![output("a", 0), output("b", 32)]);
    tree.mutate(|t| {
        s.notify_output_presented_for_epoch_in_tree(t, "b", unlocking);
    })
    .unwrap();
    assert_eq!(s.state(), SessionState::Unlocking);
    let new_topology = s.transition_epoch();
    tree.mutate(|t| {
        s.notify_output_presented_for_epoch_in_tree(t, "b", new_topology);
    })
    .unwrap();
    assert_eq!(s.state(), SessionState::Active);
}

#[test]
fn ordinary_focus_and_activation_require_an_awake_owned_seat() {
    struct Auth;
    impl EventSink for Auth {}
    let sink: Rc<dyn EventSink> = Rc::new(Auth);
    for state in [
        SessionState::Active,
        SessionState::Locked,
        SessionState::Login,
    ] {
        let session = SessionController::new(None, None, state);
        session.set_auth_input(Some(&sink));
        let ordinary = state == SessionState::Active;
        let check = |live: bool| {
            assert_eq!(
                session.allows_focus(None),
                ordinary && live,
                "{state:?} focus"
            );
            assert_eq!(
                session.allows_activation(),
                ordinary && live,
                "{state:?} activation"
            );
            assert_eq!(session.restricts_input(), !ordinary || !live);
            if !ordinary || !live {
                assert_eq!(session.secure_input().is_some(), live);
            }
        };
        check(true);
        session.set_seat_active(false);
        check(false);
        session.set_sleeping(true);
        session.set_seat_active(true);
        check(false);
        session.set_sleeping(false);
        check(true);
    }
}
