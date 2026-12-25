// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Display-manager entry point for the native Lawn desktop. Never falls back
//! to headless or acquires privilege. A ready-fd handshake precedes publishing
//! the Wayland activation environment to the session's own D-Bus.
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::{
    fs::MetadataExt,
    process::{CommandExt, ExitStatusExt},
};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus};
use std::time::{Duration, Instant};

const SOCKET: &str = "lawn-0";
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(5);
const DESKTOP: &str = "Lawn:Cutefish";

fn session_environment(
    private_bin: &Path,
    private_share: &Path,
    old_path: Option<&OsStr>,
    old_data: Option<&OsStr>,
) -> io::Result<Vec<(&'static str, OsString)>> {
    let mut paths = vec![private_bin.to_owned()];
    if let Some(old_path) = old_path {
        // An empty PATH component means the current directory; never use it
        // when resolving compatibility commands from an ordinary app launcher.
        paths.extend(std::env::split_paths(old_path).filter(|p| p.is_absolute()));
    }
    if !paths.iter().any(|p| p == Path::new("/usr/bin")) {
        paths.push(PathBuf::from("/usr/bin"));
    }
    let path = std::env::join_paths(paths).map_err(io::Error::other)?;
    let mut data = vec![private_share.to_owned()];
    if let Some(old_data) = old_data {
        data.extend(std::env::split_paths(old_data).filter(|p| p.is_absolute()));
    }
    for fallback in ["/usr/local/share", "/usr/share"] {
        let fallback = PathBuf::from(fallback);
        if !data.contains(&fallback) {
            data.push(fallback);
        }
    }
    let data = std::env::join_paths(data).map_err(io::Error::other)?;

    Ok(vec![
        ("XDG_SESSION_TYPE", "wayland".into()),
        ("XDG_SESSION_DESKTOP", "Lawn".into()),
        ("DESKTOP_SESSION", "lawn".into()),
        ("XDG_CURRENT_DESKTOP", DESKTOP.into()),
        ("WAYLAND_DISPLAY", SOCKET.into()),
        ("PATH", path),
        ("XDG_DATA_DIRS", data),
    ])
}
fn configure_child(child: &mut Command, variables: &[(&'static str, OsString)]) {
    child.envs(variables.iter().map(|(k, v)| (*k, v)));
    for key in [
        "DISPLAY",
        "XAUTHORITY",
        "WAYLAND_SOCKET",
        "XDG_ACTIVATION_TOKEN",
        "DESKTOP_STARTUP_ID",
        "GTK_IM_MODULE",
        "QT_IM_MODULE",
    ] {
        child.env_remove(key);
    }
}
fn runtime_dir(path: &Path, uid: u32) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(io::Error::other("XDG_RUNTIME_DIR must be absolute"));
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o777 != 0o700 {
        return Err(io::Error::other(
            "XDG_RUNTIME_DIR must be a private 0700 directory owned by this user",
        ));
    }
    for name in [SOCKET, "lawn-0.lock", "lawn-xwayland.json"] {
        match fs::symlink_metadata(path.join(name)) {
            Ok(_) => {
                return Err(io::Error::other(
                    "another Lawn session or stale runtime path exists; no files were removed",
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
fn child_exit_status(status: ExitStatus) -> ExitCode {
    if let Some(code) = status.code() {
        ExitCode::from(code.clamp(0, 255) as u8)
    } else {
        ExitCode::from((128 + status.signal().unwrap_or(1)).clamp(1, 255) as u8)
    }
}

#[allow(unsafe_code)]
mod supervisor {
    use super::*;
    use std::mem::MaybeUninit;

    pub(super) struct Signals {
        fd: OwnedFd,
        old: libc::sigset_t,
    }
    impl Signals {
        pub(super) fn new() -> io::Result<Self> {
            // SAFETY: all pointers refer to initialized/writable signal masks.
            unsafe {
                let mut set = MaybeUninit::<libc::sigset_t>::uninit();
                let mut old = MaybeUninit::<libc::sigset_t>::uninit();
                if libc::sigemptyset(set.as_mut_ptr()) != 0 {
                    return Err(io::Error::last_os_error());
                }
                let mut set = set.assume_init();
                for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                    if libc::sigaddset(&mut set, signal) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                if libc::sigprocmask(libc::SIG_BLOCK, &set, old.as_mut_ptr()) != 0 {
                    return Err(io::Error::last_os_error());
                }
                let old = old.assume_init();
                let fd = libc::signalfd(-1, &set, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
                if fd < 0 {
                    let error = io::Error::last_os_error();
                    libc::sigprocmask(libc::SIG_SETMASK, &old, ptr_null_mut());
                    return Err(error);
                }
                Ok(Self {
                    fd: OwnedFd::from_raw_fd(fd),
                    old,
                })
            }
        }
        pub(super) fn watch_child(&self, command: &mut Command, ready: Option<i32>) {
            let parent = unsafe { libc::getpid() };
            let old = self.old;
            // SAFETY: pre_exec only uses async-signal-safe Linux syscalls
            // after fork and before exec; no allocation, I/O streams, or locks.
            unsafe {
                command.pre_exec(move || {
                    if libc::sigprocmask(libc::SIG_SETMASK, &old, ptr_null_mut()) != 0
                        || libc::prctl(
                            libc::PR_SET_PDEATHSIG,
                            libc::SIGTERM,
                            0 as libc::c_ulong,
                            0 as libc::c_ulong,
                            0 as libc::c_ulong,
                        ) != 0
                        || libc::getppid() != parent
                    {
                        return Err(io::Error::last_os_error());
                    }
                    if let Some(fd) = ready {
                        if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
        }
        fn wait_poll(&self, ready: Option<i32>) -> io::Result<(bool, Option<i32>)> {
            let mut fds = [
                libc::pollfd {
                    fd: self.fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: ready.unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: fds has exactly two valid writable records for poll.
            let result = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 100) };
            if result < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    return Ok((false, None));
                }
                return Err(error);
            }
            let signal = if fds[0].revents & libc::POLLIN != 0 {
                let mut info = MaybeUninit::<libc::signalfd_siginfo>::uninit();
                // SAFETY: signalfd supplies a full Linux record, storage is sized.
                let n = unsafe {
                    libc::read(
                        self.fd.as_raw_fd(),
                        info.as_mut_ptr().cast(),
                        std::mem::size_of::<libc::signalfd_siginfo>(),
                    )
                };
                if n as usize == std::mem::size_of::<libc::signalfd_siginfo>() {
                    Some(unsafe { info.assume_init().ssi_signo } as i32)
                } else {
                    None
                }
            } else {
                None
            };
            Ok((
                fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0,
                signal,
            ))
        }
        pub(super) fn send(child: &Child, signal: i32) {
            // SAFETY: PID belongs to the live unreaped child owned by this process.
            unsafe {
                libc::kill(child.id() as i32, signal);
            }
        }
        pub(super) fn ready(&self, child: &mut Child, pipe: OwnedFd) -> io::Result<()> {
            let deadline = Instant::now() + READY_TIMEOUT;
            let mut pipe = fs::File::from(pipe);
            loop {
                if let Some(status) = child.try_wait()? {
                    return Err(io::Error::other(format!(
                        "compositor exited before readiness: {status}"
                    )));
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "compositor startup timed out",
                    ));
                }
                let (pipe_ready, signal) = self.wait_poll(Some(pipe.as_raw_fd()))?;
                if let Some(signal) = signal {
                    Self::send(child, signal);
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "session cancelled before readiness",
                    ));
                }
                if pipe_ready {
                    let mut byte = [0; 2];
                    if pipe.read(&mut byte)? != 1 || byte[0] != b'R' {
                        return Err(io::Error::other(
                            "compositor did not publish a valid ready byte",
                        ));
                    }
                    return Ok(());
                }
            }
        }
        pub(super) fn publish(
            &self,
            variables: &[(&'static str, OsString)],
            runtime: &Path,
            compositor: &mut Child,
        ) -> io::Result<()> {
            let mut command = Command::new("/usr/bin/dbus-update-activation-environment");
            // Don't overwrite user systemd's environment with PATH or other
            // arbitrary inherited values. Only the actual desktop/display.
            if runtime.join("systemd/private").exists() {
                command.arg("--systemd");
            }
            command.args([
                "WAYLAND_DISPLAY",
                "XDG_CURRENT_DESKTOP",
                "XDG_SESSION_TYPE",
                "XDG_SESSION_DESKTOP",
                "DESKTOP_SESSION",
                "XDG_DATA_DIRS",
            ]);
            configure_child(&mut command, variables);
            self.watch_child(&mut command, None);
            let mut update = command.spawn()?;
            let deadline = Instant::now() + ACTIVATION_TIMEOUT;
            let result = loop {
                let wait = match update.try_wait() {
                    Ok(wait) => wait,
                    Err(error) => break Err(error),
                };
                if let Some(status) = wait {
                    if status.success() {
                        break Ok(());
                    }
                    break Err(io::Error::other(
                        "D-Bus activation environment update failed",
                    ));
                }
                if Instant::now() >= deadline {
                    break Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "D-Bus activation environment update timed out",
                    ));
                }
                let event = match self.wait_poll(None) {
                    Ok(event) => event,
                    Err(error) => break Err(error),
                };
                if let (_, Some(signal)) = event {
                    Self::send(compositor, signal);
                    break Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "session cancelled during activation",
                    ));
                }
            };
            if !matches!(update.try_wait(), Ok(Some(_))) {
                let _ = update.kill();
                let _ = update.wait();
            }
            result
        }
        pub(super) fn run_child(&self, child: &mut Child) -> io::Result<ExitStatus> {
            let mut stopping = None;
            loop {
                if let Some(status) = child.try_wait()? {
                    return Ok(status);
                }
                if stopping.is_some_and(|deadline| Instant::now() >= deadline) {
                    let _ = child.kill();
                    return child.wait();
                }
                if let (_, Some(signal)) = self.wait_poll(None)? {
                    Self::send(child, signal);
                    stopping.get_or_insert(Instant::now() + Duration::from_secs(10));
                }
            }
        }
    }
    impl Drop for Signals {
        fn drop(&mut self) {
            unsafe {
                libc::sigprocmask(libc::SIG_SETMASK, &self.old, ptr_null_mut());
            }
        }
    }
    fn ptr_null_mut() -> *mut libc::sigset_t {
        std::ptr::null_mut()
    }

    pub(super) fn ready_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
        let mut fds = [-1; 2];
        // SAFETY: two writable descriptor slots are supplied; on success the
        // process owns both returned descriptors.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
    }
    pub(super) fn uid() -> u32 {
        unsafe { libc::getuid() }
    }
}

fn launch() -> io::Result<ExitCode> {
    let launcher = std::env::current_exe()?;
    let bin = launcher
        .parent()
        .ok_or_else(|| io::Error::other("missing installation bin directory"))?;
    let prefix = bin
        .parent()
        .ok_or_else(|| io::Error::other("missing installation prefix"))?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("the display manager must supply XDG_RUNTIME_DIR"))?;
    let uid = supervisor::uid();
    if uid == 0 {
        return Err(io::Error::other(
            "Lawn must run as an ordinary graphical session user",
        ));
    }
    runtime_dir(&runtime, uid)?;

    // PAM/logind normally exports a session bus. On a standalone login without
    // one, start a private bus for this session, then re-enter this launcher.
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none_or(|v| v.is_empty()) {
        use std::os::unix::fs::FileTypeExt;
        if fs::metadata(runtime.join("bus")).is_ok_and(|m| m.file_type().is_socket()) {
            let mut bus = OsString::from("unix:path=");
            bus.push(runtime.join("bus"));
            let err = Command::new(&launcher)
                .env("DBUS_SESSION_BUS_ADDRESS", bus)
                .exec();
            return Err(err);
        }
        let err = Command::new("/usr/bin/dbus-run-session")
            .arg("--")
            .arg(&launcher)
            .exec();
        return Err(err);
    }
    let variables = session_environment(
        &prefix.join("lib/lawn-compositor/bin"),
        &prefix.join("share/lawn-compositor"),
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("XDG_DATA_DIRS").as_deref(),
    )?;
    let signals = supervisor::Signals::new()?;
    let (read, write) = supervisor::ready_pipe()?;
    let mut command = Command::new(bin.join("lawn-compositor"));
    command
        .args([
            "--socket",
            SOCKET,
            "--ready-fd",
            &write.as_raw_fd().to_string(),
            "--xwayland-ready-file",
        ])
        .arg(runtime.join("lawn-xwayland.json"));
    configure_child(&mut command, &variables);
    signals.watch_child(&mut command, Some(write.as_raw_fd()));
    let mut child = command.spawn()?;
    drop(write);
    let result = signals
        .ready(&mut child, read)
        .and_then(|_| signals.publish(&variables, &runtime, &mut child))
        .and_then(|_| signals.run_child(&mut child).map(child_exit_status));
    if result.is_err() && child.try_wait()?.is_none() {
        supervisor::Signals::send(&child, libc::SIGTERM);
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if child.try_wait()?.is_some() {
                break;
            }
            if Instant::now() >= until {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    result
}
fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        (Some(help), None) if help == "--help" => {
            println!("lawn-session — display-manager entry for the native Lawn Wayland desktop");
            ExitCode::SUCCESS
        }
        (None, None) => match launch() {
            Ok(result) => result,
            Err(error) => {
                eprintln!("lawn-session: {error}");
                ExitCode::FAILURE
            }
        },
        _ => {
            eprintln!("lawn-session: does not accept compositor or privilege options");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixed_session_environment_does_not_inherit_other_display_or_relative_path() {
        let env = session_environment(
            Path::new("/usr/lib/lawn-compositor/bin"),
            Path::new("/usr/share/lawn-compositor"),
            Some(OsStr::new(":/usr/bin:.:/opt/bin")),
            Some(OsStr::new("/opt/share:.:/usr/share")),
        )
        .unwrap();
        assert_eq!(
            env.iter().find(|x| x.0 == "WAYLAND_DISPLAY").unwrap().1,
            SOCKET
        );
        assert_eq!(
            env.iter().find(|x| x.0 == "XDG_CURRENT_DESKTOP").unwrap().1,
            DESKTOP
        );
        assert_eq!(
            env.iter().find(|x| x.0 == "PATH").unwrap().1,
            "/usr/lib/lawn-compositor/bin:/usr/bin:/opt/bin"
        );
        assert_eq!(
            env.iter().find(|x| x.0 == "XDG_DATA_DIRS").unwrap().1,
            "/usr/share/lawn-compositor:/opt/share:/usr/share:/usr/local/share"
        );
    }
    #[test]
    fn runtime_path_refuses_relative_nonprivate_and_existing_socket() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let path =
            std::env::temp_dir().join(format!("lawn-session-runtime-test-{}", std::process::id()));
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let _cleanup = Cleanup(path.clone());
        assert!(runtime_dir(Path::new("relative"), supervisor::uid()).is_err());
        assert!(runtime_dir(&path, supervisor::uid()).is_ok());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(runtime_dir(&path, supervisor::uid()).is_err());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(path.join("lawn-0.lock"), b"private fixture").unwrap();
        assert!(runtime_dir(&path, supervisor::uid()).is_err());
        assert_eq!(
            fs::read(path.join("lawn-0.lock")).unwrap(),
            b"private fixture"
        );
    }
}
