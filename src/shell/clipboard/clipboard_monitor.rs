// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Source: src/shell/clipboard/clipboard_monitor.{h,cpp}.
use super::clipboard_store::{ClipboardPayload, MAX_PAYLOAD_SIZE, formats_to_keep};
use crate::clipboard::{
    selection::{DataSource, SelectionController, create_selection_pipe},
    stored_source::StoredSource,
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    signal::{Signal, Subscription},
    strings,
    timer::Timer,
};
use rustix::io::{Errno, read};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    os::fd::OwnedFd,
    rc::{Rc, Weak},
    time::Duration,
};

pub const ENTRY_TYPE: &[u8] = b"application/x-cutefish-clipboard-history";
pub const SERVICES_TYPE: &[u8] = b"application/x-cutefish-clipboard";
const TEXT_ALIASES: [&[u8]; 5] = [
    b"text/plain;charset=utf-8",
    b"text/plain",
    b"UTF8_STRING",
    b"STRING",
    b"TEXT",
];
const READ_DEADLINE: Duration = Duration::from_millis(2000);

pub struct ClipboardMonitor {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    selection: Rc<SelectionController>,
    deadline: Rc<Timer>,
    admitted: Cell<bool>,
    observed_generation: Cell<u64>,
    interrupted_read: Cell<bool>,
    read_generation: Cell<u64>,
    changed: RefCell<Subscription>,
    own_key: RefCell<String>,
    source: RefCell<Weak<DataSource>>,
    pending: RefCell<VecDeque<Vec<u8>>>,
    reading_format: RefCell<Vec<u8>>,
    fd: RefCell<Option<OwnedFd>>,
    watch: Cell<u64>,
    buffer: RefCell<Vec<u8>>,
    size: Cell<usize>,
    payload: RefCell<ClipboardPayload>,
    pub copied: Signal<Rc<ClipboardPayload>>,
    pub own_selection_shown: Signal<String>,
}
impl ClipboardMonitor {
    pub fn new(ev: &Rc<EventLoop>, selection: &Rc<SelectionController>) -> Rc<Self> {
        let m = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            ev: ev.clone(),
            selection: selection.clone(),
            deadline: Timer::new(ev),
            admitted: Cell::new(true),
            observed_generation: Cell::new(selection.generation()),
            interrupted_read: Cell::new(false),
            read_generation: Cell::new(0),
            changed: Default::default(),
            own_key: Default::default(),
            source: Default::default(),
            pending: Default::default(),
            reading_format: Default::default(),
            fd: Default::default(),
            watch: Default::default(),
            buffer: Default::default(),
            size: Default::default(),
            payload: Default::default(),
            copied: Default::default(),
            own_selection_shown: Default::default(),
        });
        m.deadline.set_single_shot(true);
        let weak = m.this.clone();
        *m.changed.borrow_mut() = selection.selection_changed.connect(move |()| {
            if let Some(m) = weak.upgrade() {
                m.on_selection_changed();
            }
        });
        m
    }
    pub(super) fn is_isolated(&self) -> bool {
        self.selection.is_isolated()
    }
    /// Revoke in-flight data reads when the real session is not admitted.
    /// On re-admission observe a genuinely changed selection (including
    /// lock restoration), or resume an interrupted read. An unchanged
    /// fully observed source must not become a new clipboard-history item
    /// merely because the seat slept or switched VT.
    pub(super) fn set_admitted(&self, admitted: bool) {
        if self.admitted.replace(admitted) == admitted {
            return;
        }
        if admitted {
            if self.interrupted_read.replace(false)
                || self.observed_generation.get() != self.selection.generation()
            {
                self.on_selection_changed();
            }
        } else {
            self.interrupted_read
                .set(self.source.borrow().strong_count() > 0);
            self.cancel_read();
        }
    }
    pub fn set_selection(&self, payload: &ClipboardPayload, key: &str) -> bool {
        if !self.admitted.get() || self.is_isolated() || payload.is_empty() {
            return false;
        }
        let stored = StoredSource::new();
        let source = stored.data_source();
        let mut types = Vec::new();
        for (t, _) in payload {
            if TEXT_ALIASES.contains(&t.as_slice()) {
                types.extend(TEXT_ALIASES);
            } else {
                types.push(t.as_slice());
            }
        }
        types.extend([ENTRY_TYPE, SERVICES_TYPE]);
        let text: Rc<[u8]> = payload
            .iter()
            .find_map(|(t, d)| {
                if t == b"STRING" {
                    Some(Rc::from(strings::latin1_to_utf8(d).into_bytes()))
                } else if TEXT_ALIASES.contains(&t.as_slice()) {
                    Some(Rc::from(d.as_slice()))
                } else {
                    None
                }
            })
            .unwrap_or_default();
        for t in types {
            if source.supports(t) {
                continue;
            }
            source.offer(t);
            let data: Option<Rc<[u8]>> = if t == ENTRY_TYPE {
                Some(Rc::from(key.as_bytes()))
            } else if t == SERVICES_TYPE {
                Some(Rc::from(b"1".as_slice()))
            } else if TEXT_ALIASES.contains(&t) {
                Some(text.clone())
            } else {
                payload
                    .iter()
                    .find(|(format, _)| format == t)
                    .map(|(_, d)| Rc::from(d.as_slice()))
            };
            if let Some(d) = data {
                stored.payloads.borrow_mut().insert(t.into(), d);
            }
        }
        *self.own_key.borrow_mut() = key.into();
        self.selection.set_source(Some(source))
    }
    fn on_selection_changed(&self) {
        self.cancel_read();
        if !self.admitted.get() || self.is_isolated() {
            return;
        }
        self.observed_generation.set(self.selection.generation());
        let Some(source) = self.selection.source() else {
            return;
        };
        if source.supports(ENTRY_TYPE) {
            let key = self.own_key.borrow().clone();
            if !key.is_empty() {
                self.own_selection_shown.emit(key);
            }
            return;
        }
        let formats = formats_to_keep(&source.formats());
        if formats.is_empty() {
            return;
        }
        *self.pending.borrow_mut() = formats.into();
        *self.source.borrow_mut() = Rc::downgrade(&source);
        let generation = self.read_generation.get();
        let weak = self.this.clone();
        self.deadline.on_timeout(move |_| {
            if let Some(m) = weak
                .upgrade()
                .filter(|m| m.read_generation.get() == generation)
            {
                m.cancel_read();
            }
        });
        if self.deadline.start_with(READ_DEADLINE).is_err() {
            self.cancel_read();
            return;
        }
        self.read_next(generation);
    }
    fn read_next(&self, generation: u64) {
        if self.read_generation.get() != generation {
            return;
        }
        if !self.admitted.get() || self.is_isolated() {
            self.cancel_read();
            return;
        }
        let next = self.pending.borrow_mut().pop_front();
        let Some(t) = next else {
            self.deadline.stop();
            let payload = Rc::new(self.payload.take());
            self.size.set(0);
            self.source.take();
            self.copied.emit(payload);
            return;
        };
        *self.reading_format.borrow_mut() = t.clone();
        let source = self.source.borrow().upgrade();
        let Some(source) = source.filter(|s| s.alive()) else {
            self.cancel_read();
            return;
        };
        let Ok((reader, writer)) = create_selection_pipe() else {
            self.cancel_read();
            return;
        };
        source.send(&t, writer);
        // A transport delegate may synchronously change the selection or
        // revoke/re-admit the same source. Pointer identity alone does not
        // identify the new reader and must never resurrect the old one.
        if self.read_generation.get() != generation
            || !self.source.borrow().ptr_eq(&Rc::downgrade(&source))
        {
            return;
        }
        self.buffer.borrow_mut().clear();
        let weak = self.this.clone();
        let watch = self.ev.watch(&reader, libc::EPOLLIN as u32, move |_, _| {
            if let Some(m) = weak.upgrade() {
                m.on_readable(generation);
            }
        });
        let Ok(watch) = watch else {
            self.cancel_read();
            return;
        };
        self.watch.set(watch);
        *self.fd.borrow_mut() = Some(reader);
    }
    fn on_readable(&self, generation: u64) {
        if self.read_generation.get() != generation {
            return;
        }
        if !self.admitted.get() || self.is_isolated() {
            self.cancel_read();
            return;
        }
        let mut chunk = [0u8; 64 * 1024];
        loop {
            let result = {
                let fd = self.fd.borrow();
                let Some(fd) = fd.as_ref() else {
                    return;
                };
                read(fd, chunk.as_mut_slice())
            };
            match result {
                Ok(0) => {
                    self.close_read();
                    let t = self.reading_format.take();
                    let data = self.buffer.take();
                    self.payload.borrow_mut().push((t, data));
                    self.read_next(generation);
                    return;
                }
                Ok(n) => {
                    let size = self.size.get() + n;
                    if size > MAX_PAYLOAD_SIZE {
                        self.cancel_read();
                        return;
                    }
                    self.size.set(size);
                    self.buffer.borrow_mut().extend_from_slice(&chunk[..n]);
                }
                Err(Errno::INTR) => continue,
                Err(Errno::AGAIN) => return,
                Err(_) => {
                    self.cancel_read();
                    return;
                }
            }
        }
    }
    fn close_read(&self) {
        let w = self.watch.replace(0);
        if w != 0 {
            self.ev.unwatch(w);
        }
        self.fd.take();
    }
    fn cancel_read(&self) {
        self.read_generation.set(
            self.read_generation
                .get()
                .checked_add(1)
                .expect("clipboard read generation exhausted"),
        );
        self.deadline.stop();
        self.close_read();
        self.pending.borrow_mut().clear();
        self.payload.borrow_mut().clear();
        self.buffer.borrow_mut().clear();
        self.size.set(0);
        self.source.take();
    }
}
impl Drop for ClipboardMonitor {
    fn drop(&mut self) {
        self.cancel_read();
    }
}
