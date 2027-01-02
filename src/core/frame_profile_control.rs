// SPDX-License-Identifier: GPL-3.0-only
//! Explicit local developer control, independent of compositor event processing.
use super::{CAPACITY, Capture, CaptureState, RECORDER, Recorder, finish_trace, monotonic_ns};
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    fd::OwnedFd,
    fs::{self, AtFlags, Mode, OFlags, RenameFlags},
    net::sockopt::socket_peercred,
    pipe::{PipeFlags, pipe_with},
    process::getuid,
};
use std::{
    env,
    fs::File,
    io::{self, BufWriter, Read, Write},
    os::fd::AsRawFd,
    os::unix::{
        ffi::OsStrExt,
        fs::{FileTypeExt, MetadataExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

const REQUEST_LIMIT: usize = 64;
const REQUEST_TIME: Duration = Duration::from_millis(250);
const MAX_CAPTURES: u64 = 64;
const SOCKET: &str = "control.sock";

struct Endpoint {
    listener: UnixListener,
    directory: OwnedFd,
    identity: (u64, u64),
}

impl Endpoint {
    fn open(runtime: &Path, name: &str) -> io::Result<Self> {
        if !runtime.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid runtime directory",
            ));
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let root = fs::open(runtime, flags, Mode::empty())?;
        let stat = fs::fstat(&root)?;
        if stat.st_uid != getuid().as_raw() || stat.st_mode & 0o777 != 0o700 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "profiling requires a private runtime directory",
            ));
        }
        // Never unlink a previous instance's socket or reuse its trace directory.
        fs::mkdirat(&root, name, Mode::RWXU)?;
        let directory = fs::openat(&root, name, flags, Mode::empty())?;
        let stat = fs::fstat(&directory)?;
        if stat.st_uid != getuid().as_raw() || stat.st_mode & 0o777 != 0o700 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "profile directory is not private",
            ));
        }
        let path = runtime.join(name).join(SOCKET);
        // Linux sockaddr_un needs room for the trailing NUL on client connect.
        if path.as_os_str().as_bytes().len() >= 108 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "profile socket path too long",
            ));
        }
        // Anchor bind to the exact opened directory instead of following a
        // mutable path. The private directory excludes other UIDs: no
        // path-following chmod on the socket is needed.
        let anchored = format!("/proc/self/fd/{}/{}", directory.as_raw_fd(), SOCKET);
        let listener = UnixListener::bind(&anchored)?;
        let bound = std::fs::symlink_metadata(&anchored)?;
        let endpoint = Self {
            listener,
            directory,
            identity: (bound.dev(), bound.ino()),
        };
        let visible = std::fs::symlink_metadata(&path)?;
        if !visible.file_type().is_socket() || (visible.dev(), visible.ino()) != endpoint.identity {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "profile socket path changed",
            ));
        }
        endpoint.listener.set_nonblocking(true)?;
        Ok(endpoint)
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        if fs::statat(&self.directory, SOCKET, AtFlags::SYMLINK_NOFOLLOW)
            .is_ok_and(|stat| (stat.st_dev as u64, stat.st_ino as u64) == self.identity)
        {
            let _ = fs::unlinkat(&self.directory, SOCKET, AtFlags::empty());
        }
        // Keep the directory and completed user-owned traces for inspection.
    }
}

fn filename(id: u64) -> String {
    format!("capture-{id}.json")
}
fn temporary(id: u64) -> String {
    format!(".capture-{id}.partial")
}

struct LiveCapture {
    id: u64,
    file: File,
    deadline: i64,
}

impl LiveCapture {
    fn begin(
        directory: &OwnedFd,
        id: u64,
        duration: Duration,
        state: &CaptureState,
    ) -> io::Result<Self> {
        let file = fs::openat(
            directory,
            temporary(id),
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::RUSR | Mode::WUSR,
        )?;
        let recorder = Recorder::new(id, monotonic_ns(), duration, CAPACITY);
        let deadline = recorder.deadline;
        state.start(recorder);
        Ok(Self {
            id,
            file: file.into(),
            deadline,
        })
    }

    fn finish(self, directory: &OwnedFd, state: &CaptureState, reason: &str) -> io::Result<()> {
        finish_trace(state, BufWriter::new(self.file), reason)?;
        // The advertised path appears only after complete serialization.
        // Never replace a pre-existing entry, even one from this same UID.
        fs::renameat_with(
            directory,
            temporary(self.id),
            directory,
            filename(self.id),
            RenameFlags::NOREPLACE,
        )?;
        Ok(())
    }
}

#[derive(Debug, PartialEq)]
enum Request {
    Start(u64),
    Stop(u64),
    Status,
}

fn parse(request: &[u8]) -> Option<Request> {
    let s = std::str::from_utf8(request).ok()?.strip_suffix('\n')?;
    if s == "1 STATUS" {
        return Some(Request::Status);
    }
    let (verb, raw) = s.rsplit_once(' ')?;
    if raw.is_empty() || raw.starts_with('0') || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = raw.parse::<u64>().ok()?;
    match verb {
        "1 START" if (1..=120).contains(&n) => Some(Request::Start(n)),
        "1 STOP" if (1..=MAX_CAPTURES).contains(&n) => Some(Request::Stop(n)),
        _ => None,
    }
}

fn read_request(stream: &mut UnixStream) -> Option<Request> {
    let deadline = Instant::now() + REQUEST_TIME;
    let mut bytes = [0; REQUEST_LIMIT];
    let mut pos = 0;
    while pos < bytes.len() {
        // A peer sending one byte at a time cannot extend the total deadline.
        let remaining = deadline.checked_duration_since(Instant::now())?;
        if remaining.is_zero() {
            return None;
        }
        stream.set_read_timeout(Some(remaining)).ok()?;
        let n = stream.read(&mut bytes[pos..]).ok()?;
        if n == 0 {
            return None;
        }
        pos += n;
        if bytes[..pos].contains(&b'\n') {
            return parse(&bytes[..pos]);
        }
    }
    None
}

struct Controller<'a> {
    directory: &'a OwnedFd,
    state: &'a CaptureState,
    active: Option<LiveCapture>,
    next: u64,
    completed: Option<u64>,
}

impl Controller<'_> {
    fn complete(&mut self, reason: &str) -> io::Result<Option<u64>> {
        let Some(capture) = self.active.take() else {
            return Ok(None);
        };
        let id = capture.id;
        if let Err(error) = capture.finish(self.directory, self.state, reason) {
            eprintln!("compositor: cannot finish frame profile generation {id}: {error}");
            return Err(error);
        }
        self.completed = Some(id);
        Ok(Some(id))
    }

    fn expire(&mut self) {
        if self
            .active
            .as_ref()
            .is_some_and(|c| c.deadline <= monotonic_ns())
        {
            let _ = self.complete("duration");
        }
    }

    fn respond(&mut self, request: Request) -> String {
        self.expire();
        match request {
            Request::Status => {
                if let Some(capture) = &self.active {
                    format!("OK active {}", filename(capture.id))
                } else if let Some(id) = self.completed {
                    format!("OK idle {}", filename(id))
                } else {
                    "OK idle".into()
                }
            }
            Request::Start(_) if self.active.is_some() => "ERR busy".into(),
            Request::Start(_) if self.next > MAX_CAPTURES => "ERR limit".into(),
            Request::Start(seconds) => {
                let id = self.next;
                self.next += 1;
                match LiveCapture::begin(
                    self.directory,
                    id,
                    Duration::from_secs(seconds),
                    self.state,
                ) {
                    Ok(capture) => {
                        self.active = Some(capture);
                        format!("OK started {}", filename(id))
                    }
                    Err(_) => "ERR io".into(),
                }
            }
            Request::Stop(id) if self.active.as_ref().is_some_and(|c| c.id == id) => {
                match self.complete("stop") {
                    Ok(Some(id)) => format!("OK stopped {}", filename(id)),
                    _ => "ERR io".into(),
                }
            }
            Request::Stop(_) => "ERR stale".into(),
        }
    }

    fn run(&mut self, listener: &UnixListener, stop: OwnedFd) -> io::Result<()> {
        loop {
            self.expire();
            let remaining = self
                .active
                .as_ref()
                .map(|c| (c.deadline - monotonic_ns()).max(0));
            let timeout = remaining.map(|ns| Timespec {
                tv_sec: ns / 1_000_000_000,
                tv_nsec: ns % 1_000_000_000,
            });
            let mut fds = [
                PollFd::new(&stop, PollFlags::IN),
                PollFd::new(listener, PollFlags::IN),
            ];
            match poll(&mut fds, timeout.as_ref()) {
                Ok(_) => (),
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
            if !fds[0].revents().is_empty() {
                return Ok(());
            }
            if !fds[1].revents().intersects(PollFlags::IN) {
                if !fds[1].revents().is_empty() {
                    return Err(io::Error::other("profile listener unavailable"));
                }
                continue;
            }
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // Never process request bytes from another UID.
                    let authorized =
                        socket_peercred(&stream).is_ok_and(|cred| cred.uid == getuid());
                    let reply = if authorized {
                        read_request(&mut stream)
                            .map_or_else(|| "ERR invalid".into(), |r| self.respond(r))
                    } else {
                        "ERR forbidden".into()
                    };
                    if stream.set_write_timeout(Some(REQUEST_TIME)).is_ok() {
                        let _ = writeln!(stream, "{reply}");
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
                Err(e) => return Err(e),
            }
        }
    }
}

fn start(endpoint: Endpoint, state: &'static CaptureState) -> io::Result<Capture> {
    let (stop_rx, stop_tx) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)?;
    let (finished, done) = mpsc::channel();
    thread::Builder::new()
        .name("lawn-profile-control".into())
        .spawn(move || {
            let mut controller = Controller {
                directory: &endpoint.directory,
                state,
                active: None,
                next: 1,
                completed: None,
            };
            if let Err(error) = controller.run(&endpoint.listener, stop_rx) {
                eprintln!("compositor: frame profile control ended: {error}");
            }
            let _ = controller.complete("shutdown");
            drop(controller);
            drop(endpoint);
            let _ = finished.send(());
        })?;
    // Closing the pipe wakes an idle poll without polling the clock or blocking.
    Ok(Capture {
        stop: Some(Box::new(move || drop(stop_tx))),
        done,
    })
}

pub(super) fn listen() -> io::Result<Capture> {
    let runtime = env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "missing private runtime directory")
        })?;
    let endpoint = Endpoint::open(&runtime, &format!("lawn-profile-{}", std::process::id()))?;
    start(endpoint, &RECORDER)
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::{Span, generation, instant_for, span_for, transaction_at_for};
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn call(path: &Path, request: &str) -> String {
        let mut stream = UnixStream::connect(path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        reply
    }

    #[test]
    fn controller_generations_and_atomic_export_without_transport() {
        let dir = tempfile::tempdir().unwrap();
        let fd = fs::open(
            dir.path(),
            OFlags::RDONLY | OFlags::DIRECTORY,
            Mode::empty(),
        )
        .unwrap();
        let state = CaptureState::new();
        let mut c = Controller {
            directory: &fd,
            state: &state,
            active: None,
            next: 1,
            completed: None,
        };
        assert_eq!(c.respond(Request::Status), "OK idle");
        assert_eq!(c.respond(Request::Start(10)), "OK started capture-1.json");
        assert_eq!(c.respond(Request::Start(1)), "ERR busy");
        assert_eq!(c.respond(Request::Stop(2)), "ERR stale");
        assert!(!dir.path().join(filename(1)).exists());
        assert_eq!(c.respond(Request::Stop(1)), "OK stopped capture-1.json");
        let first = std::fs::read_to_string(dir.path().join(filename(1))).unwrap();
        assert!(first.contains("\"reason\":\"stop\"") && first.contains("\"generation\":\"1\""));
        assert!(!dir.path().join(temporary(1)).exists());
        assert_eq!(c.respond(Request::Start(1)), "OK started capture-2.json");
        assert_eq!(state.generation(), 2);
        assert_eq!(c.respond(Request::Stop(1)), "ERR stale");
        // Force time expiry deterministically, leaving the actual recorder bounds intact.
        c.active.as_mut().unwrap().deadline = monotonic_ns();
        assert_eq!(c.respond(Request::Status), "OK idle capture-2.json");
        assert_eq!(state.generation(), 0);
        assert!(
            std::fs::read_to_string(dir.path().join(filename(2)))
                .unwrap()
                .contains("\"reason\":\"duration\"")
        );
        assert_eq!(c.respond(Request::Start(10)), "OK started capture-3.json");
        std::fs::write(dir.path().join(filename(3)), "existing").unwrap();
        assert_eq!(c.respond(Request::Stop(3)), "ERR io");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(filename(3))).unwrap(),
            "existing"
        );
        assert_eq!(state.generation(), 0);
        assert_eq!(c.respond(Request::Status), "OK idle capture-2.json");
        c.next = MAX_CAPTURES + 1;
        assert_eq!(c.respond(Request::Start(10)), "ERR limit");
    }

    // Requires real AF_UNIX: run separately when the local sandbox permits it.
    #[test]
    #[ignore = "requires local Unix sockets"]
    fn live_transport_restarts_and_retires_exact_capture() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let profile = dir.path().join("profile");
        let socket = profile.join(SOCKET);
        let endpoint = Endpoint::open(dir.path(), "profile").unwrap();
        assert!(Endpoint::open(dir.path(), "profile").is_err());
        let alias = dir.path().join("alias");
        symlink(dir.path(), &alias).unwrap();
        assert!(Endpoint::open(&alias, "unsafe").is_err());
        let public = dir.path().join("public");
        std::fs::create_dir(&public).unwrap();
        std::fs::set_permissions(&public, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(Endpoint::open(&public, "unsafe").is_err());
        let capture = start(endpoint, &RECORDER).unwrap();
        assert_eq!(call(&socket, "1 STATUS\n"), "OK idle\n");
        assert_eq!(generation(), 0);
        assert_eq!(call(&socket, "1 START 10\n"), "OK started capture-1.json\n");
        let first = generation();
        assert_eq!(first, 1);
        assert!(!profile.join(filename(first)).exists());
        assert_eq!(call(&socket, "1 START 1\n"), "ERR busy\n");
        assert_eq!(call(&socket, "1 STOP 2\n"), "ERR stale\n");
        instant_for(first, "first", 7, 1);
        let old_span: Span = span_for(first, "old-span", 7, 1);
        assert_eq!(call(&socket, "1 STOP 1\n"), "OK stopped capture-1.json\n");
        let first_file = profile.join(filename(1));
        let text = std::fs::read_to_string(&first_file).unwrap();
        assert!(text.contains("\"first\"") && text.contains("\"reason\":\"stop\""));
        assert_eq!(
            std::fs::metadata(first_file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(call(&socket, "1 START 1\n"), "OK started capture-2.json\n");
        let second = generation();
        assert_eq!(second, 2);
        drop(old_span);
        instant_for(first, "late-first", 7, 1);
        transaction_at_for(first, "late-kms", 7, 1, 1, monotonic_ns());
        instant_for(second, "second", 7, 2);
        assert_eq!(call(&socket, "1 STOP 1\n"), "ERR stale\n");
        // A partial request cannot indefinitely stop timeout/export processing.
        let mut silent = UnixStream::connect(&socket).unwrap();
        silent.write_all(b"1 STA").unwrap();
        let deadline = Instant::now() + Duration::from_secs(4);
        while generation() != 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        drop(silent);
        assert_eq!(call(&socket, "1 STATUS\n"), "OK idle capture-2.json\n");
        let text = std::fs::read_to_string(profile.join(filename(2))).unwrap();
        assert!(text.contains("\"second\"") && text.contains("\"reason\":\"duration\""));
        assert!(
            !text.contains("old-span")
                && !text.contains("late-first")
                && !text.contains("late-kms")
        );
        assert!(text.contains("\"generation\":\"2\""));
        // Completion is no-replace even if an unrelated user-owned entry appears.
        assert_eq!(call(&socket, "1 START 10\n"), "OK started capture-3.json\n");
        std::fs::write(profile.join(filename(3)), "existing").unwrap();
        assert_eq!(call(&socket, "1 STOP 3\n"), "ERR io\n");
        assert_eq!(
            std::fs::read_to_string(profile.join(filename(3))).unwrap(),
            "existing"
        );
        assert_eq!(generation(), 0);
        assert_eq!(call(&socket, "1 START 10\n"), "OK started capture-4.json\n");
        drop(capture);
        assert_eq!(generation(), 0);
        assert!(!socket.exists());
        assert!(
            std::fs::read_to_string(profile.join(filename(4)))
                .unwrap()
                .contains("\"reason\":\"shutdown\"")
        );
    }

    #[test]
    fn protocol_rejects_unbounded_or_ambiguous_requests() {
        assert_eq!(parse(b"1 START 1\n"), Some(Request::Start(1)));
        assert_eq!(parse(b"1 START 120\n"), Some(Request::Start(120)));
        assert_eq!(parse(b"1 STOP 12\n"), Some(Request::Stop(12)));
        assert_eq!(parse(b"1 STATUS\n"), Some(Request::Status));
        for invalid in [
            &b"1 START 0\n"[..],
            b"1 START 121\n",
            b"1 START 01\n",
            b"1 START +1\n",
            b"START 1\n",
            b"1 STOP\n",
            b"1 STOP 0\n",
            b"1 STOP 999\n",
            b"1 START /tmp/result\n",
            b"1 STATUS\n1 START 1\n",
            b"1 START 1",
            b"1 STATUS\0\n",
            b"2 STATUS\n",
        ] {
            assert_eq!(parse(invalid), None);
        }
    }
}
