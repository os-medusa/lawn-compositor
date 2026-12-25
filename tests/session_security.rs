// Copyright 2026 The Cutefish Authors
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::{
        compositor_options::CompositorOptions,
        main_loop::MainLoop,
        session_security::{executable_security_from_options, launch_input_method},
    },
    wayland::{protocols::ProtocolState, security_delegate::SecurityDelegate},
};
use std::{
    os::unix::{fs::symlink, net::UnixStream},
    path::Path,
};
fn parse(args: &[&str]) -> CompositorOptions {
    let argv = std::iter::once("cutefish-compositor")
        .chain(args.iter().copied())
        .collect::<Vec<_>>();
    CompositorOptions::parse(&argv, true).unwrap()
}
#[test]
fn source_installed_executable_policy_and_no_drm_gate() {
    let main = MainLoop::new().unwrap();
    let server =
        ProtocolState::create_server(SurfaceDispatcher::new(main.event_loop().clone()), false)
            .unwrap();
    let (accepted, _peer) = UnixStream::pair().unwrap();
    let client = server.insert_client(accepted).unwrap();
    let exe = std::env::current_exe().unwrap();
    let dir = std::env::temp_dir().join(format!(
        "lawn-session-security-{}",
        lawn_toolkit::base::uuid::Uuid::generate()
    ));
    std::fs::create_dir(&dir).unwrap();
    let portal = dir.join("xdg-desktop-portal-cutefish");
    for name in [
        "cutefish-services",
        "cutefish-polkit-agent",
        "reef",
        "cutefish-computer-use",
        "xdg-desktop-portal-cutefish",
    ] {
        symlink(&exe, dir.join(name)).unwrap();
    }
    let normal = executable_security_from_options(&parse(&[]), &dir, &portal).unwrap();
    assert!(normal.can_manage_clipboard(&client));
    assert!(normal.can_capture_outputs(&client));
    assert!(normal.can_place_windows(&client));
    assert!(normal.can_control_computer(&client));
    assert!(normal.shows_system_dialogs(i64::from(std::process::id())));
    let headless = executable_security_from_options(&parse(&["--no-drm"]), &dir, &portal).unwrap();
    assert!(headless.can_manage_clipboard(&client));
    assert!(headless.can_place_windows(&client));
    assert!(!headless.can_capture_outputs(&client));
    assert!(!headless.can_control_computer(&client));

    let missing = dir.join("missing");
    let policy = executable_security_from_options(
        &parse(&[
            "--clipboard-client",
            exe.to_str().unwrap(),
            "--window-placement-client",
            exe.to_str().unwrap(),
        ]),
        &missing,
        &missing.join("portal"),
    )
    .unwrap();
    assert!(policy.can_manage_clipboard(&client));
    assert!(policy.can_place_windows(&client));
    assert!(!policy.can_capture_outputs(&client));
    assert!(!policy.shows_system_dialogs(i64::from(std::process::id())));
    assert!(executable_security_from_options(&parse(&[]), Path::new("relative"), &portal).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}
#[test]
fn source_input_method_explicit_override_and_session_mode() {
    assert!(launch_input_method(&parse(&[])));
    assert!(!launch_input_method(&parse(&["--no-drm"])));
    assert!(!launch_input_method(&parse(&["--login"])));
    assert!(launch_input_method(&parse(&[
        "--no-drm",
        "--input-method",
        "test"
    ])));
    assert!(launch_input_method(&parse(&[
        "--login",
        "--input-method",
        "test"
    ])));
}
