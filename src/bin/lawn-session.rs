// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Display-manager entry point for the native Lawn desktop. Never falls back
//! to headless or acquires privilege. A ready-fd handshake precedes publishing
//! the Wayland activation environment to the session's own D-Bus.
use lawn_compositor::{
    core::session_supervision::{
        REPLACE_SOCKET, ReplaceListener, SESSION_SOCKET, validate_runtime_dir,
    },
    display::vrr_output_selection::VrrOutputSelection,
    xwayland::runtime_directory::PREFIX,
};
use lawn_toolkit::base::json::Value;
use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::{
    fs::{FileTypeExt, MetadataExt},
    process::{CommandExt, ExitStatusExt},
};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus};
use std::time::{Duration, Instant};

const SOCKET: &str = SESSION_SOCKET;
const RESTART_LIMIT: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(60);
const RESTART_DELAY: Duration = Duration::from_millis(500);
const XWAYLAND_READY_FILE: &str = "lawn-xwayland.json";
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(5);
const DESKTOP: &str = "Lawn:Cutefish";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum SessionRenderer {
    #[default]
    Gles,
}
impl SessionRenderer {
    fn argument(self) -> &'static str {
        match self {
            Self::Gles => "--renderer=gles",
        }
    }
}

/// The launcher owns the socket, readiness fd and activation environment.
/// Only these typed choices can cross either re-exec into the compositor.
/// The VRR selection is the same exact persistent-key type as the native
/// compositor; it grants no KMS capability or session authority.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct SessionOptions {
    renderer: SessionRenderer,
    drm_device: Option<PathBuf>,
    vrr_outputs: VrrOutputSelection,
}
#[derive(Debug, Eq, PartialEq)]
enum LauncherAction {
    Help,
    Launch(SessionOptions),
}
fn invalid_option(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Only primary DRM card nodes are selectable here. Render nodes, device
/// aliases, relative/arbitrary paths and option-shaped values cannot reach
/// the child. The native backend still independently validates the seat-
/// loaned FD and the actual renderer/physical device.
fn primary_drm_path(value: &str) -> Option<PathBuf> {
    let card = value.strip_prefix("/dev/dri/card")?;
    if card.is_empty()
        || !card.bytes().all(|byte| byte.is_ascii_digit())
        || (card.len() > 1 && card.starts_with('0'))
        || card.parse::<u32>().is_err()
    {
        return None;
    }
    Some(PathBuf::from(value))
}

fn parse_launcher_args(args: impl IntoIterator<Item = OsString>) -> io::Result<LauncherAction> {
    let mut args = args.into_iter().peekable();
    if args.peek().is_some_and(|arg| arg == "--help") {
        args.next();
        return if args.next().is_none() {
            Ok(LauncherAction::Help)
        } else {
            Err(invalid_option("--help must be used on its own"))
        };
    }
    let mut renderer = None;
    let mut drm_device = None;
    let mut vrr_keys = Vec::new();
    while let Some(arg) = args.next() {
        let arg = arg
            .to_str()
            .ok_or_else(|| invalid_option("invalid launcher argument encoding"))?;
        let (option, value) = match arg.split_once('=') {
            Some((option, value)) => (option, OsString::from(value)),
            None if matches!(arg, "--renderer" | "--drm-device" | "--vrr-output") => (
                arg,
                args.next()
                    .ok_or_else(|| invalid_option("missing launcher option value"))?,
            ),
            _ => {
                return Err(invalid_option(
                    "unsupported launcher option; only renderer, primary DRM device and exact VRR output keys are configurable",
                ));
            }
        };
        let value = value
            .to_str()
            .ok_or_else(|| invalid_option("invalid launcher option value encoding"))?;
        match option {
            "--renderer" if renderer.is_none() => {
                renderer = Some(match value {
                    "gles" => SessionRenderer::Gles,
                    "vulkan" => {
                        return Err(invalid_option(
                            "Vulkan renderer is available only in the vulkan development branch",
                        ));
                    }
                    _ => return Err(invalid_option("renderer must be gles")),
                });
            }
            "--drm-device" if drm_device.is_none() => {
                drm_device = Some(primary_drm_path(value).ok_or_else(|| {
                    invalid_option("DRM device must be a primary /dev/dri/cardN node")
                })?);
            }
            "--vrr-output" => vrr_keys.push(value.to_owned()),
            "--renderer" | "--drm-device" => {
                return Err(invalid_option("duplicate launcher option"));
            }
            _ => {
                return Err(invalid_option(
                    "unsupported launcher option; only renderer, primary DRM device and exact VRR output keys are configurable",
                ));
            }
        }
    }
    Ok(LauncherAction::Launch(SessionOptions {
        renderer: renderer.unwrap_or_default(),
        drm_device,
        vrr_outputs: VrrOutputSelection::from_keys(&vrr_keys).map_err(invalid_option)?,
    }))
}
impl SessionOptions {
    /// Canonical, typed arguments only; no original argv is retained.
    fn arguments(&self) -> Vec<OsString> {
        let mut args = vec![self.renderer.argument().into()];
        if let Some(device) = &self.drm_device {
            let mut arg = OsString::from("--drm-device=");
            arg.push(device);
            args.push(arg);
        }
        // Each exact validated key stays one argv value, including across
        // dbus-run-session. No user string becomes another option or shell.
        for key in self.vrr_outputs.keys() {
            let mut arg = OsString::from("--vrr-output=");
            arg.push(key);
            args.push(arg);
        }
        args
    }

    fn validate_renderer(&self) -> io::Result<()> {
        Ok(())
    }

    fn validate_device(&self) -> io::Result<()> {
        if let Some(device) = &self.drm_device
            && !fs::metadata(device).is_ok_and(|meta| meta.file_type().is_char_device())
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "requested primary DRM device is unavailable",
            ));
        }
        Ok(())
    }
}

fn launcher_reexec(
    launcher: &Path,
    options: &SessionOptions,
    existing_bus: Option<OsString>,
) -> Command {
    let mut command = if let Some(bus) = existing_bus {
        let mut command = Command::new(launcher);
        command.env("DBUS_SESSION_BUS_ADDRESS", bus);
        command
    } else {
        let mut command = Command::new("/usr/bin/dbus-run-session");
        command.arg("--").arg(launcher);
        command
    };
    command.args(options.arguments());
    command
}

fn compositor_command(
    bin: &Path,
    runtime: &Path,
    ready_fd: i32,
    options: &SessionOptions,
) -> Command {
    let mut command = Command::new(bin.join("lawn-compositor"));
    command
        .args(options.arguments())
        .args([
            "--socket",
            SOCKET,
            "--ready-fd",
            &ready_fd.to_string(),
            "--xwayland-ready-file",
        ])
        .arg(runtime.join(XWAYLAND_READY_FILE));
    command
}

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
        ("QT_WAYLAND_RECONNECT", "1".into()),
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
    validate_runtime_dir(path, uid)?;
    for name in [SOCKET, "lawn-0.lock", XWAYLAND_READY_FILE, REPLACE_SOCKET] {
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
/// The compositor publishes its lazy X11 listener and private cookie file
/// before sending the Wayland readiness byte. Only that exact local endpoint,
/// not the launcher's inherited DISPLAY, is valid for activation.
fn xwayland_endpoint(runtime: &Path, uid: u32) -> io::Result<Option<(String, PathBuf)>> {
    use rustix::fs::{Mode, OFlags, open};

    let fd = match open(
        runtime.join(XWAYLAND_READY_FILE),
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let file = fs::File::from(fd);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != uid || metadata.mode() & 0o777 != 0o600 {
        return Err(io::Error::other("invalid Xwayland readiness file"));
    }
    // Bound the read even if another process changes the file after opening.
    const MAX_BYTES: u64 = 4096;
    let mut text = String::new();
    file.take(MAX_BYTES + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_BYTES {
        return Err(io::Error::other("oversized Xwayland readiness file"));
    }
    let json =
        Value::parse(&text).ok_or_else(|| io::Error::other("invalid Xwayland readiness JSON"))?;
    let display = json["DISPLAY"].as_str("");
    let number = display
        .strip_prefix(':')
        .and_then(|number| number.parse::<u16>().ok());
    if number.is_none_or(|number| display != format!(":{number}")) {
        return Err(io::Error::other("invalid local Xwayland display"));
    }
    let authority = PathBuf::from(json["XAUTHORITY"].as_str(""));
    let directory = authority
        .parent()
        .filter(|parent| parent.parent() == Some(runtime))
        .filter(|parent| {
            parent
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| {
                    name.strip_prefix(PREFIX).is_some_and(|suffix| {
                        suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
                    })
                })
        })
        .filter(|_| authority.file_name() == Some(OsStr::new("Xauthority")))
        .ok_or_else(|| io::Error::other("invalid Xwayland authority path"))?;
    let parent = fs::symlink_metadata(directory)?;
    let cookie = fs::symlink_metadata(&authority)?;
    if !parent.is_dir()
        || parent.uid() != uid
        || parent.mode() & 0o777 != 0o700
        || !cookie.is_file()
        || cookie.uid() != uid
        || cookie.mode() & 0o777 != 0o600
    {
        return Err(io::Error::other("nonprivate Xwayland authority"));
    }
    Ok(Some((display.to_owned(), authority)))
}

fn activation_command(
    variables: &[(&'static str, OsString)],
    runtime: &Path,
    x11: Option<&(String, PathBuf)>,
) -> Command {
    let mut command = Command::new("/usr/bin/dbus-update-activation-environment");
    // Don't overwrite user systemd's environment with PATH or other
    // arbitrary inherited values. Only the actual desktop/display.
    if runtime.join("systemd/private").exists() {
        command.arg("--systemd");
    }
    command.args([
        "WAYLAND_DISPLAY",
        "QT_WAYLAND_RECONNECT",
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_TYPE",
        "XDG_SESSION_DESKTOP",
        "DESKTOP_SESSION",
        "XDG_DATA_DIRS",
        "DISPLAY",
        "XAUTHORITY",
    ]);
    configure_child(&mut command, variables);
    // dbus-update-activation-environment ignores unset variables. Replace
    // a previous session's X11 values explicitly, using empty values when
    // the optional frontend could not start.
    command.env("DISPLAY", x11.map_or("", |(display, _)| display.as_str()));
    command.env(
        "XAUTHORITY",
        x11.map_or(OsStr::new(""), |(_, authority)| authority.as_os_str()),
    );
    command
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

    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum GenerationExit {
        Logout(ExitStatus),
        Replace,
        Crash(ExitStatus),
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum StopIntent {
        Running,
        Replace(Instant),
        Logout(Instant),
    }
    impl StopIntent {
        fn deadline(self) -> Option<Instant> {
            match self {
                Self::Running => None,
                Self::Replace(deadline) | Self::Logout(deadline) => Some(deadline),
            }
        }
        pub(super) fn logout(self, now: Instant) -> Self {
            Self::Logout(self.deadline().unwrap_or(now + Duration::from_secs(10)))
        }
        pub(super) fn outcome(self, status: ExitStatus) -> GenerationExit {
            match self {
                Self::Replace(_) => GenerationExit::Replace,
                Self::Logout(_) => GenerationExit::Logout(status),
                Self::Running if status.success() => GenerationExit::Logout(status),
                Self::Running => GenerationExit::Crash(status),
            }
        }
    }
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
        pub(super) fn watch_child(&self, command: &mut Command, descriptors: &[i32]) {
            let inherited = descriptors.to_vec();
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
                    // Match the other native process owners: inherited DM
                    // descriptors cannot leak into a worker or bus helper.
                    if libc::syscall(
                        libc::SYS_close_range,
                        3u32,
                        u32::MAX,
                        libc::CLOSE_RANGE_CLOEXEC,
                    ) < 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    for &fd in &inherited {
                        if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    Ok(())
                });
            }
        }
        fn wait_poll(&self, ready: Option<i32>) -> io::Result<(bool, Option<i32>)> {
            self.wait_event(ready, None, 100)
        }
        // During the steady state, the pidfd replaces periodic child
        // polling. Startup and activation retain their existing deadlines.
        pub(super) fn wait_event(
            &self,
            ready: Option<i32>,
            child: Option<i32>,
            timeout_ms: i32,
        ) -> io::Result<(bool, Option<i32>)> {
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
                libc::pollfd {
                    fd: child.unwrap_or(-1),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: fds contains three writable poll records. Negative
            // optional descriptors are ignored by poll.
            let result =
                unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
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
        pub(super) fn ready(
            &self,
            child: &mut Child,
            pipe: OwnedFd,
            control: &ReplaceListener,
        ) -> io::Result<()> {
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
                if signal.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "session cancelled before readiness",
                    ));
                }
                control.accept(false)?;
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
            control: &ReplaceListener,
        ) -> io::Result<()> {
            let x11 = match xwayland_endpoint(runtime, uid()) {
                Ok(endpoint) => endpoint,
                Err(error) => {
                    // Xwayland is optional. Do not block Wayland startup or
                    // carry inherited/invalid X11 authority to activated apps.
                    eprintln!("lawn-session: cannot use Xwayland activation endpoint: {error}");
                    None
                }
            };
            let mut command = activation_command(variables, runtime, x11.as_ref());
            self.watch_child(&mut command, &[]);
            let mut update = command.spawn()?;
            let deadline = Instant::now() + ACTIVATION_TIMEOUT;
            let result = loop {
                match compositor.try_wait() {
                    Ok(Some(status)) => {
                        break Err(io::Error::other(format!(
                            "compositor exited during activation: {status}"
                        )));
                    }
                    Err(error) => break Err(error),
                    Ok(None) => {}
                }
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
                if let (_, Some(_)) = event {
                    break Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "session cancelled during activation",
                    ));
                }
                if let Err(error) = control.accept(false) {
                    break Err(error);
                }
            };
            if !matches!(update.try_wait(), Ok(Some(_))) {
                let _ = update.kill();
                let _ = update.wait();
            }
            result
        }
        pub(super) fn run_child(
            &self,
            child: &mut Child,
            endpoints: &mut SessionEndpoints,
        ) -> io::Result<GenerationExit> {
            use rustix::process::{Pid, PidfdFlags, pidfd_open};
            // Owned unreaped child: a pidfd cannot refer to a recycled PID.
            let pidfd = pidfd_open(Pid::from_child(child), PidfdFlags::empty())?;
            let mut intent = StopIntent::Running;
            loop {
                let timeout_ms = intent.deadline().map_or(-1, |deadline| {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    // Round up to avoid polling repeatedly just before a deadline.
                    remaining
                        .as_millis()
                        .saturating_add(1)
                        .min(i32::MAX as u128) as i32
                });
                let (request, signal) = self.wait_event(
                    endpoints.replace.as_ref().map(ReplaceListener::raw_fd),
                    Some(pidfd.as_raw_fd()),
                    timeout_ms,
                )?;
                // A logout wins over a pending explicit replacement, even
                // if the old generation has already started shutting down.
                if let Some(signal) = signal {
                    intent = intent.logout(Instant::now());
                    endpoints.withdraw();
                    if child.try_wait()?.is_none() {
                        Self::send(child, signal);
                    }
                }
                if let Some(status) = child.try_wait()? {
                    return Ok(intent.outcome(status));
                }
                if intent
                    .deadline()
                    .is_some_and(|deadline| Instant::now() >= deadline)
                {
                    let _ = child.kill();
                    return child.wait().map(|status| intent.outcome(status));
                }
                if request
                    && let Some(control) = &endpoints.replace
                    && control.accept(intent == StopIntent::Running)?
                {
                    Self::send(child, libc::SIGTERM);
                    intent = StopIntent::Replace(Instant::now() + Duration::from_secs(10));
                }
            }
        }

        /// Wait on the same signal source during backoff. No restart may
        /// happen after the display manager has ended the session.
        pub(super) fn backoff(&self, control: &ReplaceListener) -> io::Result<bool> {
            let until = Instant::now() + RESTART_DELAY;
            loop {
                let (request, signal) = self.wait_poll(Some(control.raw_fd()))?;
                if signal.is_some() {
                    return Ok(false);
                }
                if request {
                    control.accept(false)?;
                }
                if Instant::now() >= until {
                    return Ok(true);
                }
            }
        }

        pub(super) fn terminate(child: &mut Child) -> io::Result<()> {
            if child.try_wait()?.is_none() {
                Self::send(child, libc::SIGTERM);
                let until = Instant::now() + Duration::from_secs(10);
                loop {
                    if child.try_wait()?.is_some() {
                        break;
                    }
                    if Instant::now() >= until {
                        let _ = child.kill();
                        child.wait()?;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            Ok(())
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

/// Supervisor owns the listening socket (and its lock file) for the full
/// display-manager session. Its worker owns only the inherited descriptor.
struct SessionEndpoints {
    wayland: wayland_server::ListeningSocket,
    replace: Option<ReplaceListener>,
    runtime: PathBuf,
}
impl SessionEndpoints {
    fn bind(runtime: &Path) -> io::Result<Self> {
        let wayland = wayland_server::ListeningSocket::bind_absolute(runtime.join(SOCKET))
            .map_err(io::Error::other)?;
        let replace = Some(ReplaceListener::bind(runtime)?);
        Ok(Self {
            wayland,
            replace,
            runtime: runtime.to_owned(),
        })
    }
    /// Stop admitting new connections on real logout. Keep the lock until
    /// the last worker is reaped; a second launcher cannot race teardown.
    fn withdraw(&mut self) {
        self.replace.take();
        let _ = fs::remove_file(self.runtime.join(SOCKET));
    }
    fn clear_xwayland_publication(&self) -> io::Result<()> {
        match fs::remove_file(self.runtime.join(XWAYLAND_READY_FILE)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}

#[derive(Default)]
struct RestartBudget(VecDeque<Instant>);
impl RestartBudget {
    fn record_crash(&mut self, now: Instant) -> bool {
        while self
            .0
            .front()
            .is_some_and(|old| now.duration_since(*old) >= RESTART_WINDOW)
        {
            self.0.pop_front();
        }
        if self.0.len() >= RESTART_LIMIT {
            return false;
        }
        self.0.push_back(now);
        true
    }
}

fn configure_generation(command: &mut Command, fd: i32, recovery: bool) {
    command.arg("--wayland-fd").arg(fd.to_string());
    if recovery {
        command.arg("--recovery");
    }
}

fn launch(options: SessionOptions) -> io::Result<ExitCode> {
    // Reject an unavailable explicit backend before starting a session bus
    // or examining any runtime/seat path; the compositor independently
    // checks its own compiled feature and actual device support.
    options.validate_renderer()?;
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
    options.validate_device()?;
    runtime_dir(&runtime, uid)?;

    // PAM/logind normally exports a session bus. On a standalone login without
    // one, start a private bus for this session, then re-enter this launcher.
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none_or(|v| v.is_empty()) {
        if fs::metadata(runtime.join("bus")).is_ok_and(|m| m.file_type().is_socket()) {
            let mut bus = OsString::from("unix:path=");
            bus.push(runtime.join("bus"));
            return Err(launcher_reexec(&launcher, &options, Some(bus)).exec());
        }
        return Err(launcher_reexec(&launcher, &options, None).exec());
    }
    let variables = session_environment(
        &prefix.join("lib/lawn-compositor/bin"),
        &prefix.join("share/lawn-compositor"),
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("XDG_DATA_DIRS").as_deref(),
    )?;
    let signals = supervisor::Signals::new()?;
    let mut endpoints = SessionEndpoints::bind(&runtime)?;
    let mut recovery = false;
    let mut budget = RestartBudget::default();
    loop {
        let (read, write) = supervisor::ready_pipe()?;
        let mut command = compositor_command(bin, &runtime, write.as_raw_fd(), &options);
        let listener_fd = endpoints.wayland.as_raw_fd();
        configure_generation(&mut command, listener_fd, recovery);
        configure_child(&mut command, &variables);
        signals.watch_child(&mut command, &[write.as_raw_fd(), listener_fd]);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) if recovery => {
                eprintln!("lawn-session: replacement exec failed: {error}");
                if !budget.record_crash(Instant::now()) {
                    return Err(error);
                }
                if !signals.backoff(endpoints.replace.as_ref().expect("live session control"))? {
                    return Ok(ExitCode::SUCCESS);
                }
                continue;
            }
            Err(error) => return Err(error),
        };
        drop(write);
        let control = endpoints.replace.as_ref().expect("live session control");
        let startup = signals
            .ready(&mut child, read, control)
            .and_then(|_| signals.publish(&variables, &runtime, &mut child, control));

        let outcome = match startup {
            Ok(()) => {
                eprintln!("lawn-session: compositor ready (pid={})", child.id());
                signals.run_child(&mut child, &mut endpoints)
            }
            Err(error) => {
                // An initial failure belongs to the display manager.
                // A recovery failure may retry within the same crash budget.
                if !recovery || error.kind() == io::ErrorKind::Interrupted {
                    endpoints.withdraw();
                    supervisor::Signals::terminate(&mut child)?;
                    endpoints.clear_xwayland_publication()?;
                    return Err(error);
                }
                eprintln!("lawn-session: replacement startup failed: {error}");
                supervisor::Signals::terminate(&mut child)?;
                Ok(supervisor::GenerationExit::Crash(child.wait()?))
            }
        };
        let outcome = match outcome {
            Ok(outcome) => outcome,
            Err(error) => {
                endpoints.withdraw();
                supervisor::Signals::terminate(&mut child)?;
                endpoints.clear_xwayland_publication()?;
                return Err(error);
            }
        };
        // The worker is reaped: never allow two generations to own DRM,
        // authentication, or their private shell endpoints concurrently.
        endpoints.clear_xwayland_publication()?;
        match outcome {
            supervisor::GenerationExit::Logout(status) => return Ok(child_exit_status(status)),
            supervisor::GenerationExit::Replace => {
                eprintln!("lawn-session: replacing compositor");
            }
            supervisor::GenerationExit::Crash(status) => {
                if !budget.record_crash(Instant::now()) {
                    eprintln!("lawn-session: compositor restart budget exhausted ({status})");
                    return Ok(ExitCode::FAILURE);
                }
                eprintln!("lawn-session: compositor failed ({status}); recovering locked");
            }
        }
        recovery = true;
        if !signals.backoff(endpoints.replace.as_ref().expect("live session control"))? {
            return Ok(ExitCode::SUCCESS);
        }
    }
}
fn main() -> ExitCode {
    match parse_launcher_args(std::env::args_os().skip(1)) {
        Ok(LauncherAction::Help) => {
            println!("lawn-session — display-manager entry for the native Lawn Wayland desktop");
            println!(
                "Usage: lawn-session [--renderer=gles] [--drm-device=/dev/dri/cardN] [--vrr-output=<persistent-display-key>]..."
            );
            println!(
                "Fixed refresh is the default; --vrr-output is repeatable and experimental for selected physical monitors."
            );
            println!("EGL/GLES is the native renderer.");
            ExitCode::SUCCESS
        }
        Ok(LauncherAction::Launch(options)) => match launch(options) {
            Ok(result) => result,
            Err(error) => {
                eprintln!("lawn-session: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("lawn-session: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supervisor_passes_only_selected_startup_fds_to_exec() {
        let signals = supervisor::Signals::new().unwrap();
        let (first_read, first_write) = supervisor::ready_pipe().unwrap();
        let (second_read, second_write) = supervisor::ready_pipe().unwrap();
        let (_unused_read, unused_write) = supervisor::ready_pipe().unwrap();
        let mut command = Command::new("/usr/bin/python3");
        command.args([
            "-c",
            "import os,sys; a,b,c=map(int,sys.argv[1:]); os.write(a,b'R'); os.write(b,b'L'); assert not os.path.exists('/proc/self/fd/'+str(c))",
            &first_write.as_raw_fd().to_string(),
            &second_write.as_raw_fd().to_string(),
            &unused_write.as_raw_fd().to_string(),
        ]);
        signals.watch_child(
            &mut command,
            &[first_write.as_raw_fd(), second_write.as_raw_fd()],
        );
        let mut child = command.spawn().unwrap();
        drop(first_write);
        drop(second_write);
        assert!(child.wait().unwrap().success());
        let mut first = Vec::new();
        let mut second = Vec::new();
        fs::File::from(first_read).read_to_end(&mut first).unwrap();
        fs::File::from(second_read)
            .read_to_end(&mut second)
            .unwrap();
        assert_eq!(first, b"R");
        assert_eq!(second, b"L");
    }

    #[test]
    fn supervisor_wakes_on_owned_child_pidfd() {
        use rustix::process::{Pid, PidfdFlags, pidfd_open};
        let signals = supervisor::Signals::new().unwrap();
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exit 7"])
            .spawn()
            .unwrap();
        let fd = pidfd_open(Pid::from_child(&child), PidfdFlags::empty()).unwrap();
        let (_, signal) = signals
            .wait_event(None, Some(fd.as_raw_fd()), 2_000)
            .unwrap();
        assert!(signal.is_none());
        assert_eq!(
            child.try_wait().unwrap().and_then(|status| status.code()),
            Some(7)
        );
    }

    #[test]
    fn restart_budget_bounds_crash_loops_but_recovers_after_stable_time() {
        let mut budget = RestartBudget::default();
        let now = Instant::now();
        for i in 0..RESTART_LIMIT {
            assert!(budget.record_crash(now + Duration::from_secs(i as u64)));
        }
        assert!(!budget.record_crash(now + Duration::from_secs(10)));
        assert!(budget.record_crash(now + RESTART_WINDOW + Duration::from_secs(3)));
    }

    #[test]
    fn exit_intent_distinguishes_crash_replace_and_logout() {
        use supervisor::{GenerationExit, StopIntent};
        let ok = ExitStatus::from_raw(0);
        let crash = ExitStatus::from_raw(libc::SIGSEGV);
        let now = Instant::now();
        assert_eq!(StopIntent::Running.outcome(ok), GenerationExit::Logout(ok));
        assert_eq!(
            StopIntent::Running.outcome(crash),
            GenerationExit::Crash(crash)
        );
        let replacing = StopIntent::Replace(now + Duration::from_secs(10));
        assert_eq!(replacing.outcome(ok), GenerationExit::Replace);
        assert_eq!(replacing.outcome(crash), GenerationExit::Replace);
        assert_eq!(
            replacing.logout(now).outcome(crash),
            GenerationExit::Logout(crash)
        );
    }

    #[test]
    fn replacement_generation_arguments_always_request_locked_recovery() {
        let mut command = compositor_command(
            Path::new("/usr/bin"),
            Path::new("/run/user/1000"),
            19,
            &SessionOptions::default(),
        );
        configure_generation(&mut command, 21, true);
        let args = values(&command);
        assert_eq!(
            &args[args.len() - 3..],
            ["--wayland-fd", "21", "--recovery"].map(OsString::from)
        );
        let mut initial = compositor_command(
            Path::new("/usr/bin"),
            Path::new("/run/user/1000"),
            19,
            &SessionOptions::default(),
        );
        configure_generation(&mut initial, 21, false);
        assert!(!values(&initial).contains(&OsString::from("--recovery")));
    }

    fn parse(args: &[&str]) -> io::Result<LauncherAction> {
        parse_launcher_args(args.iter().map(OsString::from))
    }
    fn values(command: &Command) -> Vec<OsString> {
        command.get_args().map(OsStr::to_owned).collect()
    }

    #[test]
    fn renderer_is_explicitly_typed_and_default_is_gles() {
        let default = LauncherAction::Launch(SessionOptions::default());
        assert_eq!(parse(&[]).unwrap(), default);
        assert_eq!(parse(&["--renderer=gles"]).unwrap(), default);
        assert_eq!(parse(&["--renderer", "gles"]).unwrap(), default);
        assert_eq!(parse(&["--help"]).unwrap(), LauncherAction::Help);
        let expected = LauncherAction::Launch(SessionOptions {
            renderer: SessionRenderer::Gles,
            drm_device: Some(PathBuf::from("/dev/dri/card12")),
            ..Default::default()
        });
        assert_eq!(
            parse(&["--renderer=gles", "--drm-device=/dev/dri/card12"]).unwrap(),
            expected
        );
        assert_eq!(
            parse(&["--drm-device", "/dev/dri/card12", "--renderer", "gles"]).unwrap(),
            expected
        );
    }

    #[test]
    fn compiled_renderer_gate_preserves_gles_and_rejects_deferred_backend() {
        assert!(SessionOptions::default().validate_renderer().is_ok());
        assert!(parse(&["--renderer=vulkan"]).is_err());
    }

    #[test]
    fn no_compositor_authority_or_ambiguous_arguments_can_pass_through() {
        for args in [
            vec!["--login"],
            vec!["--no-drm"],
            vec!["--ready-fd=4"],
            vec!["--socket", "attacker"],
            vec!["--xwayland-ready-file=/tmp/forged"],
            vec!["--capture-client=/tmp/client"],
            vec!["--clipboard-client=anything"],
            vec!["--computer-control-client=anything"],
            vec!["--shell-control-socket=anything"],
            vec!["--display-config-service=anything"],
            vec!["--renderer=vulkan", "--"],
            vec!["--renderer=vulkan", "--renderer=gles"],
            vec![
                "--drm-device=/dev/dri/card0",
                "--drm-device",
                "/dev/dri/card1",
            ],
            vec!["--renderer"],
            vec!["--renderer="],
            vec!["--renderer=software"],
            vec!["--renderer", "--login"],
            vec!["--drm-device"],
            vec!["--drm-device", "--login"],
            vec!["--help", "--renderer=vulkan"],
            vec!["--renderer=vulkan", "--help"],
            vec!["gles"],
        ] {
            assert!(parse(&args).is_err(), "unexpectedly accepted {args:?}");
        }
        use std::os::unix::ffi::OsStringExt;
        assert!(parse_launcher_args([OsString::from_vec(b"--renderer=\xff".to_vec())]).is_err());
    }

    #[test]
    fn only_canonical_primary_drm_nodes_are_selectable_without_accessing_devices() {
        for value in [
            "",
            "card0",
            "./dev/dri/card0",
            "/tmp/card0",
            "/dev/null",
            "/dev/dri/renderD128",
            "/dev/dri/controlD64",
            "/dev/dri/card",
            "/dev/dri/card00",
            "/dev/dri/card-1",
            "/dev/dri/card4294967296",
            "/dev/dri/by-path/pci-card",
            "/dev/dri/../card0",
            "/dev/dri/card0/../card1",
            "/dev/dri/card0=--login",
        ] {
            assert!(parse(&["--drm-device", value]).is_err(), "{value}");
        }
        for value in ["/dev/dri/card0", "/dev/dri/card1", "/dev/dri/card123"] {
            assert!(parse(&["--drm-device", value]).is_ok(), "{value}");
        }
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
            VrrOutputSelection::from_keys(&[edid.clone(), port.to_owned(), literal.to_owned()])
                .unwrap();
        assert_eq!(options.vrr_outputs, expected);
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
        let (_read, write) = supervisor::ready_pipe().unwrap();
        let ready_fd = write.as_raw_fd();
        assert!(ready_fd >= 3);
        let child = compositor_command(
            Path::new("/usr/bin"),
            Path::new("/run/user/1000"),
            ready_fd,
            &options,
        );
        assert_eq!(child.get_program(), "/usr/bin/lawn-compositor");
        let child_args = values(&child);
        assert_eq!(&child_args[..typed.len()], typed.as_slice());
        let mut argv = vec!["lawn-compositor".to_owned()];
        argv.extend(child_args.into_iter().map(|arg| arg.into_string().unwrap()));
        let parsed = CompositorOptions::parse(&argv, true).expect("actual compositor parser");
        assert_eq!(parsed.vrr_outputs, expected);
        assert!(!parsed.login && !parsed.no_drm);
        assert_eq!(parsed.ready_fd, ready_fd);
        assert!(SessionOptions::default().vrr_outputs.is_empty());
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
    fn both_dbus_reexec_routes_and_the_compositor_receive_same_canonical_choices() {
        let LauncherAction::Launch(options) =
            parse(&["--drm-device", "/dev/dri/card2", "--renderer", "gles"]).unwrap()
        else {
            panic!("expected launch options");
        };
        let launcher = Path::new("/usr/bin/lawn-session");
        let runtime = Path::new("/run/user/1000");
        let typed = [
            OsString::from("--renderer=gles"),
            OsString::from("--drm-device=/dev/dri/card2"),
        ];
        let existing = launcher_reexec(
            launcher,
            &options,
            Some("unix:path=/run/user/1000/bus".into()),
        );
        assert_eq!(existing.get_program(), launcher);
        assert_eq!(values(&existing), typed);
        assert!(existing.get_envs().any(|(key, value)| {
            key == "DBUS_SESSION_BUS_ADDRESS"
                && value == Some(OsStr::new("unix:path=/run/user/1000/bus"))
        }));
        let private = launcher_reexec(launcher, &options, None);
        assert_eq!(private.get_program(), "/usr/bin/dbus-run-session");
        assert_eq!(
            values(&private),
            [
                OsString::from("--"),
                launcher.as_os_str().to_owned(),
                typed[0].clone(),
                typed[1].clone()
            ]
        );
        // Reparse precisely what the re-exec will receive, not the user argv.
        assert_eq!(
            parse_launcher_args(values(&existing)).unwrap(),
            LauncherAction::Launch(options.clone())
        );
        assert_eq!(
            parse_launcher_args(values(&private).into_iter().skip(2)).unwrap(),
            LauncherAction::Launch(options.clone())
        );
        let compositor = compositor_command(Path::new("/usr/bin"), runtime, 19, &options);
        assert_eq!(compositor.get_program(), "/usr/bin/lawn-compositor");
        assert_eq!(
            values(&compositor),
            [
                "--renderer=gles",
                "--drm-device=/dev/dri/card2",
                "--socket",
                "lawn-0",
                "--ready-fd",
                "19",
                "--xwayland-ready-file",
                "/run/user/1000/lawn-xwayland.json"
            ]
            .map(OsString::from)
        );
        let default = compositor_command(
            Path::new("/usr/bin"),
            runtime,
            20,
            &SessionOptions::default(),
        );
        assert_eq!(
            values(&default),
            [
                "--renderer=gles",
                "--socket",
                "lawn-0",
                "--ready-fd",
                "20",
                "--xwayland-ready-file",
                "/run/user/1000/lawn-xwayland.json"
            ]
            .map(OsString::from)
        );
    }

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
        let uid = supervisor::uid();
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
            command.get_envs().any(|(key, value)| {
                key == "WAYLAND_DISPLAY" && value == Some(OsStr::new(SOCKET))
            })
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
