// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    core::{
        compositor_options::CompositorOptions, headless_shell::HeadlessShell, main_loop::MainLoop,
        session_runtime::RuntimeDependencies,
    },
    input::{input_method_settings::InputMethodSettings, pointer_gesture_delegate::GestureType},
    scene::overview_node::OverviewNode,
    wm::gestures::wm_gesture_handler::MM_PER_UNACCELERATED_UNIT,
};
use lawn_toolkit::base::{geometry::PointF, uuid::Uuid};
use std::{fs, rc::Rc};

#[test]
fn installed_session_gesture_routes_only_three_finger_swipes_to_actual_overview() {
    let main = MainLoop::new().unwrap();
    let dir = std::env::temp_dir().join(format!("lawn-session-gesture-{}", Uuid::generate()));
    fs::create_dir(&dir).unwrap();
    let options = CompositorOptions::parse(&["lawn", "--no-drm"], false).unwrap();
    let shell = HeadlessShell::new(RuntimeDependencies {
        options: &options,
        event_loop: main.event_loop(),
        input_method_settings: Rc::new(InputMethodSettings::new(
            Some(dir.join("compositor.conf")),
            vec![dir.clone()],
        )),
        secure_settings: &dir.join("services.conf"),
        compositor_settings: &dir.join("compositor.conf"),
        keyboard_settings: &dir.join("compositor.conf"),
        shell_settings: &dir.join("shell.conf"),
        appearance_bus: None,
        dependency_bindir: &dir,
        portal_backend: &dir.join("portal"),
        instance: "session-three-fingers",
        persistent_keys: &[],
    })
    .unwrap();
    let tracking = || {
        shell
            .desk_overlays
            .overview
            .with(|node| node.behavior::<OverviewNode>().unwrap().is_tracking())
            .unwrap()
    };
    let swipe = |kind, fingers| {
        shell
            .compositor
            .mutate(|tree| {
                shell
                    .input
                    .on_pointer_gesture_begin(tree, 1_000_000, kind, fingers);
            })
            .unwrap();
        let delta = PointF::new(0., -6. / MM_PER_UNACCELERATED_UNIT);
        shell
            .input
            .on_pointer_gesture_update(9_000_000, kind, delta * 5., delta, 1., 0.);
        let during = tracking();
        shell.input.on_pointer_gesture_end(18_000_000, kind, false);
        assert!(!tracking());
        during
    };
    assert!(!swipe(GestureType::Pinch, 3));
    assert!(!swipe(GestureType::Swipe, 4));
    assert!(swipe(GestureType::Swipe, 3));
    shell.shutdown().unwrap();
    assert!(!swipe(GestureType::Swipe, 3));
    drop(shell);
    fs::remove_dir_all(dir).unwrap();
}
