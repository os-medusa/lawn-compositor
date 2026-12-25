// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::trash_scan::{TrashState, look};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    file_watcher::FileWatch,
    paths::data_home,
    signal::Signal,
    thread_pool::{Job, ThreadPool},
    timer::Timer,
};
use rustix::{
    fs::{Access, AtFlags, CWD, accessat},
    io::Errno,
};
use std::{
    cell::{Cell, RefCell},
    ffi::OsString,
    fs::File,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::Duration,
};

const DEBOUNCE: Duration = Duration::from_millis(40);
const RETRY: Duration = Duration::from_secs(2);
const RETRY_LIMIT: Duration = Duration::from_secs(60);
struct Unwatched {
    directory: PathBuf,
    names: Vec<OsString>,
}
pub struct TrashMonitor {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    mount_table: PathBuf,
    home_trash: PathBuf,
    empty: Cell<bool>,
    pending: Cell<bool>,
    look_job: RefCell<Job>,
    debounce: Rc<Timer>,
    retry: Rc<Timer>,
    watches: RefCell<Vec<FileWatch>>,
    unwatched: RefCell<Vec<Unwatched>>,
    retry_delay: Cell<Duration>,
    mount_watch: Cell<u64>,
    pub empty_changed: Signal<()>,
}
impl TrashMonitor {
    pub fn new(ev: &Rc<EventLoop>, mount_table: PathBuf, home_trash: PathBuf) -> Rc<Self> {
        let home_trash = if home_trash.as_os_str().is_empty() {
            data_home().join("Trash")
        } else {
            home_trash
        };
        let monitor = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            ev: ev.clone(),
            mount_table,
            home_trash,
            empty: Cell::new(true),
            pending: Cell::new(false),
            look_job: RefCell::default(),
            debounce: Timer::new(ev),
            retry: Timer::new(ev),
            watches: RefCell::default(),
            unwatched: RefCell::default(),
            retry_delay: Cell::new(RETRY),
            mount_watch: Cell::new(0),
            empty_changed: Signal::default(),
        });
        monitor.debounce.set_single_shot(true);
        monitor.debounce.on_timeout({
            let weak = monitor.this.clone();
            move |_| {
                if let Some(m) = weak.upgrade() {
                    m.refresh();
                }
            }
        });
        monitor.retry.set_single_shot(true);
        monitor.retry.on_timeout({
            let weak = monitor.this.clone();
            move |_| {
                if let Some(m) = weak.upgrade() {
                    m.retry_watches();
                }
            }
        });
        if monitor
            .mount_table
            .as_os_str()
            .as_bytes()
            .starts_with(b"/proc/")
            && let Ok(file) = File::open(&monitor.mount_table)
        {
            let weak = monitor.this.clone();
            if let Ok(id) = ev.watch(&file, libc::EPOLLPRI as u32, move |_, _| {
                if let Some(m) = weak.upgrade() {
                    m.queue_refresh();
                }
            }) {
                monitor.mount_watch.set(id);
            }
        }
        monitor.refresh();
        monitor
    }
    pub fn is_empty(&self) -> bool {
        self.empty.get()
    }
    pub fn is_retrying(&self) -> bool {
        self.retry.is_active()
    }
    fn queue_refresh(&self) {
        if !self.debounce.is_active() {
            let _ = self.debounce.start_with(DEBOUNCE);
        }
    }
    fn refresh(&self) {
        if self.look_job.borrow().is_pending() {
            self.pending.set(true);
            return;
        }
        let table = self.mount_table.clone();
        let home = self.home_trash.clone();
        let weak = self.this.clone();
        let job = ThreadPool::global().run(
            &self.ev,
            move || look(&table, &home),
            move |state| {
                if let Some(m) = weak.upgrade() {
                    m.watch(&state);
                    if state.empty != m.empty.replace(state.empty) {
                        m.empty_changed.emit(());
                    }
                    if m.pending.replace(false) {
                        m.refresh();
                    }
                }
            },
        );
        drop(self.look_job.replace(job));
    }
    fn add_watch(&self, directory: &Path, names: &[OsString]) -> bool {
        if let Err(error) = accessat(CWD, directory, Access::READ_OK, AtFlags::empty()) {
            return error == Errno::ACCESS;
        }
        let names = names.to_vec();
        let weak = self.this.clone();
        let overflow_weak = weak.clone();
        let Ok(watch) = FileWatch::directory(
            &self.ev,
            directory,
            move |name| {
                if (names.is_empty() || name.is_empty() || names.iter().any(|n| n == name))
                    && let Some(m) = weak.upgrade()
                {
                    m.queue_refresh();
                }
            },
            Some(Rc::new(move || {
                if let Some(m) = overflow_weak.upgrade() {
                    m.queue_refresh();
                }
            })),
        ) else {
            return false;
        };
        self.watches.borrow_mut().push(watch);
        true
    }
    fn watch(&self, state: &TrashState) {
        self.watches.borrow_mut().clear();
        self.unwatched.borrow_mut().clear();
        for path in &state.paths {
            if !self.add_watch(path, &[]) {
                self.unwatched.borrow_mut().push(Unwatched {
                    directory: path.clone(),
                    names: vec![],
                });
            }
        }
        for (directory, names) in &state.entries {
            if directory.is_dir() && !self.add_watch(directory, names) {
                self.unwatched.borrow_mut().push(Unwatched {
                    directory: directory.clone(),
                    names: names.clone(),
                });
            }
        }
        if self.unwatched.borrow().is_empty() {
            self.retry.stop();
            self.retry_delay.set(RETRY);
        } else if !self.retry.is_active() {
            let _ = self.retry.start_with(self.retry_delay.get());
        }
    }
    fn retry_watches(&self) {
        let previous = std::mem::take(&mut *self.unwatched.borrow_mut());
        let mut changed = false;
        for entry in previous {
            if !entry.directory.is_dir() || self.add_watch(&entry.directory, &entry.names) {
                changed = true;
            } else {
                self.unwatched.borrow_mut().push(entry);
            }
        }
        if changed {
            self.queue_refresh();
        }
        if self.unwatched.borrow().is_empty() {
            self.retry_delay.set(RETRY);
        } else {
            let delay = (self.retry_delay.get() * 2).min(RETRY_LIMIT);
            self.retry_delay.set(delay);
            let _ = self.retry.start_with(delay);
        }
    }
}
impl Drop for TrashMonitor {
    fn drop(&mut self) {
        let id = self.mount_watch.get();
        if id != 0 {
            self.ev.unwatch(id);
        }
    }
}
