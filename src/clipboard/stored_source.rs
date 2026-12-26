// Copyright 2017 The ChromiumOS Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.sommelier file.
//
// Upstream: chromiumos/platform2/vm_tools/sommelier/sommelier.cc (selection handlers)
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e

use super::selection::{DataSource, DataSourceDelegate};
use crate::core::main_loop::main_loop;
use lawn_toolkit::base::{event_loop::EventLoop, timer::Timer};
use rustix::{
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::{Errno, write},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    os::fd::OwnedFd,
    rc::{Rc, Weak},
    time::Duration,
};

/// Writer lives with its actual native readiness watch, not the selection.
/// Destroying/replacing a source never truncates a transfer already started.
struct Writer {
    event_loop: Weak<EventLoop>,
    fd: OwnedFd,
    data: Rc<[u8]>,
    offset: Cell<usize>,
    timeout: Rc<Timer>,
    watch: Cell<u64>,
    finished: Cell<bool>,
    permit: Rc<dyn Fn() -> bool>,
}
impl Writer {
    const TIMEOUT: Duration = Duration::from_secs(10);

    fn start(
        event_loop: &Rc<EventLoop>,
        fd: OwnedFd,
        data: Rc<[u8]>,
        permit: Rc<dyn Fn() -> bool>,
    ) {
        let writer = Rc::new(Self {
            event_loop: Rc::downgrade(event_loop),
            fd,
            data,
            offset: Cell::new(0),
            timeout: Timer::new(event_loop),
            watch: Cell::new(0),
            finished: Cell::new(false),
            permit,
        });
        writer.timeout.set_single_shot(true);
        let weak = Rc::downgrade(&writer);
        writer.timeout.on_timeout(move |_| {
            if let Some(writer) = weak.upgrade() {
                writer.finish();
            }
        });
        if writer.timeout.start_with(Self::TIMEOUT).is_err() {
            return;
        }
        let owned = writer.clone();
        if let Ok(watch) = event_loop.watch(&writer.fd, libc::EPOLLOUT as u32, move |_, _| {
            owned.write_available();
        }) {
            writer.watch.set(watch);
        }
    }
    fn write_available(self: &Rc<Self>) {
        if self.finished.get() {
            return;
        }
        if !(self.permit)() {
            self.finish();
            return;
        }
        let count = write(&self.fd, &self.data[self.offset.get()..]);
        match count {
            Ok(n) if n > 0 => {
                self.offset.set(self.offset.get() + n);
                if self.timeout.start_with(Self::TIMEOUT).is_err() {
                    self.finish();
                    return;
                }
            }
            Err(e) if e != Errno::AGAIN && e != Errno::INTR => {
                self.finish();
                return;
            }
            _ => {}
        }
        if self.offset.get() == self.data.len() {
            self.finish();
        }
    }
    fn finish(self: &Rc<Self>) {
        if self.finished.replace(true) {
            return;
        }
        if let Some(event_loop) = self.event_loop.upgrade() {
            event_loop.unwatch(self.watch.replace(0));
            self.timeout.stop();
            // Match source deferred deletion, never close the descriptor
            // from inside a currently executing readiness/timer callback.
            let owned = self.clone();
            event_loop.post(move |_| drop(owned));
        }
    }
}
impl Drop for Writer {
    fn drop(&mut self) {
        self.timeout.stop();
    }
}

/// Source-provided payloads are immutable shared binary strings. They can
/// be retained by a writer after history or the selected source is replaced.
type Payloads = Rc<RefCell<BTreeMap<Vec<u8>, Rc<[u8]>>>>;
pub struct StoredSource {
    pub payloads: Payloads,
    source: Rc<DataSource>,
}
impl Default for StoredSource {
    fn default() -> Self {
        Self::new()
    }
}
impl StoredSource {
    pub fn new() -> Self {
        let payloads = Payloads::default();
        let source = DataSource::new(Rc::new(StoredPayloads(payloads.clone())));
        Self { payloads, source }
    }
    /// A sensitive source may withdraw permission even during an in-flight pipe transfer.
    pub(crate) fn send_guarded(&self, mime: &[u8], fd: OwnedFd, permit: Rc<dyn Fn() -> bool>) {
        send_payload(&self.payloads, mime, fd, permit);
    }
    pub fn data_source(&self) -> Rc<DataSource> {
        self.source.clone()
    }
}
struct StoredPayloads(Payloads);
impl DataSourceDelegate for StoredPayloads {
    fn send(&self, mime: &[u8], fd: OwnedFd) {
        send_payload(&self.0, mime, fd, Rc::new(|| true));
    }
}
fn send_payload(payloads: &Payloads, mime: &[u8], fd: OwnedFd, permit: Rc<dyn Fn() -> bool>) {
    if !permit() {
        return;
    }
    let Some(data) = payloads.borrow().get(mime).cloned() else {
        return;
    };
    let Ok(flags) = fcntl_getfl(&fd) else {
        return;
    };
    if fcntl_setfl(&fd, flags | OFlags::NONBLOCK).is_err() {
        return;
    }
    if let Some(event_loop) = main_loop() {
        Writer::start(&event_loop, fd, data, permit);
    }
}
