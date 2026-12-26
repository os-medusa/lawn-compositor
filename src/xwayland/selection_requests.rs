// Copyright 2017 The ChromiumOS Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.sommelier file.
// Upstream: chromiumos/platform2/vm_tools/sommelier/sommelier.cc (selection handlers)
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Incoming native requestor windows for SelectionBridge::discover, receive,
//! event, readProperty, writePipe and finish. XWM supplies events and owns its
//! normal FIFO; all X replies run without synchronously waiting.
use super::{
    fd_watch::FdWatch,
    selection_bridge::{Atoms, ImportedSource, Incoming, Kind, OwnerState, ReadAction, Receive},
    selection_import::resolve_targets,
    xwm_replies::ReplyPump,
};
use crate::clipboard::selection::SelectionController;
use lawn_toolkit::base::{event_loop::EventLoop, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    os::fd::OwnedFd,
    rc::{Rc, Weak},
    time::Duration,
};
use x11rb::{
    connection::Connection,
    protocol::{
        Event,
        xproto::{
            Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, Property, Window,
            WindowClass,
        },
    },
};
const TIMEOUT: Duration = Duration::from_secs(10);
type Completion = Box<dyn FnOnce(bool)>;
enum Payload {
    Targets(Rc<ImportedSource>),
    Data(RefCell<Incoming>),
}
struct Transfer {
    target: Atom,
    generation: u64,
    pending: Cell<bool>,
    offset: Cell<u32>,
    payload: Payload,
    watch: Option<FdWatch>,
    timer: Rc<Timer>,
    done: RefCell<Option<Completion>>,
}

pub struct Requestors {
    pump: Rc<ReplyPump>,
    owner: Rc<OwnerState>,
    controller: Weak<SelectionController>,
    ev: Rc<EventLoop>,
    root: Window,
    atoms: Atoms,
    kind: Kind,
    transfers: RefCell<BTreeMap<Window, Rc<Transfer>>>,
    other_transfer_count: Rc<dyn Fn() -> usize>,
    receive: Rc<Receive>,
    timestamp: Cell<u32>,
    finish_import: Rc<dyn Fn(bool)>,
}
impl Requestors {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pump: Rc<ReplyPump>,
        owner: Rc<OwnerState>,
        controller: &Rc<SelectionController>,
        ev: Rc<EventLoop>,
        root: Window,
        atoms: Atoms,
        kind: Kind,
        other_transfer_count: Rc<dyn Fn() -> usize>,
        finish_import: Rc<dyn Fn(bool)>,
    ) -> Rc<Self> {
        Rc::new_cyclic(|weak: &Weak<Self>| {
            let weak = weak.clone();
            Self {
                pump,
                owner,
                controller: Rc::downgrade(controller),
                ev,
                root,
                atoms,
                kind,
                transfers: Default::default(),
                other_transfer_count,
                receive: Rc::new(move |target, fd, g| {
                    if let Some(this) = weak.upgrade() {
                        let _ = this.receive(target, fd, g, None, 0);
                    }
                }),
                timestamp: Cell::new(0),
                finish_import,
            }
        })
    }
    pub fn set_timestamp(&self, time: u32) {
        self.timestamp.set(time);
    }
    pub fn pending(&self) -> usize {
        self.transfers.borrow().len()
    }
    fn all_transfers(&self) -> usize {
        self.pending().saturating_add((self.other_transfer_count)())
    }
    fn create_window(&self) -> io::Result<Window> {
        let c = self.pump.connection();
        let w = c.generate_id().map_err(io::Error::other)?;
        c.create_window(
            0,
            w,
            self.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(io::Error::other)?;
        Ok(w)
    }
    fn lookup(&self, w: Window) -> Option<Rc<Transfer>> {
        self.transfers.borrow().get(&w).cloned()
    }
    fn register(
        self: &Rc<Self>,
        target: Atom,
        generation: u64,
        payload: Payload,
        done: Option<Completion>,
        time: u32,
    ) -> io::Result<Window> {
        let w = self.create_window()?;
        let timer = Timer::new(&self.ev);
        timer.set_single_shot(true);
        let weak = Rc::downgrade(self);
        timer.on_timeout(move |_| {
            if let Some(this) = weak.upgrade() {
                this.finish(w, false);
            }
        });
        let watch = if let Payload::Data(data) = &payload {
            let weak = Rc::downgrade(self);
            Some(FdWatch::new(
                self.ev.clone(),
                data.borrow().fd(),
                libc::EPOLLOUT as u32,
                Rc::new(move || {
                    if let Some(this) = weak.upgrade() {
                        this.write_pipe(w);
                    }
                }),
            ))
        } else {
            None
        };
        let transfer = Rc::new(Transfer {
            target,
            generation,
            pending: Cell::new(false),
            offset: Cell::new(0),
            payload,
            watch,
            timer,
            done: RefCell::new(done),
        });
        self.transfers.borrow_mut().insert(w, transfer.clone());
        let c = self.pump.connection();
        let result = transfer.timer.start_with(TIMEOUT).and_then(|_| {
            c.convert_selection(
                w,
                self.atoms.selection(self.kind),
                target,
                self.atoms.property,
                time,
            )
            .map_err(io::Error::other)?;
            c.flush().map_err(io::Error::other)
        });
        if result.is_err() {
            self.finish(w, false);
        }
        result.map(|_| w)
    }
    pub fn discover(self: &Rc<Self>, time: u32) -> io::Result<Option<Window>> {
        let Some(ctl) = self.controller.upgrade() else {
            return Ok(None);
        };
        let Some(proxy) = self
            .owner
            .discover(&ctl, &self.receive, self.all_transfers())
        else {
            return Ok(None);
        };
        self.register(
            self.atoms.targets,
            self.owner.generation(),
            Payload::Targets(proxy),
            None,
            time,
        )
        .map(Some)
    }
    pub fn receive(
        self: &Rc<Self>,
        target: Atom,
        fd: OwnedFd,
        generation: u64,
        completion: Option<Completion>,
        time: u32,
    ) -> io::Result<Option<Window>> {
        let Some(ctl) = self.controller.upgrade() else {
            return Ok(None);
        };
        if !self
            .owner
            .can_receive(&ctl, generation, self.all_transfers())
        {
            return Ok(None);
        }
        let Ok(data) = Incoming::new(fd, target) else {
            return Ok(None);
        };
        self.register(
            target,
            generation,
            Payload::Data(RefCell::new(data)),
            completion,
            if time != 0 {
                time
            } else {
                self.timestamp.get()
            },
        )
        .map(Some)
    }
    pub fn cancel_all(&self) {
        loop {
            let Some(w) = self.transfers.borrow().keys().next().copied() else {
                break;
            };
            self.finish(w, false);
        }
    }
    fn finish(&self, w: Window, success: bool) {
        let Some(t) = self.transfers.borrow_mut().remove(&w) else {
            return;
        };
        if let Some(done) = t.done.borrow_mut().take() {
            done(success);
        }
        let c = self.pump.connection();
        let _ = c.destroy_window(w);
        let _ = c.flush();
    }
    fn requested(self: &Rc<Self>, w: Window) {
        let Some(t) = self.lookup(w) else {
            return;
        };
        if t.pending.get() || matches!(&t.payload,Payload::Data(d) if d.borrow().has_data()) {
            return;
        }
        t.pending.set(true);
        let weak = Rc::downgrade(self);
        let property = self.atoms.property;
        let result = self.pump.reply(
            |c| {
                c.get_property(
                    false,
                    w,
                    property,
                    AtomEnum::ANY,
                    t.offset.get(),
                    65_536 / 4,
                )
            },
            move |r| {
                let Some(this) = weak.upgrade() else { return };
                let Some(t) = this.lookup(w) else { return };
                t.pending.set(false);
                let Some(r) = r.filter(|r| r.type_ != x11rb::NONE) else {
                    this.finish(w, false);
                    return;
                };
                if t.timer.start_with(TIMEOUT).is_err() {
                    this.finish(w, false);
                    return;
                }
                match &t.payload {
                    Payload::Targets(source) => {
                        if let Some(ctl) = this.controller.upgrade() {
                            let finish_import = this.finish_import.clone();
                            let _ = resolve_targets(
                                &this.pump,
                                &this.owner,
                                source,
                                &ctl,
                                t.generation,
                                this.atoms,
                                &r,
                                move |replaced| finish_import(replaced),
                            );
                        }
                        // Original finish() after discovering TARGETS acknowledges
                        // no transfer completion; the GetInputFocus reply installs later.
                        this.finish(w, false);
                    }
                    Payload::Data(data) => {
                        let a = data
                            .borrow_mut()
                            .read_property_with(this.atoms, Some(&r), || {
                                let _ = t.timer.start_with(TIMEOUT);
                            });
                        this.apply(w, &t, a);
                    }
                }
            },
        );
        if result.is_err() || self.pump.connection().flush().is_err() {
            self.finish(w, false);
        }
    }
    fn write_pipe(self: &Rc<Self>, w: Window) {
        let Some(t) = self.lookup(w) else {
            return;
        };
        let Payload::Data(data) = &t.payload else {
            return;
        };
        let a = data.borrow_mut().write_pipe_with(|| {
            let _ = t.timer.start_with(TIMEOUT);
        });
        self.apply(w, &t, a);
    }
    fn apply(self: &Rc<Self>, w: Window, t: &Transfer, action: ReadAction) {
        let waiting = matches!(action, ReadAction::WaitWritable);
        if let Some(watch) = &t.watch
            && watch.set_enabled(waiting).is_err()
        {
            self.finish(w, false);
            return;
        }
        match action {
            ReadAction::WaitWritable => {}
            ReadAction::Finish(ok) => self.finish(w, ok),
            ReadAction::ReadProperty { offset } => {
                t.offset.set(offset);
                self.requested(w);
            }
            ReadAction::DeleteProperty => {
                t.offset.set(0);
                let c = self.pump.connection();
                if c.delete_property(w, self.atoms.property).is_err() || c.flush().is_err() {
                    self.finish(w, false);
                }
            }
        }
    }
    pub fn event(self: &Rc<Self>, event: &Event) -> bool {
        match event {
            Event::SelectionNotify(e) => {
                let Some(t) = self.lookup(e.requestor) else {
                    return false;
                };
                if e.selection == self.atoms.selection(self.kind) && e.target == t.target {
                    if e.property == self.atoms.property {
                        self.requested(e.requestor);
                    } else {
                        self.finish(e.requestor, false);
                    }
                }
                true
            }
            Event::PropertyNotify(e) if e.atom == self.atoms.property => {
                let Some(t) = self.lookup(e.window) else {
                    return false;
                };
                if e.state == Property::NEW_VALUE
                    && matches!(&t.payload,Payload::Data(data) if data.borrow().is_incremental())
                {
                    self.requested(e.window);
                }
                true
            }
            Event::DestroyNotify(e) => {
                self.finish(e.window, false);
                false
            }
            _ => false,
        }
    }
}
impl Drop for Requestors {
    fn drop(&mut self) {
        if let Some(ctl) = self.controller.upgrade() {
            self.owner.retire(&ctl);
        }
        self.cancel_all();
    }
}
