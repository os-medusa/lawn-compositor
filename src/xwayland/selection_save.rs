// Copyright 2017 The ChromiumOS Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.sommelier file.
// Upstream: chromiumos/platform2/vm_tools/sommelier/sommelier.cc (selection handlers)
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Original CLIPBOARD_MANAGER/SAVE_TARGETS request handling, saveNext,
//! readSave and finishSave. A request is acknowledged only after export
//! reports successful installation of the new stored source.
use super::{
    fd_watch::FdWatch,
    selection_bridge::{Atoms, ImportedSource, OwnerState},
    selection_export::notify,
    selection_requests::Requestors,
    xwm_replies::ReplyPump,
};
use crate::clipboard::{selection::SelectionController, stored_source::StoredSource};
use lawn_toolkit::base::{event_loop::EventLoop, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    os::fd::OwnedFd,
    rc::{Rc, Weak},
    time::Duration,
};
use x11rb::{
    connection::Connection,
    errors::ConnectionError,
    protocol::xproto::{
        Atom, AtomEnum, ConnectionExt as _, PropMode, SelectionRequestEvent, Window,
    },
    wrapper::ConnectionExt as _,
};
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SAVE: usize = 64 * 1024 * 1024;
struct ReadFd {
    _watch: FdWatch,
    fd: Rc<OwnedFd>,
}
struct Save {
    request: SelectionRequestEvent,
    source: RefCell<Option<Rc<ImportedSource>>>,
    stored: StoredSource,
    // None until the SAVE_TARGETS property reply; Some(empty) requests all.
    requested: RefCell<Option<Vec<Atom>>>,
    formats: RefCell<Vec<Vec<u8>>>,
    index: Cell<usize>,
    total: Cell<usize>,
    reader: RefCell<Option<ReadFd>>,
    data: RefCell<Vec<u8>>,
    installing: Cell<bool>,
    received: Cell<bool>,
    timeout: Rc<Timer>,
}
pub struct SaveManager {
    pump: Rc<ReplyPump>,
    ev: Rc<EventLoop>,
    owner: Rc<OwnerState>,
    ctl: Weak<SelectionController>,
    requests: Rc<Requestors>,
    atoms: Atoms,
    window: Window,
    timestamp: Cell<u32>,
    save: RefCell<Option<Rc<Save>>>,
}
impl SaveManager {
    pub fn new(
        pump: Rc<ReplyPump>,
        ev: Rc<EventLoop>,
        owner: Rc<OwnerState>,
        ctl: &Rc<SelectionController>,
        requests: Rc<Requestors>,
        atoms: Atoms,
        window: Window,
    ) -> Rc<Self> {
        Rc::new(Self {
            pump,
            ev,
            owner,
            ctl: Rc::downgrade(ctl),
            requests,
            atoms,
            window,
            timestamp: Cell::new(0),
            save: Default::default(),
        })
    }
    pub fn set_timestamp(&self, t: u32) {
        self.timestamp.set(t);
    }
    pub fn pending(&self) -> bool {
        self.save.borrow().is_some()
    }
    pub fn installing(&self) -> bool {
        self.save
            .borrow()
            .as_ref()
            .is_some_and(|s| s.installing.get())
    }
    pub fn finish(&self, success: bool) {
        let saved = self.save.borrow_mut().take();
        if let Some(saved) = saved {
            let _ = notify(self.pump.connection(), &saved.request, success);
        }
    }
    pub fn request(self: &Rc<Self>, mut r: SelectionRequestEvent) -> Result<bool, ConnectionError> {
        if r.owner != self.window || r.selection != self.atoms.clipboard_manager {
            return Ok(false);
        }
        let c = self.pump.connection();
        if self.ctl.upgrade().is_none_or(|ctl| ctl.is_isolated()) {
            notify(c, &r, false)?;
            return Ok(true);
        }
        if r.property == 0 {
            r.property = r.target;
        }
        if r.time != 0 && (r.time.wrapping_sub(self.timestamp.get()) as i32) < 0 {
            notify(c, &r, false)?;
            return Ok(true);
        }
        if r.target == self.atoms.targets {
            c.change_property32(
                PropMode::REPLACE,
                r.requestor,
                r.property,
                AtomEnum::ATOM,
                &[
                    self.atoms.targets,
                    self.atoms.timestamp,
                    self.atoms.save_targets,
                ],
            )?;
            notify(c, &r, true)?;
        } else if r.target == self.atoms.timestamp {
            c.change_property32(
                PropMode::REPLACE,
                r.requestor,
                r.property,
                AtomEnum::INTEGER,
                &[self.timestamp.get()],
            )?;
            notify(c, &r, true)?;
        } else if r.target == self.atoms.save_targets && !self.pending() {
            let timeout = Timer::new(&self.ev);
            timeout.set_single_shot(true);
            let weak = Rc::downgrade(self);
            timeout.on_timeout(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.finish(false);
                }
            });
            let save = Rc::new(Save {
                request: r,
                source: Default::default(),
                stored: StoredSource::new(),
                requested: Default::default(),
                formats: Default::default(),
                index: Cell::new(0),
                total: Cell::new(0),
                reader: Default::default(),
                data: Default::default(),
                installing: Cell::new(false),
                received: Cell::new(false),
                timeout,
            });
            *self.save.borrow_mut() = Some(save.clone());
            if save.timeout.start_with(TIMEOUT).is_err() {
                self.finish(false);
                return Ok(true);
            }
            let weak = Rc::downgrade(self);
            let pending = Rc::downgrade(&save);
            let result = self
                .pump
                .reply(
                    |c| c.get_property(false, r.requestor, r.property, AtomEnum::ATOM, 0, 128),
                    move |p| {
                        let Some(this) = weak.upgrade() else { return };
                        let Some(s) = this.save.borrow().clone() else {
                            return;
                        };
                        if !Weak::ptr_eq(&pending, &Rc::downgrade(&s)) {
                            return;
                        }
                        let Some(p) = p.filter(|p| p.bytes_after == 0) else {
                            this.finish(false);
                            return;
                        };
                        let targets = if p.type_ == u32::from(AtomEnum::ATOM) && p.format == 32 {
                            p.value32().into_iter().flatten().collect()
                        } else {
                            Vec::new()
                        };
                        *s.requested.borrow_mut() = Some(targets);
                        this.save_next();
                    },
                )
                .and_then(|()| c.flush());
            if let Err(e) = result {
                self.finish(false);
                return Err(e);
            }
        } else {
            notify(c, &r, false)?;
        }
        Ok(true)
    }
    pub fn save_next(self: &Rc<Self>) {
        let Some(save) = self.save.borrow().clone() else {
            return;
        };
        if save.reader.borrow().is_some() || save.installing.get() {
            return;
        }
        let Some(ctl) = self.ctl.upgrade() else {
            return;
        };
        if save.source.borrow().is_none() {
            // Importing a new owner and reading the manager request are
            // asynchronous. Either callback may arrive first.
            let requested = save.requested.borrow();
            let Some(requested) = requested.as_ref() else {
                return;
            };
            let Some(source) = self.owner.proxy().filter(|p| {
                p.source.used() && ctl.source().is_some_and(|s| Rc::ptr_eq(&s, &p.source))
            }) else {
                return;
            };
            if source.source.supports(b"x-kde-passwordManagerHint") {
                self.finish(false);
                return;
            }
            let mut targets = BTreeMap::new();
            for (mime, target) in source.targets() {
                if requested.is_empty() || requested.contains(&target) {
                    targets.insert(target, mime);
                }
            }
            *save.formats.borrow_mut() = targets.into_values().collect();
            *save.source.borrow_mut() = Some(source);
        }
        let Some(source) = save.source.borrow().clone() else {
            return;
        };
        if !source.source.alive() {
            self.finish(false);
            return;
        }
        let index = save.index.get();
        let formats = save.formats.borrow();
        if index == formats.len() {
            if formats.is_empty() {
                self.finish(false);
                return;
            }
            save.installing.set(true);
            ctl.set_source(Some(save.stored.data_source()));
            return;
        }
        let Some(target) = source.target(&formats[index]) else {
            self.finish(false);
            return;
        };
        let Ok((r, w)) = rustix::pipe::pipe_with(
            rustix::pipe::PipeFlags::NONBLOCK | rustix::pipe::PipeFlags::CLOEXEC,
        ) else {
            self.finish(false);
            return;
        };
        let fd = Rc::new(r);
        let weak = Rc::downgrade(self);
        let watch = FdWatch::new(
            self.ev.clone(),
            fd.clone(),
            libc::EPOLLIN as u32,
            Rc::new(move || {
                if let Some(this) = weak.upgrade() {
                    this.read_save();
                }
            }),
        );
        if watch.set_enabled(true).is_err() {
            self.finish(false);
            return;
        }
        *save.reader.borrow_mut() = Some(ReadFd { _watch: watch, fd });
        save.received.set(false);
        let weak = Rc::downgrade(self);
        let same = source.clone();
        let _ = self.requests.receive(
            target,
            w,
            source.generation(),
            Some(Box::new(move |success| {
                if let Some(this) = weak.upgrade()
                    && let Some(s) = &*this.save.borrow()
                    && s.index.get() == index
                    && s.source
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| Rc::ptr_eq(p, &same))
                {
                    s.received.set(success);
                }
            })),
            0,
        );
    }
    fn read_save(self: &Rc<Self>) {
        let Some(s) = self.save.borrow().clone() else {
            return;
        };
        let Some(fd) = s.reader.borrow().as_ref().map(|r| r.fd.clone()) else {
            return;
        };
        let mut buf = [0; 65_536];
        let n = match rustix::io::read(fd.as_ref(), &mut buf[..]) {
            Ok(n) => n,
            Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => return,
            Err(_) => {
                self.finish(false);
                return;
            }
        };
        if s.total.get() + n > MAX_SAVE || s.timeout.start_with(TIMEOUT).is_err() {
            self.finish(false);
            return;
        }
        if n != 0 {
            s.data.borrow_mut().extend_from_slice(&buf[..n]);
            s.total.set(s.total.get() + n);
            return;
        }
        if !s.received.get() {
            self.finish(false);
            return;
        }
        let Some(src) = s.source.borrow().clone() else {
            return;
        };
        let target = src.target(&s.formats.borrow()[s.index.get()]);
        let bytes: Rc<[u8]> = std::mem::take(&mut *s.data.borrow_mut()).into();
        let stored = s.stored.data_source();
        for (mime, atom) in src.targets() {
            if Some(atom) == target {
                stored.offer(&mime);
                s.stored.payloads.borrow_mut().insert(mime, bytes.clone());
            }
        }
        s.reader.borrow_mut().take();
        s.index.set(s.index.get() + 1);
        self.save_next();
    }
}
impl Drop for SaveManager {
    fn drop(&mut self) {
        self.finish(false);
    }
}
