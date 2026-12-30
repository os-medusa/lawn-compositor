// SPDX-License-Identifier: BSD-3-Clause
// Cutefish source tests/displayctl_tool_test.cpp and displayctl_pty.py.
#![allow(unsafe_code)]
use lawn_compositor::tools::displayctl::{PreviewDecision, ask_to_keep, decision, now_ms};
use std::{
    io::Write,
    os::fd::{FromRawFd, OwnedFd},
    process::Command,
};
#[test]
fn exact_confirmation_answers_and_real_pseudo_terminal() {
    for (answer, expected) in [
        (b"y\n".as_slice(), PreviewDecision::Confirm),
        (b"yes\n", PreviewDecision::Confirm),
        (b"Y\n", PreviewDecision::Confirm),
        (b"Yes\n", PreviewDecision::Revert),
        (b"\n", PreviewDecision::Revert),
        (b"y", PreviewDecision::Revert),
    ] {
        assert_eq!(decision(answer), expected);
    }
    for (answer, expected) in [
        (b"y\n".as_slice(), PreviewDecision::Confirm),
        (b"n\n", PreviewDecision::Revert),
    ] {
        let mut master = -1;
        let mut slave = -1;
        // SAFETY: isolated Linux pseudo-terminal pair; fds are owned on success.
        let result = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        assert_eq!(result, 0);
        let mut master = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(master) });
        let slave = unsafe { OwnedFd::from_raw_fd(slave) };
        master.write_all(answer).unwrap();
        let mut text = Vec::new();
        assert_eq!(ask_to_keep(&slave, now_ms() + 1000, &mut text), expected);
        assert_eq!(
            String::from_utf8(text).unwrap(),
            "Keep this display configuration? [y/N] "
        );
        assert_eq!(
            ask_to_keep(&slave, now_ms().saturating_sub(1), &mut Vec::new()),
            PreviewDecision::Expired
        );
    }
}
#[test]
fn actual_cli_refuses_nonterminal_apply_before_using_session_bus() {
    let binary = env!("CARGO_BIN_EXE_cutefish-displayctl");
    for args in [
        vec!["apply", "unused"],
        vec!["hdr", "preview", "internal", "on"],
    ] {
        let out = Command::new(binary).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        assert_eq!(
            String::from_utf8(out.stderr).unwrap(),
            "Preview requires an interactive terminal for confirmation\n"
        );
    }
    let help = Command::new(binary).arg("--help").output().unwrap();
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("hdr preview"));
    assert!(help.contains("ru.medusium.lawn.DisplayConfig"));
    assert!(!help.contains("org.cutefish.DisplayConfig"));
}
