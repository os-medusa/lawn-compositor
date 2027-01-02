//! Display-manager entry point for the native Lawn desktop. Never falls back
//! to headless or acquires privilege. A ready-fd handshake precedes publishing
//! the Wayland activation environment to the session's own D-Bus.
use lawn_session::{
    XWAYLAND_READY_FILE,
    activation::{activation_command, configure_child, session_environment, xwayland_endpoint},
    launcher_options::{
        LauncherAction, SessionOptions, compositor_command, launcher_reexec, parse_launcher_args,
    },
    session_supervision::{REPLACE_SOCKET, ReplaceListener, SESSION_SOCKET, validate_runtime_dir},
    startup_fd::ready_pipe,
};
use std::collections::VecDeque;
#[cfg(test)]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::{
    fs::FileTypeExt,
    process::{CommandExt, ExitStatusExt},
};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus};
use std::time::{Duration, Instant};

const SOCKET: &str = SESSION_SOCKET;
const RESTART_LIMIT: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(60);
const RESTART_DELAY: Duration = Duration::from_millis(500);
const READY_TIMEOUT: Duration = Duration::from_secs(30);
const ACTIVATION_TIMEOUT: Duration = Duration::from_secs(5);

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
        let (read, write) = ready_pipe()?;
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
                "Usage: lawn-session [--renderer=gles|vulkan] [--drm-device=/dev/dri/cardN] [--vrr-output=<persistent-display-key>]..."
            );
            println!(
                "Fixed refresh is the default; --vrr-output is repeatable and experimental for selected physical monitors."
            );
            println!("EGL/GLES is the default. Vulkan is experimental and opt-in.");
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
        let (first_read, first_write) = ready_pipe().unwrap();
        let (second_read, second_write) = ready_pipe().unwrap();
        let (_unused_read, unused_write) = ready_pipe().unwrap();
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

    fn values(command: &Command) -> Vec<OsString> {
        command.get_args().map(OsStr::to_owned).collect()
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
