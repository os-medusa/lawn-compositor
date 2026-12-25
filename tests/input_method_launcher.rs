// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::main_loop::MainLoop,
    wayland::{input_method_launcher::InputMethodLauncher, server::Server},
};
use std::{
    cell::Cell,
    ffi::OsString,
    fs,
    os::unix::net::UnixStream,
    path::PathBuf,
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
use wayland_client::Proxy;
use wayland_client::protocol::wl_display::WlDisplay;

struct TemporaryDirectory(PathBuf);
impl Drop for TemporaryDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
struct Harness {
    launcher: Rc<InputMethodLauncher<()>>,
    server: Rc<Server<()>>,
    main: MainLoop,
    directory: TemporaryDirectory,
}
impl Harness {
    fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let main = MainLoop::new().unwrap();
        let server = Server::new(()).unwrap();
        server.start_on(main.event_loop()).unwrap();
        let launcher = InputMethodLauncher::new(&server, None).unwrap();
        launcher.set_restart_delay(10);
        let directory = std::env::temp_dir().join(format!(
            "lawn-ime-launch-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        Self {
            launcher,
            server,
            main,
            directory: TemporaryDirectory(directory),
        }
    }
    fn command(&self, script: &str) -> Vec<String> {
        vec![
            "/bin/sh".into(),
            "-c".into(),
            script.into(),
            "lawn-ime-fixture".into(),
            self.directory.0.join("log").to_string_lossy().into_owned(),
        ]
    }
    fn lines(&self) -> Vec<String> {
        fs::read_to_string(self.directory.0.join("log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
    fn until(&self, mut ready: impl FnMut() -> bool, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        loop {
            self.main.event_loop().dispatch().unwrap();
            if ready() {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        self.launcher.set_command(vec![]);
    }
}
const TIMEOUT: Duration = Duration::from_secs(8);
const STAY: &str = r#"test "$WAYLAND_SOCKET" = 3 && test -S /proc/self/fd/3 || exit 9; echo ime >> "$1"; while :; do sleep 0.05; done"#;
#[test]
fn only_launched_native_connection_is_authorized() {
    let h = Harness::new();
    let changed = Rc::new(Cell::new(0));
    let _s = h.launcher.running_changed.connect({
        let c = changed.clone();
        move |_| c.set(c.get() + 1)
    });
    h.launcher.set_command(h.command(STAY));
    assert!(h.launcher.is_running());
    assert!(h.until(|| h.lines() == ["ime"], TIMEOUT));
    assert!(h.launcher.process_id() > 0);
    let id = h.server.clients().pop().unwrap();
    let handle = h.server.handle();
    let display_id = handle
        .backend_handle()
        .object_for_protocol_id(id, WlDisplay::interface(), 1)
        .unwrap();
    let native = handle.get_client(display_id).unwrap();
    assert!(h.launcher.is_input_method(&native));
    let (stream, _peer) = UnixStream::pair().unwrap();
    let untrusted = h.server.insert_client(stream).unwrap();
    assert!(!h.launcher.is_input_method(&untrusted));
    h.launcher.set_command(vec![]);
    assert!(!h.launcher.is_running());
    assert!(!h.launcher.is_input_method(&native));
    assert_eq!(h.launcher.process_id(), 0);
    assert_eq!(changed.get(), 2);
}
#[test]
fn retries_connection_loss_exactly_five_times() {
    let h = Harness::new();
    h.launcher.set_command(h.command(
        r#"test "$WAYLAND_SOCKET" = 3 && test -S /proc/self/fd/3 || exit 9; echo ime >> "$1""#,
    ));
    assert!(h.until(|| h.lines().len() == 6 && !h.launcher.is_running(), TIMEOUT));
    assert!(!h.until(|| false, Duration::from_millis(500)));
    assert_eq!(h.lines().len(), 6);
    assert!(!h.launcher.is_running());
    h.launcher.set_command(h.command(STAY));
    assert!(h.until(|| h.lines().len() == 7 && h.launcher.is_running(), TIMEOUT));
}
#[test]
fn restart_uses_current_environment() {
    let h = Harness::new();
    let mut environment: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(k, _)| k != "DISPLAY")
        .collect();
    h.launcher.set_environment(environment.clone());
    h.launcher
        .set_command(h.command(r#"echo "${DISPLAY:--}" >> "$1"; while :; do sleep 0.05; done"#));
    assert!(h.until(|| h.lines() == ["-"] && h.launcher.is_running(), TIMEOUT));
    environment.push(("DISPLAY".into(), ":7".into()));
    h.launcher.set_environment(environment);
    h.launcher.restart();
    assert!(!h.launcher.is_running());
    assert!(h.until(
        || h.lines() == ["-", ":7"] && h.launcher.is_running(),
        TIMEOUT
    ));
}
#[test]
fn missing_program_does_not_leave_client_or_signal() {
    let h = Harness::new();
    let changed = Rc::new(Cell::new(0));
    let _s = h.launcher.running_changed.connect({
        let c = changed.clone();
        move |_| c.set(c.get() + 1)
    });
    h.launcher.set_command(vec!["/no/such/input-method".into()]);
    assert!(!h.launcher.is_running());
    assert_eq!(h.launcher.process_id(), 0);
    assert_eq!(changed.get(), 0);
    h.until(|| h.server.tracked_client_count() == 0, TIMEOUT);
    assert_eq!(h.server.tracked_client_count(), 0);
}
#[test]
fn restart_waits_for_previous_process_exit() {
    let h = Harness::new();
    h.launcher.set_command(h.command(r#"trap 'sleep 0.15; echo exited >> "$1"; exit 0' TERM; echo started >> "$1"; while :; do sleep 0.05; done"#));
    assert!(h.until(|| h.lines() == ["started"], TIMEOUT));
    h.launcher.restart();
    assert!(!h.launcher.is_running());
    assert!(h.until(
        || h.lines() == ["started", "exited", "started"] && h.launcher.is_running(),
        TIMEOUT
    ));
}
