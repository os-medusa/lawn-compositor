// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by the BSD-style license in LICENSE.
use std::{
    ffi::{OsStr, OsString},
    io,
    path::Path,
    process::{Command, Stdio},
};

pub fn child_environment() -> Vec<(OsString, OsString)> {
    std::env::vars_os().collect()
}

/// Build an exact child environment for this compositor instance. Never
/// mutate the process environment after Toolkit/Wayland workers exist,
/// and never pass a parent compositor's socket or activation authority.
pub fn session_environment(
    mut base: Vec<(OsString, OsString)>,
    wayland: &OsStr,
    x11: Option<(&OsStr, &OsStr)>,
    token: &str,
) -> Vec<(OsString, OsString)> {
    base.retain(|(name, _)| {
        ![
            "WAYLAND_DISPLAY",
            "WAYLAND_SOCKET",
            "DISPLAY",
            "XAUTHORITY",
            "XDG_ACTIVATION_TOKEN",
            "DESKTOP_STARTUP_ID",
        ]
        .iter()
        .any(|key| name == *key)
    });
    base.push(("WAYLAND_DISPLAY".into(), wayland.into()));
    if let Some((display, authority)) = x11.filter(|(d, a)| !d.is_empty() && !a.is_empty()) {
        base.push(("DISPLAY".into(), display.into()));
        base.push(("XAUTHORITY".into(), authority.into()));
    }
    if !token.is_empty() {
        base.push(("XDG_ACTIVATION_TOKEN".into(), token.into()));
    }
    base
}

/// Session application launching is detached, not a supervised shell
/// component. Match Toolkit's child setup, but clear inherited environment:
/// the pinned Toolkit start_detached merges values and cannot remove the
/// old WAYLAND_SOCKET or XAUTHORITY. No shell interpretation is introduced.
#[allow(unsafe_code)]
pub fn start_detached_exact(
    program: &str,
    arguments: &[String],
    directory: Option<&Path>,
    environment: &[(OsString, OsString)],
) -> io::Result<u32> {
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(program);
    command
        .args(arguments)
        .env_clear()
        .envs(environment.iter().cloned());
    if let Some(directory) = directory {
        command.current_dir(directory);
    }
    command.stdin(Stdio::null());
    // SAFETY: only async-signal-safe operations after fork, matching
    // Toolkit Process::child_setup; no global environment changes.
    unsafe {
        command.pre_exec(|| {
            let mut defaults: libc::sigaction = std::mem::zeroed();
            defaults.sa_sigaction = libc::SIG_DFL;
            libc::sigemptyset(&mut defaults.sa_mask);
            for signal in 1..65 {
                libc::sigaction(signal, &defaults, std::ptr::null_mut());
            }
            let mut empty = std::mem::zeroed();
            libc::sigemptyset(&mut empty);
            libc::sigprocmask(libc::SIG_SETMASK, &empty, std::ptr::null_mut());
            if libc::setsid() < 0
                || libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) < 0
            {
                return Err(io::Error::last_os_error());
            }
            lawn_toolkit::base::process::drop_oom_protection(c"/proc/self/oom_score_adj");
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let pid = child.id();
    // As in Toolkit, detached applications are reaped but not killed by
    // compositor service teardown. Only the explicit shell children are owned.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_environment_replaces_parent_endpoints_and_activation() {
        let base = [
            "WAYLAND_DISPLAY",
            "WAYLAND_SOCKET",
            "DISPLAY",
            "XAUTHORITY",
            "XDG_ACTIVATION_TOKEN",
            "DESKTOP_STARTUP_ID",
            "PATH",
            "DBUS_SESSION_BUS_ADDRESS",
        ]
        .into_iter()
        .map(|key| (key.into(), "old".into()))
        .collect();
        let env = session_environment(
            base,
            OsStr::new("lawn-7"),
            Some((OsStr::new(":6"), OsStr::new("/test/authority"))),
            "new-token",
        );
        let vars: std::collections::BTreeMap<_, _> = env.into_iter().collect();
        assert_eq!(vars.get(OsStr::new("WAYLAND_DISPLAY")).unwrap(), "lawn-7");
        assert_eq!(vars.get(OsStr::new("DISPLAY")).unwrap(), ":6");
        assert_eq!(
            vars.get(OsStr::new("XAUTHORITY")).unwrap(),
            "/test/authority"
        );
        assert_eq!(
            vars.get(OsStr::new("XDG_ACTIVATION_TOKEN")).unwrap(),
            "new-token"
        );
        assert_eq!(vars.get(OsStr::new("PATH")).unwrap(), "old");
        assert_eq!(
            vars.get(OsStr::new("DBUS_SESSION_BUS_ADDRESS")).unwrap(),
            "old"
        );
        assert!(!vars.contains_key(OsStr::new("WAYLAND_SOCKET")));
        assert!(!vars.contains_key(OsStr::new("DESKTOP_STARTUP_ID")));
        let no_x = session_environment(vars.into_iter().collect(), OsStr::new("lawn-8"), None, "");
        for (key, _) in &no_x {
            assert!(
                ![
                    "WAYLAND_SOCKET",
                    "DISPLAY",
                    "XAUTHORITY",
                    "XDG_ACTIVATION_TOKEN",
                    "DESKTOP_STARTUP_ID"
                ]
                .iter()
                .any(|name| key == *name)
            );
        }
    }
}
