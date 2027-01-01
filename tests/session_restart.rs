//! Real launcher/CLI lifecycle test. A small worker fixture implements only
//! the readiness/FD contract; it never acquires DRM, input or auth authority.
//! Native lock-screen and real Qt/DRM qualification are separate tests.
use lawn_compositor::core::session_supervision::{REPLACE_SOCKET, SESSION_SOCKET};
use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};
use std::{
    fs,
    io::Read,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

struct Fixture {
    directory: PathBuf,
    launcher: Child,
    supervisor: Option<std::os::fd::OwnedFd>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Ok(log) = fs::read_to_string(self.directory.join("runtime/launcher.log")) {
                eprintln!("isolated launcher log:\n{log}");
            }
        }
        if let Some(pidfd) = self.supervisor.as_ref() {
            let _ = pidfd_send_signal(pidfd, Signal::TERM);
        }
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            if self.launcher.try_wait().ok().flatten().is_some() {
                break;
            }
            if Instant::now() >= deadline {
                let _ = self.launcher.kill();
                let _ = self.launcher.wait();
                break;
            }
            thread::sleep(Duration::from_millis(30));
        }
        let _ = fs::remove_dir_all(&self.directory);
    }
}

#[derive(Debug)]
struct Generation {
    supervisor: Pid,
    worker: Pid,
    locked: bool,
    inode: u64,
}
fn generations(runtime: &Path) -> Vec<Generation> {
    fs::read_to_string(runtime.join("generations"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some(Generation {
                supervisor: Pid::from_raw(fields.next()?.parse().ok()?)?,
                worker: Pid::from_raw(fields.next()?.parse().ok()?)?,
                locked: fields.next()? == "locked",
                inode: fields.next()?.parse().ok()?,
            })
        })
        .collect()
}

fn wait_for<T>(mut condition: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(value) = condition() {
            return value;
        }
        assert!(Instant::now() < deadline, "session lifecycle deadline");
        thread::sleep(Duration::from_millis(30));
    }
}

#[test]
#[ignore = "requires non-root isolated Linux with filesystem UNIX sockets and dbus-run-session"]
fn real_launcher_replace_crash_and_logout_keep_one_session_owner() {
    assert!(!rustix::process::getuid().is_root(), "run as ordinary user");
    // Cargo's CARGO_BIN_EXE paths belong to this test's own package.
    // Require the exact built launcher from its separate workspace package;
    // never silently pick a PATH executable or stale sibling artifact.
    let launcher_source = PathBuf::from(
        std::env::var_os("LAWN_TEST_SESSION_BIN")
            .expect("set LAWN_TEST_SESSION_BIN to the exact built lawn-session executable"),
    );
    assert!(launcher_source.is_absolute());
    let metadata = fs::symlink_metadata(&launcher_source).unwrap();
    assert!(metadata.is_file() && metadata.mode() & 0o111 != 0);
    let mut magic = [0; 4];
    fs::File::open(&launcher_source)
        .unwrap()
        .read_exact(&mut magic)
        .unwrap();
    assert_eq!(&magic, b"\x7fELF");

    // Short, private path: sockaddr_un has a limited pathname capacity.
    let dir = PathBuf::from(format!("/tmp/lawn-restart-test-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let bin = dir.join("bin");
    let runtime = dir.join("runtime");
    fs::create_dir(&bin).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
    fs::copy(&launcher_source, bin.join("lawn-session")).unwrap();
    let worker = bin.join("compositor");
    fs::write(&worker, r#"#!/usr/bin/python3
import os, signal, socket, sys
def arg(flag): return sys.argv[sys.argv.index(flag) + 1]
fd = int(arg("--wayland-fd"))
ready = int(arg("--ready-fd"))
listener = socket.socket(fileno=fd)
assert listener.getsockopt(socket.SOL_SOCKET, socket.SO_ACCEPTCONN)
assert listener.getsockname() == os.path.join(os.environ["XDG_RUNTIME_DIR"], "lawn-0")
signal.signal(signal.SIGUSR1, lambda signum, frame: sys.exit(0))
with open(os.path.join(os.environ["XDG_RUNTIME_DIR"], "generations"), "a") as log:
    log.write(f"{os.getppid()} {os.getpid()} {'locked' if '--recovery' in sys.argv else 'active'} {os.fstat(fd).st_ino}\n")
os.write(ready, b"R")
os.close(ready)
while True: signal.pause()
"#).unwrap();
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700)).unwrap();
    let launcher = Command::new("/usr/bin/dbus-run-session")
        .arg("--")
        .arg(bin.join("lawn-session"))
        .env("XDG_RUNTIME_DIR", &runtime)
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("WAYLAND_SOCKET")
        .stdin(Stdio::null())
        .stderr(Stdio::from(
            fs::File::create(runtime.join("launcher.log")).unwrap(),
        ))
        .spawn()
        .unwrap();
    let mut fixture = Fixture {
        directory: dir,
        launcher,
        supervisor: None,
    };

    let first = wait_for(|| {
        assert!(
            fixture.launcher.try_wait().unwrap().is_none(),
            "launcher exited before first generation"
        );
        generations(&runtime).into_iter().next()
    });
    fixture.supervisor = Some(pidfd_open(first.supervisor, PidfdFlags::empty()).unwrap());
    assert!(!first.locked);
    let path = runtime.join(SESSION_SOCKET);
    let inode = fs::metadata(&path).unwrap().ino();

    // Invoke the installed CLI, not a test-only control implementation.
    // A request during initial startup may correctly receive "busy".
    wait_for(|| {
        let output = Command::new(env!("CARGO_BIN_EXE_compositor"))
            .arg("--replace")
            .env("WAYLAND_DISPLAY", SESSION_SOCKET)
            .env("XDG_RUNTIME_DIR", &runtime)
            .output()
            .unwrap();
        output.status.success().then_some(())
    });
    let second = wait_for(|| generations(&runtime).into_iter().nth(1));
    assert_eq!(second.supervisor, first.supervisor);
    assert_ne!(second.worker, first.worker);
    assert!(second.locked);
    assert_eq!(second.inode, first.inode);
    assert_eq!(fs::metadata(&path).unwrap().ino(), inode);

    // Wait for the actual ready+activation gate, not an arbitrary sleep.
    let ready = |worker: Pid| {
        wait_for(|| {
            fs::read_to_string(runtime.join("launcher.log"))
                .ok()
                .filter(|log| {
                    log.contains(&format!(
                        "compositor ready (pid={})",
                        worker.as_raw_nonzero()
                    ))
                })
        })
    };
    ready(second.worker);
    // A real fatal exit must replace the generation, not the DM session.
    let second_fd = pidfd_open(second.worker, PidfdFlags::empty()).unwrap();
    pidfd_send_signal(&second_fd, Signal::KILL).unwrap();
    let third = wait_for(|| generations(&runtime).into_iter().nth(2));
    assert_eq!(third.supervisor, first.supervisor);
    assert_ne!(third.worker, second.worker);
    assert!(third.locked);
    assert_eq!(third.inode, first.inode);
    assert_eq!(fs::metadata(&path).unwrap().ino(), inode);

    // Clean worker exit is logout, not another restart. Wait for activation
    // to finish before requesting exit (the fixture writes before ready).
    ready(third.worker);
    let third_fd = pidfd_open(third.worker, PidfdFlags::empty()).unwrap();
    pidfd_send_signal(&third_fd, Signal::USR1).unwrap();
    let status = wait_for(|| fixture.launcher.try_wait().unwrap());
    fixture.supervisor = None;
    assert!(status.success());
    assert_eq!(generations(&runtime).len(), 3);
    assert!(!path.exists());
    assert!(!path.with_extension("lock").exists());
    assert!(!runtime.join(REPLACE_SOCKET).exists());
}

#[test]
fn real_replace_cli_rejects_missing_runtime_and_other_desktop() {
    let binary = env!("CARGO_BIN_EXE_compositor");
    let absent = Command::new(binary)
        .arg("--replace")
        .env_remove("XDG_RUNTIME_DIR")
        .output()
        .unwrap();
    assert!(!absent.status.success());
    let foreign = Command::new(binary)
        .arg("--replace")
        .env("XDG_RUNTIME_DIR", "/not-a-lawn-session")
        .env("WAYLAND_DISPLAY", "wayland-99")
        .output()
        .unwrap();
    assert!(!foreign.status.success());
    assert!(String::from_utf8_lossy(&foreign.stderr).contains("supervised Lawn session"));
}
