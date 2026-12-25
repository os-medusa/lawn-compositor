// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{capture_settings::Values, screen_capture};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::Rect,
    i18n::tr,
    process::{INHERITED_FD, Process},
    signal::Signal,
    strings::trimmed,
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    io,
    os::fd::{AsFd, OwnedFd},
    rc::{Rc, Weak},
    time::Duration,
};

pub const FINISH_TIMEOUT: Duration = Duration::from_secs(30);
const DESTRUCTOR_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub output: String,
    /// Global logical coordinates; empty is the whole output.
    pub region: Rect,
    pub window: u64,
    pub cursor: bool,
    /// PipeWire node name; empty is no sound.
    pub microphone: String,
}
impl Default for Target {
    fn default() -> Self {
        Self {
            output: String::new(),
            region: Rect::default(),
            window: 0,
            cursor: true,
            microphone: String::new(),
        }
    }
}
impl Target {
    pub fn from_selection(target: &screen_capture::Target, settings: &Values) -> Self {
        Self {
            output: target.outputs.first().cloned().unwrap_or_default(),
            region: target.region,
            window: target.window.unwrap_or_default(),
            cursor: settings.record_pointer,
            microphone: settings.microphone.clone(),
        }
    }
}
/// The actual shell may supply one already-authorized capture connection.
/// Ownership is transferred; source -1 is represented by an error.
pub type Connect = Rc<dyn Fn() -> io::Result<OwnedFd>>;
type ProcessHook = Rc<dyn Fn(i64)>;

/// ScreenRecording owner. Only an explicit caller supplies the recorder and
/// optional capture connection. No default shell startup creates a recorder.
pub struct ScreenRecording {
    event_loop: Rc<EventLoop>,
    program: OsString,
    environment: Vec<(OsString, OsString)>,
    connect: Option<Connect>,
    process: RefCell<Option<Rc<Process>>>,
    pid: Cell<i64>,
    path: RefCell<String>,
    output: RefCell<Vec<u8>>,
    recording: Cell<bool>,
    kill_timer: Rc<Timer>,
    pub recording_changed: Signal<()>,
    pub finished: Signal<(bool, String)>,
    on_started: RefCell<Option<ProcessHook>>,
    on_stopped: RefCell<Option<ProcessHook>>,
    this: Weak<Self>,
}
impl ScreenRecording {
    pub fn new(
        event_loop: &Rc<EventLoop>,
        program: OsString,
        environment: Vec<(OsString, OsString)>,
        connect: Option<Connect>,
    ) -> Rc<Self> {
        let kill_timer = Timer::new(event_loop);
        kill_timer.set_single_shot(true);
        kill_timer.set_interval(FINISH_TIMEOUT);
        let this = Rc::new_cyclic(|this| Self {
            event_loop: event_loop.clone(),
            program,
            environment,
            connect,
            process: Default::default(),
            pid: Cell::new(0),
            path: Default::default(),
            output: Default::default(),
            recording: Cell::new(false),
            kill_timer,
            recording_changed: Default::default(),
            finished: Default::default(),
            on_started: Default::default(),
            on_stopped: Default::default(),
            this: this.clone(),
        });
        let weak = Rc::downgrade(&this);
        this.kill_timer.on_timeout(move |_| {
            if let Some(this) = weak.upgrade()
                && let Some(process) = this.process.borrow().as_ref()
            {
                process.kill();
            }
        });
        this
    }
    pub fn is_running(&self) -> bool {
        self.process.borrow().is_some()
    }
    pub fn path(&self) -> String {
        self.path.borrow().clone()
    }
    /// Handshake state; distinct from the source's public isRunning().
    pub fn has_started_recording(&self) -> bool {
        self.recording.get()
    }
    pub fn set_on_started(&self, callback: Option<ProcessHook>) {
        self.on_started.replace(callback);
    }
    pub fn set_on_stopped(&self, callback: Option<ProcessHook>) {
        self.on_stopped.replace(callback);
    }
    pub fn arguments(target: &Target, path: &str) -> Vec<String> {
        let mut args = Vec::new();
        if target.window != 0 {
            args.extend(["--window".into(), format!("cutefish-{}", target.window)]);
        } else {
            args.extend(["--output".into(), target.output.clone()]);
            if !target.region.is_empty() {
                args.extend([
                    "--region".into(),
                    format!(
                        "{},{},{},{}",
                        target.region.x(),
                        target.region.y(),
                        target.region.width(),
                        target.region.height()
                    ),
                ]);
            }
        }
        if target.cursor {
            args.push("--cursor".into());
        }
        if !target.microphone.is_empty() {
            args.extend(["--microphone".into(), target.microphone.clone()]);
        }
        args.push(path.into());
        args
    }
    fn failed_start(&self) {
        self.process.take();
        self.finished
            .emit((false, tr("The screen recorder could not be started.")));
    }
    /// As in the source, false means a previous process is still owned.
    /// A failed exec or failed adopted connection emits finished(false, ...)
    /// synchronously and returns true.
    pub fn start(&self, target: &Target, path: &str) -> bool {
        if self.is_running() {
            return false;
        }
        self.path.replace(path.into());
        self.output.borrow_mut().clear();
        let process = Process::new(&self.event_loop);
        self.process.replace(Some(process.clone()));
        let connection = if let Some(connect) = &self.connect {
            let Ok(connection) = connect() else {
                self.failed_start();
                return true;
            };
            let mut environment = self.environment.clone();
            if environment.is_empty() {
                environment.extend(std::env::vars_os());
            }
            environment.retain(|(key, _)| key != "WAYLAND_DISPLAY" && key != "WAYLAND_SOCKET");
            environment.push(("WAYLAND_SOCKET".into(), INHERITED_FD.to_string().into()));
            process.set_environment(environment);
            if process.set_inherited_fd(Some(connection.as_fd())).is_err() {
                self.failed_start();
                return true;
            }
            Some(connection)
        } else {
            if !self.environment.is_empty() {
                process.set_environment(self.environment.clone());
            }
            None
        };
        process.set_standard_input_open(true);
        process.set_oom_protection_dropped(true);
        let weak = self.this.clone();
        process.on_standard_output(move |process, bytes| {
            if let Some(this) = weak.upgrade()
                && this.owns(process)
            {
                this.on_output(bytes);
            }
        });
        let weak = self.this.clone();
        process.on_finished(move |process, code, crashed| {
            if let Some(this) = weak.upgrade()
                && this.owns(process)
            {
                this.on_finished(process, code, crashed);
            }
        });
        let started = process.start(&self.program, &Self::arguments(target, path));
        // Toolkit duplicates the inherited descriptor. Clear that copy as
        // well as the original; only the spawned recorder holds the peer.
        let _ = process.set_inherited_fd(None);
        drop(connection);
        if started.is_err() {
            self.failed_start();
            return true;
        }
        let pid = process.pid().map_or(0, i64::from);
        self.pid.set(pid);
        let callback = self.on_started.borrow().clone();
        if let Some(callback) = callback {
            callback(pid);
        }
        true
    }
    fn owns(&self, process: &Process) -> bool {
        self.process
            .borrow()
            .as_ref()
            .is_some_and(|owned| std::ptr::eq(owned.as_ref(), process))
    }
    pub fn stop(&self) {
        let Some(process) = self.process.borrow().clone() else {
            return;
        };
        if self.kill_timer.is_active() {
            return;
        }
        process.write_standard_input(b"stop\n");
        process.close_standard_input();
        let _ = self.kill_timer.start();
    }
    pub fn is_stopping(&self) -> bool {
        self.kill_timer.is_active()
    }
    fn on_output(&self, data: &[u8]) {
        self.output.borrow_mut().extend_from_slice(data);
        if !self.recording.get()
            && self
                .output
                .borrow()
                .windows(b"started".len())
                .any(|w| w == b"started")
        {
            self.recording.set(true);
            self.recording_changed.emit(());
        }
    }
    fn on_finished(&self, process: &Process, code: i32, crashed: bool) {
        self.kill_timer.stop();
        let pid = self.pid.replace(0);
        let callback = self.on_stopped.borrow().clone();
        if pid != 0
            && let Some(callback) = callback
        {
            callback(pid);
        }
        let ok = !crashed && code == 0;
        let stderr = process.standard_error();
        let decoded = String::from_utf8_lossy(&stderr);
        let mut error = trimmed(&decoded).to_owned();
        if error.is_empty() && !ok {
            error = tr(if crashed {
                "The screen recorder crashed."
            } else {
                "The screen recorder failed."
            });
        }
        if let Some((_, last)) = error.rsplit_once('\n') {
            error = last.into();
        }
        if let Some(process) = self.process.take() {
            // As source: release after the Process callback returns.
            self.event_loop.post(move |_| drop(process));
        }
        if self.recording.replace(false) {
            self.recording_changed.emit(());
        }
        self.finished.emit((ok, error));
    }
}
impl Drop for ScreenRecording {
    fn drop(&mut self) {
        self.kill_timer.stop();
        if let Some(process) = self.process.get_mut().take() {
            // Weak callback upgrades now fail. Wait for only our owned child.
            process.close_standard_input();
            let _ = process.wait_for_finished(DESTRUCTOR_TIMEOUT);
        }
    }
}
