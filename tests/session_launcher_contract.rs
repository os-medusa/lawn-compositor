//! Cross-package tests of actual launcher argument builders, compositor
//! parser, and Xwayland producer/consumer. No compositor dependency from
//! the independently built launcher package.
use lawn_session::{
    XWAYLAND_READY_FILE,
    activation::{activation_command, session_environment, xwayland_endpoint},
    launcher_options::{
        LauncherAction, SessionOptions, compositor_command, launcher_reexec, parse_launcher_args,
    },
    session_supervision::SESSION_SOCKET as SOCKET,
    startup_fd::ready_pipe,
    vrr_output_keys::VrrOutputKeys,
};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::Command,
};

fn parse(args: &[&str]) -> io::Result<LauncherAction> {
    parse_launcher_args(args.iter().map(OsString::from))
}
fn values(command: &Command) -> Vec<OsString> {
    command.get_args().map(OsStr::to_owned).collect()
}

#[test]
fn exact_persistent_vrr_keys_reach_compositor_through_both_launcher_routes() {
    use lawn_compositor::core::compositor_options::CompositorOptions;
    use std::os::unix::ffi::OsStringExt;

    let edid = format!("edid:{}", "a".repeat(64));
    let port = "port:/sys/devices/pci0000:00/0000:00:02.0/eDP-1";
    // The shared key validator accepts a literal port identity with
    // punctuation. That string must remain a single data argument,
    // never gain another command/option meaning; unknown keys match
    // no native physical output in the compositor.
    let literal = "port:/sys/devices/mock/DP-1;--login";
    let equals = format!("--vrr-output={edid}");
    let LauncherAction::Launch(options) = parse(&[
        "--renderer=gles",
        "--drm-device",
        "/dev/dri/card2",
        "--vrr-output",
        port,
        &equals,
        "--vrr-output",
        literal,
        "--vrr-output",
        port,
    ])
    .unwrap() else {
        panic!("expected native launch options");
    };
    let expected =
        VrrOutputKeys::from_keys(&[edid.clone(), port.to_owned(), literal.to_owned()]).unwrap();
    assert_eq!(options.vrr_outputs(), &expected);
    let typed = options.arguments();
    assert_eq!(
        typed,
        [
            "--renderer=gles".to_owned(),
            "--drm-device=/dev/dri/card2".to_owned(),
            format!("--vrr-output={edid}"),
            format!("--vrr-output={literal}"),
            format!("--vrr-output={port}"),
        ]
        .map(OsString::from)
    );
    let launcher = Path::new("/usr/bin/lawn-session");
    let existing = launcher_reexec(
        launcher,
        &options,
        Some("unix:path=/run/user/1000/bus".into()),
    );
    let private = launcher_reexec(launcher, &options, None);
    assert_eq!(existing.get_program(), launcher);
    assert_eq!(private.get_program(), "/usr/bin/dbus-run-session");
    assert_eq!(values(&existing), typed);
    let mut private_expected = vec![OsString::from("--"), launcher.as_os_str().to_owned()];
    private_expected.extend(typed.clone());
    assert_eq!(values(&private), private_expected);
    assert_eq!(
        parse_launcher_args(values(&existing)).unwrap(),
        LauncherAction::Launch(options.clone())
    );
    assert_eq!(
        parse_launcher_args(values(&private).into_iter().skip(2)).unwrap(),
        LauncherAction::Launch(options.clone())
    );

    // The actual compositor parser validates the startup descriptor.
    // Keep the same isolated ready-pipe owner alive without launching
    // either process or touching a real session.
    let (_read, write) = ready_pipe().unwrap();
    let ready_fd = write.as_raw_fd();
    assert!(ready_fd >= 3);
    let child = compositor_command(
        Path::new("/usr/bin"),
        Path::new("/run/user/1000"),
        ready_fd,
        &options,
    );
    assert_eq!(child.get_program(), "/usr/bin/compositor");
    let child_args = values(&child);
    assert_eq!(&child_args[..typed.len()], typed.as_slice());
    let mut argv = vec!["compositor".to_owned()];
    argv.extend(child_args.into_iter().map(|arg| arg.into_string().unwrap()));
    let parsed = CompositorOptions::parse(&argv, true).expect("actual compositor parser");
    assert_eq!(parsed.vrr_outputs.keys(), expected.keys());
    assert!(!parsed.login && !parsed.no_drm);
    assert_eq!(parsed.ready_fd, ready_fd);
    assert!(SessionOptions::default().vrr_outputs().is_empty());
    assert_eq!(
        SessionOptions::default().arguments(),
        [OsString::from("--renderer=gles")]
    );

    for args in [
        vec!["--vrr-output"],
        vec!["--vrr-output="],
        vec!["--vrr-output", "all"],
        vec!["--vrr-output", "auto"],
        vec!["--vrr-output", "DP-1"],
        vec!["--vrr-output", "output-session-id"],
        vec!["--vrr-output", "port:/sys/devices/*"],
        vec!["--vrr-output", "--login"],
        vec!["--vrr-output", port, "--ready-fd=1"],
        vec!["--help", "--vrr-output", port],
    ] {
        assert!(parse(&args).is_err(), "unexpectedly accepted {args:?}");
    }
    assert!(
        parse_launcher_args([
            OsString::from("--vrr-output"),
            OsString::from_vec(b"port:mock/\xff".to_vec())
        ])
        .is_err()
    );
}

#[test]
fn activation_uses_published_lazy_xwayland_endpoint_or_empty_values() {
    use lawn_compositor::xwayland::{launch::write_readiness, xwayland_server::SessionFiles};
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};

    let runtime =
        std::env::temp_dir().join(format!("lawn-session-activation-{}", std::process::id()));
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
    let _cleanup = Cleanup(runtime.clone());
    let ready = runtime.join(XWAYLAND_READY_FILE);
    let uid = rustix::process::getuid().as_raw();
    assert!(xwayland_endpoint(&runtime, uid).unwrap().is_none());

    // Exercise the compositor's actual private X11 readiness writer and
    // authentication owner, without acquiring a graphical seat.
    let files = SessionFiles::create(&runtime).unwrap();
    let authority = files.authority().to_str().unwrap();
    write_readiness(&ready, ":12", authority).unwrap();
    let endpoint = xwayland_endpoint(&runtime, uid).unwrap().unwrap();
    assert_eq!(endpoint, (":12".to_owned(), files.authority().to_owned()));

    let variables = session_environment(
        Path::new("/usr/lib/lawn-compositor/bin"),
        Path::new("/usr/share/lawn-compositor"),
        None,
        None,
    )
    .unwrap();
    let command = activation_command(&variables, &runtime, Some(&endpoint));
    for key in ["WAYLAND_DISPLAY", "DISPLAY", "XAUTHORITY"] {
        assert!(command.get_args().any(|arg| arg == key));
    }
    assert!(
        command
            .get_envs()
            .any(|(key, value)| { key == "WAYLAND_DISPLAY" && value == Some(OsStr::new(SOCKET)) })
    );
    assert!(
        command
            .get_envs()
            .any(|(key, value)| { key == "DISPLAY" && value == Some(OsStr::new(":12")) })
    );
    assert!(command.get_envs().any(|(key, value)| {
        key == "XAUTHORITY" && value == Some(files.authority().as_os_str())
    }));

    // Never admit remote displays, a cookie outside the private session
    // directory, a symbolic link or a non-private readiness file.
    write_readiness(&ready, "other-host:0", authority).unwrap();
    assert!(xwayland_endpoint(&runtime, uid).is_err());
    write_readiness(&ready, ":12", "/tmp/Xauthority").unwrap();
    assert!(xwayland_endpoint(&runtime, uid).is_err());
    write_readiness(&ready, ":12", authority).unwrap();
    fs::set_permissions(&ready, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(xwayland_endpoint(&runtime, uid).is_err());
    fs::remove_file(&ready).unwrap();
    symlink(files.authority(), &ready).unwrap();
    assert!(xwayland_endpoint(&runtime, uid).is_err());
    fs::remove_file(&ready).unwrap();
    write_readiness(&ready, ":12", authority).unwrap();
    drop(files);
    assert!(xwayland_endpoint(&runtime, uid).is_err());
    fs::remove_file(&ready).unwrap();

    // Unavailable/withdrawn X11 never preserves the previous session's
    // credentials in D-Bus activation (unset variables would be ignored).
    assert!(xwayland_endpoint(&runtime, uid).unwrap().is_none());
    let command = activation_command(&variables, &runtime, None);
    for name in ["DISPLAY", "XAUTHORITY"] {
        assert!(
            command
                .get_envs()
                .any(|(key, value)| { key == name && value == Some(OsStr::new("")) })
        );
    }
}
