// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by the BSD license in LICENSE.
// Port of XwaylandServer::{spawn,reap,stopProcess,deferFailure} on Linux.
// No socket discovery or host session startup occurs by constructing this owner.
use super::{launch::LaunchChannels, xwayland_server::Options};
use lawn_toolkit::base::{
    event_loop::EventLoop, paths, process::drop_oom_protection, timer::Timer,
};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    process::{Pid, PidfdFlags, Signal, kill_process, pidfd_open},
};
use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    io,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
        unix::{ffi::OsStrExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command},
    rc::Rc,
    time::Duration,
};
pub struct ServerProcess {
    ev: Rc<EventLoop>,
    child: RefCell<Option<Child>>,
    pidfd: RefCell<Option<OwnedFd>>,
    watch: Cell<Option<u64>>,
    failure: Rc<Timer>,
    error: RefCell<String>,
    shared_defer: bool,
    failed: Box<dyn Fn(String)>,
}
impl ServerProcess {
    pub fn new(ev: Rc<EventLoop>, failed: impl Fn(String) + 'static) -> Rc<Self> {
        Self::with_sink(ev, false, failed)
    }
    /// The enclosing XwaylandServer owns the single failure timer shared
    /// between the process, private Wayland connection and XWM.
    pub(super) fn with_sink(
        ev: Rc<EventLoop>,
        shared_defer: bool,
        failed: impl Fn(String) + 'static,
    ) -> Rc<Self> {
        let failure = Timer::new(&ev);
        failure.set_single_shot(true);
        let this = Rc::new(Self {
            ev,
            child: Default::default(),
            pidfd: Default::default(),
            watch: Default::default(),
            failure,
            error: Default::default(),
            shared_defer,
            failed: Box::new(failed),
        });
        let w = Rc::downgrade(&this);
        this.failure.on_timeout(move |_| {
            if let Some(s) = w.upgrade() {
                let error = std::mem::take(&mut *s.error.borrow_mut());
                (s.failed)(error)
            }
        });
        this
    }
    pub fn pid(&self) -> Option<u32> {
        self.child.borrow().as_ref().map(Child::id)
    }
    /// Caller owns all borrowed launch channels; child ends may be closed by
    /// the parent immediately after this returns. std's exec-status channel
    /// reports exec failure before a child is installed.
    pub fn spawn(
        self: &Rc<Self>,
        options: &Options,
        channels: &LaunchChannels,
        authority: &Path,
        display: &str,
        listen: &[BorrowedFd<'_>],
    ) -> io::Result<()> {
        let args = channels.arguments(authority, display, listen, options.software);
        let mut inherited = vec![
            channels.wayland_child.as_fd(),
            channels.wm_child.as_fd(),
            channels.display_write.as_fd(),
        ];
        inherited.extend_from_slice(listen);
        self.spawn_command(
            &options.executable,
            &args,
            &channels.environment(),
            &inherited,
        )
    }
    #[allow(unsafe_code)]
    fn spawn_command(
        self: &Rc<Self>,
        program: &Path,
        args: &[OsString],
        env: &[(OsString, OsString)],
        inherited: &[BorrowedFd<'_>],
    ) -> io::Result<()> {
        if self.child.borrow().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "XWayland child already running",
            ));
        }
        let resolved = if program.as_os_str().as_bytes().contains(&b'/') {
            PathBuf::from(program)
        } else {
            program
                .to_str()
                .and_then(paths::find_executable)
                .unwrap_or_default()
        };
        let mut cmd = Command::new(&resolved);
        cmd.args(args);
        cmd.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
        let keep: Vec<i32> = inherited.iter().map(AsRawFd::as_raw_fd).collect();
        // SAFETY: everything that allocates or looks up paths has already run
        // in the parent. The fork child only invokes async-signal-safe Linux
        // operations, reads its inherited descriptor numbers, and returns to
        // std's execve trampoline. No fd is altered in the parent.
        unsafe {
            let parent = libc::getpid();
            cmd.pre_exec(move || {
                // This X server belongs to this compositor generation, not
                // to the persistent session. A fatal worker exit must not
                // leave it holding its private sockets and authority.
                if libc::prctl(
                    libc::PR_SET_PDEATHSIG,
                    libc::SIGKILL,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                    0 as libc::c_ulong,
                ) != 0
                    || libc::getppid() != parent
                {
                    libc::_exit(127);
                }
                if libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) < 0
                {
                    libc::_exit(127);
                }
                let mut empty = std::mem::zeroed();
                libc::sigemptyset(&mut empty);
                libc::sigprocmask(libc::SIG_SETMASK, &empty, std::ptr::null_mut());
                for sig in [
                    libc::SIGINT,
                    libc::SIGTERM,
                    libc::SIGPIPE,
                    libc::SIGHUP,
                    libc::SIGCHLD,
                ] {
                    libc::signal(sig, libc::SIG_DFL);
                }
                for &fd in &keep {
                    libc::fcntl(fd, libc::F_SETFD, 0);
                }
                drop_oom_protection(c"/proc/self/oom_score_adj");
                Ok(())
            });
        }
        let child = match cmd.spawn() {
            Ok(v) => v,
            Err(e) => {
                let message = e.to_string();
                let text = message.split(" (os error ").next().unwrap_or(&message);
                self.defer_failure(format!("execve: {text}"));
                return Err(e);
            }
        };
        let pid = Pid::from_child(&child);
        *self.child.borrow_mut() = Some(child);
        if let Ok(fd) = pidfd_open(pid, PidfdFlags::empty()) {
            let weak = Rc::downgrade(self);
            let watch = self
                .ev
                .watch(fd.as_fd(), libc::EPOLLIN as u32, move |_, _| {
                    if let Some(s) = weak.upgrade() {
                        s.reap()
                    }
                })
                .ok();
            self.watch.set(watch);
            *self.pidfd.borrow_mut() = Some(fd);
        }
        Ok(())
    }
    fn defer_failure(&self, error: String) {
        if self.shared_defer {
            (self.failed)(error);
            return;
        }
        if self.failure.is_active() {
            return;
        }
        *self.error.borrow_mut() = error;
        let _ = self.failure.start_with(Duration::ZERO);
    }
    pub fn reap(&self) {
        let done = self
            .child
            .borrow_mut()
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))));
        if !done {
            return;
        }
        self.child.borrow_mut().take();
        if let Some(id) = self.watch.take() {
            self.ev.unwatch(id);
        }
        self.pidfd.borrow_mut().take();
        self.defer_failure("Xwayland exited".into());
    }
    pub fn stop_process(&self) {
        self.failure.stop();
        self.error.borrow_mut().clear();
        if let Some(id) = self.watch.take() {
            self.ev.unwatch(id);
        }
        let child = self.child.borrow_mut().take();
        if let Some(mut child) = child {
            let pid = Pid::from_child(&child);
            let _ = kill_process(pid, Signal::TERM);
            let gone = if let Some(fd) = self.pidfd.borrow().as_ref() {
                poll(
                    &mut [PollFd::new(fd, PollFlags::IN)],
                    Some(&Timespec {
                        tv_sec: 0,
                        tv_nsec: 100_000_000,
                    }),
                )
                .is_ok_and(|n| n > 0)
            } else {
                false
            };
            if !gone {
                let _ = kill_process(pid, Signal::KILL);
            }
            let _ = child.wait();
        }
        self.pidfd.borrow_mut().take();
    }
}
impl Drop for ServerProcess {
    fn drop(&mut self) {
        self.stop_process()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::OsString,
        io::{Read, Write},
        os::{fd::FromRawFd, unix::net::UnixStream},
        time::Instant,
    };
    const MODE: &str = "LAWN_PRIVATE_XWM_PROCESS_FIXTURE";
    #[allow(unsafe_code)]
    fn child(mode: &str) {
        let number = || {
            std::env::var("WAYLAND_SOCKET")
                .unwrap()
                .parse::<i32>()
                .unwrap()
        };
        // SAFETY: this isolated child is invoked by the test with the sole
        // inherited socketpair endpoint in WAYLAND_SOCKET.
        let mut socket = unsafe { UnixStream::from_raw_fd(number()) };
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        assert!(std::env::var_os("EXTRANEOUS_PARENT_SETTING").is_none());
        if mode == "wire" {
            let unwanted = std::env::var("FIXTURE_OTHER_FD").unwrap();
            let link = std::fs::read_link(format!("/proc/self/fd/{unwanted}")).ok();
            assert_ne!(
                link.as_ref().map(|p| p.as_os_str()),
                std::env::var_os("FIXTURE_OTHER_TARGET").as_deref()
            );
            let writer = std::env::var("FIXTURE_PIPE_WRITE")
                .unwrap()
                .parse::<i32>()
                .unwrap();
            // SAFETY: parent explicitly inherited this owned pipe endpoint.
            let mut f = unsafe { std::fs::File::from_raw_fd(writer) };
            f.write_all(b"wire").unwrap();
            socket.write_all(b"ready").unwrap();
        } else {
            // SAFETY: set only the disposable fixture child's handler, not a
            // compositor or any other process; bounded read also permits exit.
            unsafe {
                libc::signal(libc::SIGTERM, libc::SIG_IGN);
            }
            socket.write_all(b"ready").unwrap();
            let mut b = [0; 1];
            let _ = socket.read(&mut b);
        }
    }
    fn invoke(
        proc: &Rc<ServerProcess>,
        mode: &str,
        slot: &UnixStream,
        more: &[BorrowedFd<'_>],
        mut env: Vec<(OsString, OsString)>,
        test: &str,
    ) {
        env.push((MODE.into(), mode.into()));
        env.push(("WAYLAND_SOCKET".into(), slot.as_raw_fd().to_string().into()));
        let mut fds = vec![slot.as_fd()];
        fds.extend_from_slice(more);
        proc.spawn_command(
            &std::env::current_exe().unwrap(),
            &["--exact".into(), test.into(), "--nocapture".into()],
            &env,
            &fds,
        )
        .unwrap();
    }
    #[test]
    fn source_spawn_passes_only_selected_fds_then_pidfd_reaps_and_defers_one_failure() {
        if let Ok(mode) = std::env::var(MODE) {
            return child(&mode);
        }
        let ev = EventLoop::new().unwrap();
        let errors = Rc::new(RefCell::new(Vec::new()));
        let dest = errors.clone();
        let proc = ServerProcess::new(ev.clone(), move |e| dest.borrow_mut().push(e));
        let (mut parent, kid) = UnixStream::pair().unwrap();
        parent
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let (read, write) = rustix::pipe::pipe().unwrap();
        let (other, _) = UnixStream::pair().unwrap();
        let extra = rustix::io::dup(other.as_fd()).unwrap();
        let key = extra.as_raw_fd().to_string();
        let path = std::fs::read_link(format!("/proc/self/fd/{key}")).unwrap();
        invoke(
            &proc,
            "wire",
            &kid,
            &[write.as_fd()],
            vec![
                ("FIXTURE_OTHER_FD".into(), key.into()),
                ("FIXTURE_OTHER_TARGET".into(), path.into_os_string()),
                (
                    "FIXTURE_PIPE_WRITE".into(),
                    write.as_raw_fd().to_string().into(),
                ),
            ],
            "xwayland::server_process::tests::source_spawn_passes_only_selected_fds_then_pidfd_reaps_and_defers_one_failure",
        );
        drop((extra, kid, write));
        let mut b = [0; 5];
        parent.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"ready");
        let mut wire = vec![];
        std::fs::File::from(read).read_to_end(&mut wire).unwrap();
        assert_eq!(wire, b"wire");
        let end = Instant::now() + Duration::from_secs(5);
        while errors.borrow().is_empty() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < end);
        }
        proc.reap();
        ev.dispatch().unwrap();
        assert_eq!(*errors.borrow(), ["Xwayland exited"]);
        assert_eq!(proc.pid(), None);
    }
    #[test]
    fn source_stop_process_kills_only_owned_uncooperative_child_and_exec_failure_is_deferred() {
        if let Ok(mode) = std::env::var(MODE) {
            return child(&mode);
        }
        let ev = EventLoop::new().unwrap();
        let errors = Rc::new(RefCell::new(Vec::new()));
        let dest = errors.clone();
        let proc = ServerProcess::new(ev.clone(), move |e| dest.borrow_mut().push(e));
        let (mut parent, kid) = UnixStream::pair().unwrap();
        parent
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        invoke(
            &proc,
            "hang",
            &kid,
            &[],
            vec![],
            "xwayland::server_process::tests::source_stop_process_kills_only_owned_uncooperative_child_and_exec_failure_is_deferred",
        );
        drop(kid);
        let mut b = [0; 5];
        parent.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"ready");
        let now = Instant::now();
        proc.stop_process();
        assert!(now.elapsed() < Duration::from_secs(4));
        assert_eq!(proc.pid(), None);
        assert_eq!(parent.read(&mut b).unwrap(), 0);
        ev.dispatch().unwrap();
        assert!(errors.borrow().is_empty());
        let channels = LaunchChannels::new().unwrap();
        let mut opts = Options::default();
        opts.executable = "/this-private-fixture-does-not-exist".into();
        assert!(
            proc.spawn(&opts, &channels, Path::new("authority"), ":42", &[])
                .is_err()
        );
        proc.defer_failure("second source of same failure".into());
        assert!(errors.borrow().is_empty());
        let end = Instant::now() + Duration::from_secs(2);
        while errors.borrow().is_empty() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < end);
        }
        assert!(errors.borrow()[0].starts_with("execve:"));
        assert_eq!(errors.borrow().len(), 1);
    }
}
