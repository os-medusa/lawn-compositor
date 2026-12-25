// Copyright 2026 The Cutefish Authors
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, output_scale::OutputScale},
    core::{
        compositor_shell::{HeadlessDependencies, init_headless},
        main_loop::MainLoop,
    },
    cursor::cursor::Cursor,
    display::display_manager::DisplayManager,
    input::{input_manager::InputManager, seat::Seat},
    scene::{node::Node, scene::Scene},
    session::{
        secure_container::SecureContainer, session_controller::SessionController,
        session_state::SessionState,
    },
    wayland::{
        idle_inhibition::IdleInhibition,
        protocols::{ProtocolState, idle_notify::create_idle_globals},
    },
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::{
    cell::Cell,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

#[test]
fn source_headless_initialization_publishes_outputs_scales_and_session_frames() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let compositor =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    let input = InputManager::new(seat.clone(), compositor.clone(), main.event_loop().clone());
    let manager = WindowManager::new(
        compositor.clone(),
        main.event_loop().clone(),
        Some(seat.clone()),
    );
    let cursor = Cursor::new(&seat, scene.root(), main.event_loop(), 24);
    let secure_root = scene.root().add_child(Node::new("secure")).ok().unwrap();
    let test_dir = std::env::temp_dir().join(format!(
        "lawn-headless-shell-{}",
        lawn_toolkit::base::uuid::Uuid::generate()
    ));
    std::fs::create_dir(&test_dir).unwrap();
    std::fs::write(
        test_dir.join("services"),
        "[Appearance]\nBackgroundType=1\nBackgroundColor=#000000\n",
    )
    .unwrap();
    let secure =
        SecureContainer::with_settings(secure_root, main.event_loop(), test_dir.join("services"));
    let session = SessionController::new(Some(secure.clone()), None, SessionState::Active);
    let display = Rc::new(DisplayManager::default());
    let server = ProtocolState::create_server(compositor.clone(), false).unwrap();
    let scale = OutputScale::from_numerator(180).unwrap();
    compositor
        .mutate(|tree| tree.set_output_scale(scale))
        .unwrap();
    let inhibition = Rc::new(IdleInhibition::default());
    create_idle_globals(&server, &manager, &input, inhibition.clone()).unwrap();
    let syncs = Rc::new(Cell::new(0));
    let copy = syncs.clone();
    let _sync = inhibition
        .scene_changed
        .connect(move |_| copy.set(copy.get() + 1));
    let headless = init_headless(
        HeadlessDependencies {
            event_loop: main.event_loop(),
            scene: &scene,
            compositor: &compositor,
            window_manager: &manager,
            input_manager: &input,
            cursor: &cursor,
            session: &session,
            server: &server,
            display_manager: &display,
            input_method: None,
        },
        2,
        "headless-shell-instance",
        &[],
    )
    .unwrap();
    assert_eq!(scene.size(), Size::new(2560, 720));
    assert_eq!(manager.output_bounds(), Rect::new(0, 0, 2560, 720));
    assert_eq!(input.device_bounds(), Size::new(1920, 1080));
    assert_eq!(
        input.topology(),
        vec![Rect::new(0, 0, 1280, 720), Rect::new(1280, 0, 1280, 720)]
    );
    assert_eq!(headless.outputs.len(), 2);
    let registry = server.with_state(|s| s.outputs.clone()).unwrap();
    for (index, id) in headless.output_globals.iter().enumerate() {
        let metrics = registry.metrics(*id).unwrap();
        assert_eq!(metrics.display_id, headless.outputs[index].display_id);
        assert!(!metrics.display_id.is_empty());
        assert_eq!(metrics.scale, scale);
        assert_eq!(metrics.render_scale, 1.5);
        assert_eq!(metrics.native_content_rect, Rect::new(0, 0, 1920, 1080));
        assert_eq!(metrics.logical_bounds(), input.topology()[index]);
    }
    assert_eq!(secure.outputs()[0].name, "headless");
    assert_eq!(secure.outputs()[0].bounds, Rect::new(0, 0, 1920, 1080));
    inhibition.acquire();
    assert!(inhibition.inhibited());
    assert!(session.request_lock());
    assert!(!inhibition.inhibited());
    assert_eq!(session.state(), SessionState::Locking);
    let until = Instant::now() + Duration::from_secs(1);
    while session.state() == SessionState::Locking {
        assert!(Instant::now() < until);
        main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(session.state(), SessionState::Locked);
    assert!(!inhibition.inhibited());
    assert!(session.request_unlock());
    assert_eq!(session.state(), SessionState::Unlocking);
    assert!(!inhibition.inhibited());
    let until = Instant::now() + Duration::from_secs(1);
    while session.state() == SessionState::Unlocking {
        assert!(Instant::now() < until);
        main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(session.state(), SessionState::Active);
    assert!(inhibition.inhibited());
    inhibition.release();
    assert!(!inhibition.inhibited());
    assert!(syncs.get() > 0);
    std::fs::remove_dir_all(test_dir).unwrap();
}

#[test]
fn source_idle_inhibition_policy_applies_initial_blocked_state_to_late_counter() {
    use lawn_compositor::core::idle_inhibition_policy::IdleInhibitionPolicy;
    let session = SessionController::new(None, None, SessionState::Login);
    let policy = IdleInhibitionPolicy::new(&session);
    let inhibition = Rc::new(IdleInhibition::default());
    inhibition.acquire();
    inhibition.acquire();
    assert!(inhibition.inhibited());
    policy.set_inhibition(Some(&inhibition));
    assert!(!inhibition.inhibited());
    inhibition.release();
    assert!(!inhibition.inhibited());
    assert!(session.request_unlock());
    assert_eq!(session.state(), SessionState::Unlocking);
    assert!(!inhibition.inhibited());
    session.notify_frame_presented();
    assert_eq!(session.state(), SessionState::Active);
    assert!(inhibition.inhibited());
    inhibition.release();
    assert!(!inhibition.inhibited());
    // Source policy holds weak references; dropping the counter must not
    // retain a service or make a subsequent session transition unsafe.
    let weak = Rc::downgrade(&inhibition);
    drop(inhibition);
    assert!(weak.upgrade().is_none());
    assert!(session.request_lock());
    drop(policy);
    session.notify_frame_presented();
    assert_eq!(session.state(), SessionState::Locked);
}
