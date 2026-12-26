// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// ScreenCapture::startRecording and constructor callback wiring.
use super::{
    capture_notifier::CaptureNotifier,
    capture_settings::Values,
    screen_capture,
    screen_recording::{ScreenRecording, Target},
};
use crate::shell::common::task_manager::TaskManager;
use lawn_toolkit::base::{
    event_loop::EventLoop,
    i18n::{format, tr},
    locale::DateTime,
    signal::{Signal, Subscription},
    thread_pool::{Job, ThreadPool},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub trait RecordingTasks {
    fn claim_process(&self, pid: i64, desktop_id: &str);
    fn release_process(&self, pid: i64);
}
impl RecordingTasks for TaskManager {
    fn claim_process(&self, pid: i64, desktop_id: &str) {
        TaskManager::claim_process(self, pid, desktop_id);
    }
    fn release_process(&self, pid: i64) {
        TaskManager::release_process(self, pid);
    }
}

/// The original ScreenCapture saving names, shared on the file worker.
#[derive(Default)]
pub struct SavingNames {
    taken: Mutex<BTreeSet<PathBuf>>,
}
impl SavingNames {
    pub fn unique_name(&self, folder: &Path, stem: &str, suffix: &str) -> PathBuf {
        let mut names = self.taken.lock().unwrap_or_else(|e| e.into_inner());
        let mut path = folder.join(format!("{stem}.{suffix}"));
        let mut n = 2u64;
        while path.exists() || names.contains(&path) {
            path = folder.join(format!("{stem} ({n}).{suffix}"));
            n += 1;
        }
        names.insert(path.clone());
        path
    }
    pub fn release(&self, path: &Path) {
        self.taken
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(path);
    }
}
pub fn timestamp(at: &DateTime) -> String {
    format!(
        "{:04}-{:02}-{:02} at {:02}.{:02}.{:02}",
        at.date.year, at.date.month, at.date.day, at.time.hour, at.time.minute, at.time.second
    )
}
pub(crate) fn current_timestamp() -> DateTime {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    DateTime::from_seconds_since_epoch(seconds)
}

/// Source recording coordinator for an explicitly authorized screenshot host.
/// It prepares the destination on the Toolkit worker, associates the actual
/// recorder PID with the existing TaskManager, and provides the same state
/// signal to the shell's D-Bus/overlay UI. No default owner starts recording.
pub struct RecordingOwner {
    event_loop: Rc<EventLoop>,
    recorder: Rc<ScreenRecording>,
    notifier: Rc<CaptureNotifier>,
    names: Arc<SavingNames>,
    allowed: Rc<dyn Fn() -> bool>,
    epoch: Rc<dyn Fn() -> u64>,
    starting: Cell<bool>,
    job: RefCell<Option<Job>>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub recording_changed: Signal<()>,
    this: Weak<Self>,
}
impl RecordingOwner {
    pub fn new(
        event_loop: &Rc<EventLoop>,
        recorder: Rc<ScreenRecording>,
        notifier: Rc<CaptureNotifier>,
        tasks: Rc<dyn RecordingTasks>,
        names: Arc<SavingNames>,
        allowed: Rc<dyn Fn() -> bool>,
        epoch: Rc<dyn Fn() -> u64>,
    ) -> Rc<Self> {
        let this = Rc::new_cyclic(|this| Self {
            event_loop: event_loop.clone(),
            recorder,
            notifier,
            names,
            allowed,
            epoch,
            starting: Cell::new(false),
            job: Default::default(),
            subscriptions: Default::default(),
            recording_changed: Default::default(),
            this: this.clone(),
        });
        let weak = Rc::downgrade(&this);
        this.subscriptions
            .borrow_mut()
            .push(this.recorder.recording_changed.connect(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.recording_changed.emit(());
                }
            }));
        let weak = Rc::downgrade(&this);
        this.subscriptions
            .borrow_mut()
            .push(this.recorder.finished.connect(move |(ok, error)| {
                if let Some(this) = weak.upgrade() {
                    if ok {
                        this.notifier.notify_saved(&this.recorder.path(), true);
                    } else {
                        this.notifier
                            .notify_failed(&tr("Screen Recording Failed"), &error);
                    }
                    this.recording_changed.emit(());
                }
            }));
        let claimed = tasks.clone();
        this.recorder.set_on_started(Some(Rc::new(move |pid| {
            claimed.claim_process(pid, "cutefish-screenshot")
        })));
        this.recorder
            .set_on_stopped(Some(Rc::new(move |pid| tasks.release_process(pid))));
        this
    }
    pub fn is_recording(&self) -> bool {
        self.recorder.is_running()
    }
    pub fn is_starting(&self) -> bool {
        self.starting.get()
    }
    pub fn start(&self, target: &screen_capture::Target, settings: &Values) -> bool {
        self.start_at(target, settings, &current_timestamp())
    }
    /// Delayed source UI intent must still belong to this recording epoch.
    pub fn start_intent(&self, intent: &screen_capture::Intent, settings: &Values) -> bool {
        intent.video
            && intent.capture_epoch == (self.epoch)()
            && self.start(&intent.target, settings)
    }
    pub fn start_at(
        &self,
        target: &screen_capture::Target,
        settings: &Values,
        at: &DateTime,
    ) -> bool {
        if self.recorder.is_running() || self.starting.get() || !(self.allowed)() {
            return false;
        }
        let recording = Target::from_selection(target, settings);
        let folder = settings.folder(true);
        let stem = format!("Screen Recording {}", timestamp(at));
        let captured_epoch = (self.epoch)();
        self.starting.set(true);
        let names = self.names.clone();
        let worker_folder = folder.clone();
        let weak = self.this.clone();
        self.job.replace(Some(ThreadPool::global().run(
            &self.event_loop,
            move || {
                let _ = std::fs::create_dir_all(&worker_folder);
                if !worker_folder.is_dir() {
                    return None;
                }
                let path = names.unique_name(&worker_folder, &stem, "mp4");
                names.release(&path);
                Some(path)
            },
            move |path| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                this.job.take();
                this.starting.set(false);
                if !(this.allowed)() || (this.epoch)() != captured_epoch {
                    return;
                }
                let Some(path) = path else {
                    this.notifier.notify_failed(
                        &tr("Screen Recording Failed"),
                        &format(
                            &tr("{folder} cannot be written to."),
                            &[("folder", &folder.to_string_lossy())],
                        ),
                    );
                    return;
                };
                if this.recorder.is_running() {
                    return;
                }
                this.recorder.start(&recording, &path.to_string_lossy());
                this.recording_changed.emit(());
            },
        )));
        true
    }
    pub fn stop(&self) {
        self.recorder.stop();
    }
    /// Session owner may explicitly retire work before the worker reply.
    /// A retired job can never spawn a process on a subsequent unlock.
    pub fn cancel_pending_start(&self) {
        self.job.take();
        self.starting.set(false);
    }
}
