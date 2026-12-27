// Copyright 2017 The ChromiumOS Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.sommelier file.
// Upstream: chromiumos/platform2/vm_tools/sommelier/sommelier.cc (selection handlers)
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Native SelectionBridge: atom startup, XFixes ownership, controller changes
//! and routing to the original import, export and clipboard-manager handlers.
use super::{
    selection_bridge::{ATOM_NAMES, Atoms, Kind, OwnerAction, OwnerReply, OwnerState},
    selection_exports::Exports,
    selection_requests::Requestors,
    selection_save::SaveManager,
    xwm_replies::ReplyPump,
};
use crate::clipboard::selection::SelectionController;
use lawn_toolkit::base::{event_loop::EventLoop, signal::Subscription};
use std::{
    cell::{Cell, RefCell},
    io,
    os::fd::OwnedFd,
    rc::{Rc, Weak},
};
use x11rb::{
    connection::Connection,
    errors::ConnectionError,
    protocol::{
        Event,
        xproto::{Atom, ConnectionExt as _, CreateWindowAux, EventMask, Window, WindowClass},
    },
};

struct Running {
    atoms: Atoms,
    window: Window,
    requests: Rc<Requestors>,
    exports: Rc<Exports>,
    save: Option<Rc<SaveManager>>,
    subscription: RefCell<Subscription>,
}
pub struct SelectionBridge {
    pump: Rc<ReplyPump>,
    ev: Rc<EventLoop>,
    root: Window,
    kind: Kind,
    controller: Weak<SelectionController>,
    owner: Rc<OwnerState>,
    running: RefCell<Option<Rc<Running>>>,
    timestamp: Cell<u32>,
    pub owner_changed: RefCell<Option<Rc<dyn Fn(Window)>>>,
    pub acquired: RefCell<Option<Rc<dyn Fn()>>>,
}
impl SelectionBridge {
    pub fn new(
        pump: Rc<ReplyPump>,
        ev: Rc<EventLoop>,
        root: Window,
        kind: Kind,
        ctl: &Rc<SelectionController>,
    ) -> Rc<Self> {
        Rc::new(Self {
            pump,
            ev,
            root,
            kind,
            controller: Rc::downgrade(ctl),
            owner: Rc::new(OwnerState::default()),
            running: Default::default(),
            timestamp: Cell::new(0),
            owner_changed: Default::default(),
            acquired: Default::default(),
        })
    }
    pub fn window(&self) -> Window {
        self.running.borrow().as_ref().map_or(0, |r| r.window)
    }
    pub fn timestamp(&self) -> u32 {
        self.timestamp.get()
    }
    pub fn generation(&self) -> u64 {
        self.owner.generation()
    }
    pub fn start(self: &Rc<Self>) -> Result<(), ConnectionError> {
        let replies = Rc::new(RefCell::new([None; 10]));
        for (i, name) in ATOM_NAMES.iter().copied().enumerate() {
            let out = replies.clone();
            self.pump.reply(
                move |c| c.intern_atom(false, name),
                move |r| {
                    if let Some(r) = r {
                        out.borrow_mut()[i] = Some(r.atom);
                    }
                },
            )?;
            self.pump.connection().flush()?;
        }
        let weak = Rc::downgrade(self);
        self.pump.reply(
            |c| c.get_input_focus(),
            move |r| {
                let Some(this) = weak.upgrade() else { return };
                if r.is_none() || replies.borrow().iter().any(Option::is_none) {
                    return;
                }
                if let Some(ctl) = this.controller.upgrade() {
                    let ids = (*replies.borrow()).map(Option::unwrap);
                    let _ = this.install(Atoms::from_replies(ids), &ctl);
                }
            },
        )?;
        self.pump.connection().flush()
    }
    fn install(self: &Rc<Self>, atoms: Atoms, ctl: &Rc<SelectionController>) -> io::Result<()> {
        let c = self.pump.connection();
        let window = c.generate_id().map_err(io::Error::other)?;
        c.create_window(
            0,
            window,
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
        if let Err(e) = atoms.select_input(c, self.kind, window) {
            let _ = c.destroy_window(window);
            return Err(io::Error::other(e));
        }
        let exports_slot = Rc::new(RefCell::new(Weak::<Exports>::new()));
        let save_slot = Rc::new(RefCell::new(Weak::<SaveManager>::new()));
        let slot = exports_slot.clone();
        let s = save_slot.clone();
        let bridge = Rc::downgrade(self);
        let requests = Requestors::new(
            self.pump.clone(),
            self.owner.clone(),
            ctl,
            self.ev.clone(),
            self.root,
            atoms,
            self.kind,
            Rc::new(move || slot.borrow().upgrade().map_or(0, |e| e.pending())),
            Rc::new(move |replaced| {
                if replaced {
                    if let Some(this) = bridge.upgrade() {
                        // The normal changed path re-reads the exact current
                        // native source and session state. Do not emit another
                        // Seat signal or continue saving the rejected proxy.
                        let _ = this.changed();
                    }
                } else if let Some(save) = s.borrow().upgrade() {
                    save.save_next();
                }
            }),
        );
        let other = Rc::downgrade(&requests);
        let exports = Exports::new(
            self.ev.clone(),
            self.pump.clone(),
            ctl,
            self.owner.clone(),
            atoms,
            self.kind,
            window,
            Rc::new(move || other.upgrade().map_or(0, |r| r.pending())),
        );
        *exports_slot.borrow_mut() = Rc::downgrade(&exports);
        let save = (self.kind == Kind::Clipboard).then(|| {
            SaveManager::new(
                self.pump.clone(),
                self.ev.clone(),
                self.owner.clone(),
                ctl,
                requests.clone(),
                atoms,
                window,
            )
        });
        if let Some(save) = save.as_ref() {
            *save_slot.borrow_mut() = Rc::downgrade(save);
        }
        let weak = Rc::downgrade(self);
        let subscription = ctl.selection_changed.connect(move |_| {
            if let Some(this) = weak.upgrade() {
                let _ = this.changed();
            }
        });
        *self.running.borrow_mut() = Some(Rc::new(Running {
            atoms,
            window,
            requests,
            exports,
            save,
            subscription: RefCell::new(subscription),
        }));
        self.changed().map_err(io::Error::other)?;
        c.flush().map_err(io::Error::other)
    }
    pub fn receive(
        &self,
        target: Atom,
        fd: OwnedFd,
        generation: u64,
        completion: Option<Box<dyn FnOnce(bool)>>,
        time: u32,
    ) -> io::Result<Option<Window>> {
        let Some(r) = self.running.borrow().clone() else {
            return Ok(None);
        };
        r.requests.receive(target, fd, generation, completion, time)
    }
    fn changed(self: &Rc<Self>) -> Result<(), ConnectionError> {
        let Some(r) = self.running.borrow().clone() else {
            return Ok(());
        };
        let Some(ctl) = self.controller.upgrade() else {
            return Ok(());
        };
        let action = self.owner.changed(&ctl, |isolated| {
            r.exports.targets.borrow_mut().clear();
            if isolated {
                if let Some(save) = &r.save {
                    save.finish(false);
                }
                r.requests.cancel_all();
                r.exports.cancel_all();
            } else if let Some(save) = &r.save
                && !save.installing_for(ctl.source().as_ref())
            {
                save.finish(false);
            }
        });
        let selection = r.atoms.selection(self.kind);
        match action {
            OwnerAction::Nothing => Ok(()),
            OwnerAction::QueryOwner {
                generation,
                unblocked,
            } => {
                let weak = Rc::downgrade(self);
                self.pump.reply(
                    |c| c.get_selection_owner(selection),
                    move |reply| {
                        let Some(this) = weak.upgrade() else { return };
                        let Some(r) = this.running.borrow().clone() else {
                            return;
                        };
                        match this.owner.queried_owner(
                            generation,
                            unblocked,
                            reply.map(|p| p.owner),
                            r.window,
                        ) {
                            OwnerReply::Nothing => {}
                            OwnerReply::ClearOwnSelection => {
                                let c = this.pump.connection();
                                let _ = c.set_selection_owner(
                                    x11rb::NONE,
                                    selection,
                                    this.timestamp.get(),
                                );
                            }
                            OwnerReply::Discover => {
                                let _ = r.requests.discover(x11rb::CURRENT_TIME);
                            }
                        }
                    },
                )?;
                self.pump.connection().flush()
            }
            OwnerAction::Export { generation, source } => {
                for mime in source.formats() {
                    let weak = Rc::downgrade(self);
                    let bytes = mime.clone();
                    self.pump.reply(
                        |c| c.intern_atom(false, &bytes),
                        move |reply| {
                            if let Some(this) = weak.upgrade()
                                && generation == this.generation()
                                && let Some(r) = this.running.borrow().as_ref()
                                && let Some(reply) = reply
                            {
                                r.exports.targets.borrow_mut().insert(reply.atom, mime);
                            }
                        },
                    )?;
                    self.pump.connection().flush()?;
                }
                let weak = Rc::downgrade(self);
                self.pump.reply(
                    |c| c.get_input_focus(),
                    move |reply| {
                        let Some(this) = weak.upgrade() else { return };
                        if reply.is_none() || generation != this.generation() || !source.alive() {
                            return;
                        }
                        let Some(r) = this.running.borrow().clone() else {
                            return;
                        };
                        r.atoms
                            .export_text_aliases(&source, &mut r.exports.targets.borrow_mut());
                        let c = this.pump.connection();
                        let owned = c
                            .set_selection_owner(r.window, selection, x11rb::CURRENT_TIME)
                            .is_ok()
                            && c.flush().is_ok();
                        if let Some(save) = &r.save {
                            save.installation_finished(&source, owned);
                        }
                    },
                )?;
                self.pump.connection().flush()
            }
        }
    }
    pub fn event(self: &Rc<Self>, event: &Event) -> Result<bool, ConnectionError> {
        let Some(r) = self.running.borrow().clone() else {
            return Ok(false);
        };
        match event {
            Event::XfixesSelectionNotify(e) if e.response_type & 0x80 == 0 => {
                if self.kind == Kind::Clipboard && e.selection == r.atoms.clipboard_manager {
                    if e.owner == r.window
                        && let Some(save) = &r.save
                    {
                        save.set_timestamp(e.selection_timestamp);
                    }
                    return Ok(true);
                }
                if e.selection != r.atoms.selection(self.kind) {
                    return Ok(false);
                }
                self.timestamp.set(e.selection_timestamp);
                r.requests.set_timestamp(e.selection_timestamp);
                r.exports.set_timestamp(e.selection_timestamp);
                let Some(ctl) = self.controller.upgrade().filter(|c| !c.is_isolated()) else {
                    return Ok(true);
                };
                if e.owner == r.window {
                    let cb = self.acquired.borrow().clone();
                    if let Some(cb) = cb {
                        cb();
                    }
                    return Ok(true);
                }
                if self.kind == Kind::Dnd {
                    self.owner.advance();
                    let cb = self.owner_changed.borrow().clone();
                    if let Some(cb) = cb {
                        cb(e.owner);
                    }
                    return Ok(true);
                }
                if e.owner == x11rb::NONE {
                    self.owner.owner_gone(&ctl);
                } else {
                    // The foreign owner has replaced our export. Do not serve
                    // old MIME targets while its TARGETS reply is pending.
                    r.exports.targets.borrow_mut().clear();
                    let _ = r.requests.discover(e.selection_timestamp);
                }
                Ok(true)
            }
            Event::SelectionRequest(req) if req.owner == r.window => {
                if let Some(save) = &r.save
                    && save.request(*req)?
                {
                    return Ok(true);
                }
                r.exports.request(*req)
            }
            _ => {
                if r.requests.event(event) {
                    Ok(true)
                } else {
                    r.exports.event(event)
                }
            }
        }
    }
}
impl SelectionBridge {
    // XDND tears down its selection (including all transfers) before its
    // public proxy window, while the controller is still alive.
    pub(super) fn stop(&self) {
        let running = self.running.borrow_mut().take();
        if let Some(r) = running {
            if let Some(save) = &r.save {
                save.finish(false);
            }
            r.subscription.borrow_mut().reset();
            if let Some(ctl) = self.controller.upgrade() {
                self.owner.retire(&ctl);
            }
            r.requests.cancel_all();
            r.exports.cancel_all();
            let c = self.pump.connection();
            let _ = c.destroy_window(r.window);
        }
    }
}

impl Drop for SelectionBridge {
    fn drop(&mut self) {
        self.stop();
    }
}
