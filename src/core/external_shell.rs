// SPDX-License-Identifier: BSD-3-Clause
//! Optional external Lawn shell clients. Ordinary native layer-shell clients
//! are not made privileged by executable path, a namespace or a PID label.
//! Supervise only children we actually started; never scan/kill other clients.
use crate::core::logging::{LogLevel, cf_wayland};
use lawn_toolkit::base::{event_loop::EventLoop, process::Process, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

const MAX_FAILURES: u32 = 4;
const STABLE_UPTIME: Duration = Duration::from_secs(60);
const STOP_WAIT: Duration = Duration::from_millis(500);
const COMPONENTS: [(&str, &str); 2] = [("lawn-dock", "--dock"), ("lawn-panel", "--panel")];

fn warn(message: &str) {
    cf_wayland().log(LogLevel::Warning, |log| {
        log.append(message);
    });
}

fn installed(bindir: &Path, name: &str) -> Option<PathBuf> {
    if !bindir.is_absolute() {
        return None;
    }
    let path = bindir.join(name);
    if !std::fs::metadata(&path).is_ok_and(|m| m.is_file())
        || rustix::fs::access(&path, rustix::fs::Access::EXEC_OK).is_err()
    {
        return None;
    }
    path.canonicalize().ok()
}

fn retry_delay(attempt: u32) -> Option<Duration> {
    (1..=MAX_FAILURES)
        .contains(&attempt)
        .then(|| Duration::from_secs(1 << (attempt - 1)))
}

struct Component {
    name: &'static str,
    executable: PathBuf,
    argument: &'static str,
    process: Rc<Process>,
    timer: Rc<Timer>,
    started_at: Cell<Option<Instant>>,
    failures: Cell<u32>,
    stopped: Cell<bool>,
}
impl Component {
    fn new(
        ev: &Rc<EventLoop>,
        name: &'static str,
        executable: PathBuf,
        argument: &'static str,
        environment: Vec<(OsString, OsString)>,
    ) -> Rc<Self> {
        let process = Process::new(ev);
        process.set_output_forwarded(true);
        process.set_oom_protection_dropped(true);
        process.set_environment(environment);
        let this = Rc::new(Self {
            name,
            executable,
            argument,
            process,
            timer: Timer::new(ev),
            started_at: None.into(),
            failures: 0.into(),
            stopped: false.into(),
        });
        this.timer.set_single_shot(true);
        let weak = Rc::downgrade(&this);
        this.timer.on_timeout(move |_| {
            if let Some(this) = weak.upgrade() {
                this.start();
            }
        });
        let weak = Rc::downgrade(&this);
        this.process.on_finished(move |_, code, signal| {
            if let Some(this) = weak.upgrade() {
                this.ended(code, signal);
            }
        });
        this
    }
    fn start(&self) {
        if self.stopped.get() || self.process.is_running() || self.timer.is_active() {
            return;
        }
        self.started_at.set(Some(Instant::now()));
        if let Err(error) = self.process.start(&self.executable, &[self.argument]) {
            warn(&format!("Cannot start {}: {error}", self.name));
            self.ended(-1, false);
        }
    }
    fn ended(&self, code: i32, signal: bool) {
        let uptime = self.started_at.take();
        if self.stopped.get() {
            return;
        }
        if uptime.is_some_and(|since| since.elapsed() >= STABLE_UPTIME) {
            self.failures.set(0);
        }
        let attempts = self.failures.get().saturating_add(1);
        self.failures.set(attempts);
        if let Some(delay) = retry_delay(attempts) {
            warn(&format!(
                "{} exited ({code}, signaled={signal}); restarting in {}s",
                self.name,
                delay.as_secs()
            ));
            if let Err(error) = self.timer.start_with(delay) {
                warn(&format!("Cannot schedule {} restart: {error}", self.name));
            }
        } else {
            warn(&format!(
                "{} unavailable after repeated startup failures",
                self.name
            ));
        }
    }
    fn begin_stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.timer.stop();
        self.process.on_finished(|_, _, _| {});
        if self.process.is_running() {
            self.process.terminate();
        }
    }
    fn finish_stop(&self) {
        if !self.process.wait_for_finished(STOP_WAIT).unwrap_or(false) {
            let _ = self.process.kill();
            let _ = self.process.wait_for_finished(STOP_WAIT);
        }
    }
}

/// No compulsory executable or failure on an absent optional package.
/// Startup is posted after the named listener is available so the source
/// compositor readiness byte does not depend on optional GPUI clients.
#[derive(Default)]
pub struct ExternalShell {
    components: RefCell<Vec<Rc<Component>>>,
    planned: Cell<bool>,
    stopped: Cell<bool>,
}
impl ExternalShell {
    pub fn plan_start(
        self: &Rc<Self>,
        ev: &Rc<EventLoop>,
        bindir: &Path,
        environment: Vec<(OsString, OsString)>,
    ) {
        if self.stopped.get() || self.planned.replace(true) {
            return;
        }
        for (name, argument) in COMPONENTS {
            if let Some(executable) = installed(bindir, name) {
                self.components.borrow_mut().push(Component::new(
                    ev,
                    name,
                    executable,
                    argument,
                    environment.clone(),
                ));
            }
        }
        let weak: Weak<Self> = Rc::downgrade(self);
        ev.post(move |_| {
            if let Some(this) = weak.upgrade().filter(|this| !this.stopped.get()) {
                for component in this.components.borrow().iter() {
                    component.start();
                }
            }
        });
    }
    pub fn stop(&self) {
        if self.stopped.replace(true) {
            return;
        }
        let components = self.components.take();
        // Revoke restarts and signal every direct child before bounded waits.
        for component in &components {
            component.begin_stop();
        }
        for component in &components {
            component.finish_stop();
        }
    }
}
impl Drop for ExternalShell {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt, thread};
    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn optional_components_use_only_installed_executable_and_bounded_retry() {
        let root = Temp(std::env::temp_dir().join(format!(
            "lawn-shell-discovery-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        fs::create_dir(&root.0).unwrap();
        assert!(installed(&root.0, "lawn-dock").is_none());
        fs::write(root.0.join("lawn-panel"), b"not executable").unwrap();
        fs::set_permissions(root.0.join("lawn-panel"), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(installed(&root.0, "lawn-panel").is_none());
        assert!(installed(Path::new("."), "lawn-panel").is_none());
        assert_eq!(retry_delay(1), Some(Duration::from_secs(1)));
        assert_eq!(retry_delay(MAX_FAILURES), Some(Duration::from_secs(8)));
        assert_eq!(retry_delay(MAX_FAILURES + 1), None);
    }
    #[test]
    fn owned_child_gets_exact_environment_and_argument_then_stops_without_restart() {
        let root = Temp(std::env::temp_dir().join(format!(
            "lawn-shell-process-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        fs::create_dir(&root.0).unwrap();
        let child = root.0.join("lawn-dock");
        let observed = root.0.join("observed");
        fs::write(&child, b"#!/bin/sh\nprintf '%s|%s|%s|%s' \"$1\" \"$WAYLAND_DISPLAY\" \"${DISPLAY-unset}\" \"${WAYLAND_SOCKET-unset}\" > \"$OBSERVED\"\nexec /bin/sleep 60\n").unwrap();
        fs::set_permissions(&child, fs::Permissions::from_mode(0o700)).unwrap();
        let ev = EventLoop::new().unwrap();
        let shell = Rc::new(ExternalShell::default());
        shell.plan_start(
            &ev,
            &root.0,
            vec![
                ("WAYLAND_DISPLAY".into(), "private-lawn".into()),
                ("OBSERVED".into(), observed.clone().into_os_string()),
            ],
        );
        // Optional start is truly deferred.
        assert!(!observed.exists());
        let deadline = Instant::now() + Duration::from_secs(4);
        while !observed.is_file() || fs::read(&observed).unwrap_or_default().is_empty() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            fs::read_to_string(&observed).unwrap(),
            "--dock|private-lawn|unset|unset"
        );
        let component = shell.components.borrow().first().unwrap().clone();
        assert!(component.process.is_running());
        shell.stop();
        assert!(!component.process.is_running());
        assert!(!component.timer.is_active());
        shell.plan_start(&ev, &root.0, vec![]);
        ev.dispatch().unwrap();
        assert!(!component.process.is_running());
    }

    #[test]
    fn unexpected_exit_restarts_once_and_shutdown_cancels_deferred_start() {
        let root = Temp(std::env::temp_dir().join(format!(
            "lawn-shell-restart-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        fs::create_dir(&root.0).unwrap();
        let child = root.0.join("lawn-panel");
        let marker = root.0.join("marker");
        fs::write(
            &child,
            br#"#!/bin/sh
if [ ! -e "$MARKER" ]; then
    printf first > "$MARKER"
    exit 9
fi
printf second > "$MARKER"
exec /bin/sleep 60
"#,
        )
        .unwrap();
        fs::set_permissions(&child, fs::Permissions::from_mode(0o700)).unwrap();
        let ev = EventLoop::new().unwrap();
        let env = vec![
            ("WAYLAND_DISPLAY".into(), "test-lawn".into()),
            ("MARKER".into(), marker.clone().into_os_string()),
        ];
        let cancelled = Rc::new(ExternalShell::default());
        cancelled.plan_start(&ev, &root.0, env.clone());
        cancelled.stop();
        ev.dispatch().unwrap();
        assert!(
            !marker.exists(),
            "a cancelled start must never create a child"
        );
        let shell = Rc::new(ExternalShell::default());
        shell.plan_start(&ev, &root.0, env);
        let deadline = Instant::now() + Duration::from_secs(4);
        while fs::read_to_string(&marker).unwrap_or_default() != "second" {
            ev.dispatch().unwrap();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        let component = shell.components.borrow().first().unwrap().clone();
        assert_eq!(component.failures.get(), 1);
        assert!(component.process.is_running());
        shell.stop();
        assert!(!component.process.is_running());
        assert!(!component.timer.is_active());
    }
}
