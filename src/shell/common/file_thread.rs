// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::base::{
    event_loop::EventLoop,
    settings::Settings,
    thread_pool::{Job, ThreadPool},
};
use std::{
    path::PathBuf,
    rc::Rc,
    sync::{OnceLock, mpsc},
};
pub fn file_thread() -> &'static ThreadPool {
    static POOL: OnceLock<ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| ThreadPool::new(1))
}
pub fn run_on_file_thread<T: Send + 'static>(
    event_loop: &Rc<EventLoop>,
    work: impl FnOnce() -> T + Send + 'static,
    done: impl FnOnce(T) + 'static,
) -> Job {
    file_thread().run(event_loop, work, done)
}
pub fn wait_for_file_thread() {
    let (send, receive) = mpsc::channel();
    file_thread().post(move || {
        let _ = send.send(());
    });
    let _ = receive.recv();
}
pub fn write_settings(path: PathBuf, change: impl FnOnce(&mut Settings) + Send + 'static) {
    file_thread().post(move || {
        let mut settings = Settings::new(path);
        change(&mut settings);
        let _ = settings.sync();
    });
}
