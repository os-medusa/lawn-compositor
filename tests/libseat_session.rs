// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    backend::session::{libseat_session::LibseatSession, session::Session},
    core::main_loop::MainLoop,
};
use std::{
    os::fd::{AsRawFd, RawFd},
    path::Path,
    process::Command,
};
fn open(fd: RawFd) -> bool {
    std::fs::read_link(format!("/proc/self/fd/{fd}")).is_ok()
}
#[test]
fn source_closing_devices_and_session_closes_the_native_descriptors() {
    // The source uses libseat's noop backend. Set this only in an isolated
    // subprocess, never in the compositor/user environment or a real seat.
    let result = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "native_noop_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("LIBSEAT_BACKEND", "noop")
        .env("LAWN_LIBSEAT_TEST_CHILD", "yes")
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}
#[test]
fn native_noop_child() {
    if std::env::var("LAWN_LIBSEAT_TEST_CHILD").as_deref() != Ok("yes") {
        return;
    }
    assert_eq!(std::env::var("LIBSEAT_BACKEND").as_deref(), Ok("noop"));
    let main = MainLoop::new().unwrap();
    let session = LibseatSession::create(main.event_loop()).expect("native libseat noop seat");
    assert!(session.is_active());
    let first = session.open_device(Path::new("/dev/null")).unwrap();
    assert!(open(first.fd));
    session.close_device(first.id);
    assert!(!open(first.fd));
    let first = session.open_device(Path::new("/dev/null")).unwrap();
    let second = session.open_device(Path::new("/dev/zero")).unwrap();
    assert_ne!(first.id, second.id);
    assert!(open(first.fd) && open(second.fd));
    assert!(session.with_device_fd(first.id, &mut |fd| assert_eq!(fd.as_raw_fd(), first.fd)));
    session.close_device(first.id);
    assert!(!open(first.fd));
    assert!(open(second.fd));
    assert!(!session.with_device_fd(first.id, &mut |_| panic!("retired handle")));
    session.close_device(second.id);
    assert!(!open(second.fd));
    let first = session.open_device(Path::new("/dev/null")).unwrap();
    let second = session.open_device(Path::new("/dev/zero")).unwrap();
    assert!(
        session
            .open_device(Path::new("/nonexistent/lawn-device"))
            .is_none()
    );
    drop(session);
    assert!(!open(first.fd));
    assert!(!open(second.fd));
    {
        use lawn_compositor::backend::input::libinput_context::RestrictedDevices;
        use libinput::LibinputInterface;
        use rustix::fs::{OFlags, fcntl_getfl};
        let session = LibseatSession::create(main.event_loop()).unwrap();
        let mut restricted = RestrictedDevices::new(session.clone());
        let fd = restricted
            .open_restricted(Path::new("/dev/null"), libc::O_RDWR | libc::O_NONBLOCK)
            .unwrap();
        let raw = fd.as_raw_fd();
        assert_eq!(restricted.fd_for_path(Path::new("/dev/null")), Some(raw));
        assert!(fcntl_getfl(&fd).unwrap().contains(OFlags::NONBLOCK));
        // A non-evdev device does not produce a contact mapping.
        assert!(restricted.track_touchpad(Path::new("/dev/null")).is_none());
        let other = restricted
            .open_restricted(Path::new("/dev/zero"), libc::O_RDONLY)
            .unwrap();
        let other_raw = other.as_raw_fd();
        restricted.close_restricted(fd);
        assert!(!open(raw));
        assert!(open(other_raw));
        assert!(restricted.fd_for_path(Path::new("/dev/null")).is_none());
        assert!(
            restricted
                .open_restricted(Path::new("/nonexistent/lawn-device"), libc::O_RDONLY)
                .is_err()
        );
        restricted.close_restricted(other);
        assert!(!open(other_raw));
        drop(restricted);
        drop(session);
    }
}
