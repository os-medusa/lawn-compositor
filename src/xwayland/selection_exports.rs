// Copyright 2017 The ChromiumOS Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.sommelier file.
// Upstream: chromiumos/platform2/vm_tools/sommelier/sommelier.cc (selection handlers)
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Native SelectionBridge::request non-manager branch, readPipe and handling of
//! PropertyDelete/DestroyNotify. CLIPBOARD_MANAGER requests belong to SAVE_TARGETS.
use super::{
    fd_watch::FdWatch,
    selection_bridge::{Atoms, Kind, OwnerState},
    selection_export::{Outgoing, WriteAction, notify},
    xwm_replies::ReplyPump,
};
use crate::clipboard::selection::SelectionController;
use lawn_toolkit::base::{event_loop::EventLoop, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
    time::Duration,
};
use x11rb::{
    connection::Connection,
    errors::ConnectionError,
    protocol::{
        Event,
        xproto::{
            Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, PropMode, Property,
            SelectionRequestEvent, Window,
        },
    },
    wrapper::ConnectionExt as _,
};
type Key = (Window, Atom);
const TIMEOUT: Duration = Duration::from_secs(10);
struct Transfer {
    data: RefCell<Outgoing>,
    watch: FdWatch,
    timer: Rc<Timer>,
}
pub struct Exports {
    ev: Rc<EventLoop>,
    pump: Rc<ReplyPump>,
    controller: Weak<SelectionController>,
    owner: Rc<OwnerState>,
    atoms: Atoms,
    kind: Kind,
    window: Window,
    timestamp: Cell<u32>,
    transfers: RefCell<BTreeMap<Key, Rc<Transfer>>>,
    other_transfer_count: Rc<dyn Fn() -> usize>,
    pub targets: RefCell<BTreeMap<Atom, Vec<u8>>>,
}
impl Exports {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        ev: Rc<EventLoop>,
        pump: Rc<ReplyPump>,
        ctl: &Rc<SelectionController>,
        owner: Rc<OwnerState>,
        atoms: Atoms,
        kind: Kind,
        window: Window,
        other_transfer_count: Rc<dyn Fn() -> usize>,
    ) -> Rc<Self> {
        Rc::new(Self {
            ev,
            pump,
            controller: Rc::downgrade(ctl),
            owner,
            atoms,
            kind,
            window,
            timestamp: Cell::new(0),
            transfers: Default::default(),
            targets: Default::default(),
            other_transfer_count,
        })
    }
    pub fn set_timestamp(&self, t: u32) {
        self.timestamp.set(t);
    }
    pub fn pending(&self) -> usize {
        self.transfers.borrow().len()
    }
    fn lookup(&self, k: Key) -> Option<Rc<Transfer>> {
        self.transfers.borrow().get(&k).cloned()
    }
    fn finish(&self, k: Key, notified: bool) {
        let Some(t) = self.transfers.borrow_mut().remove(&k) else {
            return;
        };
        if !notified {
            let _ = t.data.borrow().cancel(self.pump.connection());
        }
    }
    pub fn cancel_all(&self) {
        loop {
            let Some(k) = self.transfers.borrow().keys().next().copied() else {
                break;
            };
            self.finish(k, false);
        }
    }
    fn read_pipe(&self, k: Key) {
        let Some(t) = self.lookup(k) else {
            return;
        };
        let action = t
            .data
            .borrow_mut()
            .read_pipe_with(self.pump.connection(), || {
                let _ = t.timer.start_with(TIMEOUT);
            });
        match action {
            Ok(WriteAction::Finished | WriteAction::Failed) => self.finish(k, true),
            Ok(WriteAction::WaitDelete) => {
                if t.watch.set_enabled(false).is_err() {
                    self.finish(k, false);
                }
            }
            Ok(WriteAction::WaitRead) => {}
            Err(_) => self.finish(k, false),
        }
    }
    pub fn request(self: &Rc<Self>, mut r: SelectionRequestEvent) -> Result<bool, ConnectionError> {
        // A CLIPBOARD_MANAGER request, including SAVE_TARGETS, is handled by
        // its own branch, not treated as a failed regular data request.
        if r.owner != self.window
            || (self.kind == Kind::Clipboard && r.selection == self.atoms.clipboard_manager)
        {
            return Ok(false);
        }
        let c = self.pump.connection();
        let Some(ctl) = self.controller.upgrade().filter(|c| !c.is_isolated()) else {
            notify(c, &r, false)?;
            return Ok(true);
        };
        if r.property == 0 {
            r.property = r.target;
        }
        if r.selection != self.atoms.selection(self.kind)
            || (r.time != 0 && (r.time.wrapping_sub(self.timestamp.get()) as i32) < 0)
        {
            notify(c, &r, false)?;
            return Ok(true);
        }
        let Some(source) = ctl.source().filter(|s| !self.owner.is_proxy(s)) else {
            notify(c, &r, false)?;
            return Ok(true);
        };
        if r.target == self.atoms.targets {
            let mut targets = vec![self.atoms.targets, self.atoms.timestamp];
            targets.extend(self.targets.borrow().keys().copied());
            c.change_property32(
                PropMode::REPLACE,
                r.requestor,
                r.property,
                AtomEnum::ATOM,
                &targets,
            )?;
            notify(c, &r, true)?;
            return Ok(true);
        }
        if r.target == self.atoms.timestamp {
            c.change_property32(
                PropMode::REPLACE,
                r.requestor,
                r.property,
                AtomEnum::INTEGER,
                &[self.timestamp.get()],
            )?;
            notify(c, &r, true)?;
            return Ok(true);
        }
        let mime = self.targets.borrow().get(&r.target).cloned();
        let k = (r.requestor, r.property);
        let Some(mime) = mime.filter(|_| {
            self.pending().saturating_add((self.other_transfer_count)()) < 64
                && self.lookup(k).is_none()
        }) else {
            notify(c, &r, false)?;
            return Ok(true);
        };
        let Ok((data, fd)) = Outgoing::new(r, self.atoms.text, self.atoms.utf8, self.atoms.incr)
        else {
            notify(c, &r, false)?;
            return Ok(true);
        };
        let weak = Rc::downgrade(self);
        let watch = FdWatch::new(
            self.ev.clone(),
            data.fd_handle(),
            libc::EPOLLIN as u32,
            Rc::new(move || {
                if let Some(this) = weak.upgrade() {
                    this.read_pipe(k);
                }
            }),
        );
        let weak = Rc::downgrade(self);
        let timer = Timer::new(&self.ev);
        timer.set_single_shot(true);
        timer.on_timeout(move |_| {
            if let Some(this) = weak.upgrade() {
                this.finish(k, false);
            }
        });
        let t = Rc::new(Transfer {
            data: RefCell::new(data),
            watch,
            timer,
        });
        self.transfers.borrow_mut().insert(k, t.clone());
        if t.timer.start_with(TIMEOUT).is_err() {
            self.finish(k, false);
            return Ok(true);
        }
        let weak = Rc::downgrade(self);
        let poll = self.pump.reply(
            |c| c.get_window_attributes(r.requestor),
            move |reply| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                let Some(t) = this.lookup(k) else {
                    return;
                };
                let Some(reply) = reply else {
                    this.finish(k, false);
                    return;
                };
                let mask = Outgoing::requestor_mask(reply.your_event_mask);
                let c = this.pump.connection();
                if c.change_window_attributes(
                    k.0,
                    &ChangeWindowAttributesAux::new().event_mask(mask),
                )
                .is_err()
                    || t.watch.set_enabled(true).is_err()
                    || c.flush().is_err()
                {
                    this.finish(k, false);
                }
            },
        );
        if let Err(e) = poll.and_then(|()| c.flush()) {
            self.finish(k, false);
            return Err(e);
        }
        source.send(&mime, fd);
        Ok(true)
    }
    pub fn event(self: &Rc<Self>, e: &Event) -> Result<bool, ConnectionError> {
        match e {
            Event::SelectionRequest(r) => self.request(*r),
            Event::PropertyNotify(e) if e.state == Property::DELETE => {
                let k = (e.window, e.atom);
                let Some(t) = self.lookup(k) else {
                    return Ok(false);
                };
                if !t.data.borrow().pending() {
                    return Ok(false);
                }
                t.data.borrow_mut().deleted();
                if t.watch.set_enabled(true).is_err() {
                    self.finish(k, false);
                } else {
                    self.read_pipe(k);
                }
                Ok(true)
            }
            Event::DestroyNotify(e) => {
                let keys: Vec<_> = self
                    .transfers
                    .borrow()
                    .keys()
                    .filter(|k| k.0 == e.window)
                    .copied()
                    .collect();
                for k in keys {
                    self.finish(k, false);
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }
}
impl Drop for Exports {
    fn drop(&mut self) {
        self.cancel_all();
    }
}
