// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/{data_source,data_offer,data_device,seat}.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use lawn_toolkit::base::signal::{Signal, Subscription};
use rustix::{
    fs::{OFlags, fcntl_setfl},
    pipe::{PipeFlags, pipe_with},
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    io,
    num::NonZeroU64,
    os::fd::OwnedFd,
    rc::{Rc, Weak},
};

/// Only the reader is nonblocking, including for a source writing all of its
/// selection in one call. All descriptors are close-on-exec and owned.
pub fn create_selection_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let (read, write) = pipe_with(PipeFlags::CLOEXEC)?;
    fcntl_setfl(&read, OFlags::NONBLOCK)?;
    Ok((read, write))
}

/// Protocol adapters implement only their transport-specific callbacks.
/// MIME names are opaque bytes, not normalized MIME types.
pub trait DataSourceDelegate {
    /// Always consumes the descriptor, including when unable to send.
    fn send(&self, mime: &[u8], fd: OwnedFd);
    fn target(&self, _mime: Option<&[u8]>) {}
    fn action(&self, _action: u32) {}
    fn drop_performed(&self) {}
    fn finished(&self) {}
    fn cancelled(&self) {}
}

pub struct DataSource {
    delegate: Rc<dyn DataSourceDelegate>,
    formats: RefCell<Vec<Vec<u8>>>,
    alive: Cell<bool>,
    used: Cell<bool>,
    pub invalidated: Signal<()>,
}
impl DataSource {
    pub fn new(delegate: Rc<dyn DataSourceDelegate>) -> Rc<Self> {
        Rc::new(Self {
            delegate,
            formats: RefCell::default(),
            alive: Cell::new(true),
            used: Cell::new(false),
            invalidated: Signal::default(),
        })
    }
    pub fn offer(&self, mime: impl AsRef<[u8]>) -> bool {
        let mime = mime.as_ref();
        let mut formats = self.formats.borrow_mut();
        if !self.alive() || mime.is_empty() || mime.len() > 1024 || formats.len() >= 128 {
            return false;
        }
        if !formats.iter().any(|format| format == mime) {
            formats.push(mime.to_vec());
        }
        true
    }
    pub fn formats(&self) -> Vec<Vec<u8>> {
        self.formats.borrow().clone()
    }
    pub fn supports(&self, mime: impl AsRef<[u8]>) -> bool {
        self.formats.borrow().iter().any(|f| f == mime.as_ref())
    }
    pub fn alive(&self) -> bool {
        self.alive.get()
    }
    pub fn used(&self) -> bool {
        self.used.get()
    }
    pub fn mark_used(&self) {
        self.used.set(true);
    }
    pub fn invalidate(&self) {
        if self.alive.replace(false) {
            self.invalidated.emit(());
        }
    }
    pub fn cancel(&self) {
        if self.alive() {
            self.invalidate();
            // Rust retains the borrowed source until the callback returns.
            // Its adapter may already have invalidated its transport resource.
            self.delegate.cancelled();
        }
    }
    pub fn send(&self, mime: &[u8], fd: OwnedFd) {
        self.delegate.send(mime, fd);
    }
    pub fn target(&self, mime: Option<&[u8]>) {
        self.delegate.target(mime);
    }
    pub fn action(&self, action: u32) {
        self.delegate.action(action);
    }
    pub fn drop_performed(&self) {
        self.delegate.drop_performed();
    }
    pub fn finished(&self) {
        self.delegate.finished();
    }
}

/// Adapter-owned stable client identity, never used as an address. The
/// adapter is responsible for allocating non-reused IDs for client lifetimes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Recipient(pub NonZeroU64);

#[derive(Clone, Copy)]
struct Serial {
    value: u32,
    sequence: u64,
}

pub struct SelectionController {
    this: Weak<Self>,
    destroying: Cell<bool>,
    isolated: Cell<bool>,
    source: RefCell<Option<Rc<DataSource>>>,
    saved_source: RefCell<Option<Rc<DataSource>>>,
    saved_recipient: Cell<Option<Recipient>>,
    recipient: Cell<Option<Recipient>>,
    generation: Cell<u64>,
    focus_generation: Cell<u64>,
    sequence: Cell<u64>,
    last_accepted: Cell<u64>,
    serials: RefCell<VecDeque<Serial>>,
    source_connection: RefCell<Subscription>,
    pub selection_changed: Signal<()>,
    pub recipient_changed: Signal<()>,
    pub destroyed: Signal<()>,
}
impl SelectionController {
    pub fn new() -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            destroying: Cell::new(false),
            isolated: Cell::new(false),
            source: RefCell::default(),
            saved_source: RefCell::default(),
            saved_recipient: Cell::new(None),
            recipient: Cell::new(None),
            generation: Cell::new(0),
            focus_generation: Cell::new(0),
            sequence: Cell::new(0),
            last_accepted: Cell::new(0),
            serials: RefCell::default(),
            source_connection: RefCell::default(),
            selection_changed: Signal::default(),
            recipient_changed: Signal::default(),
            destroyed: Signal::default(),
        })
    }
    pub fn source(&self) -> Option<Rc<DataSource>> {
        self.source.borrow().clone()
    }
    pub fn generation(&self) -> u64 {
        self.generation.get()
    }
    pub fn focus_generation(&self) -> u64 {
        self.focus_generation.get()
    }
    pub fn recipient(&self) -> Option<Recipient> {
        self.recipient.get()
    }
    pub fn is_isolated(&self) -> bool {
        self.isolated.get()
    }
    fn advance_generation(&self) -> u64 {
        let next = self
            .generation
            .get()
            .checked_add(1)
            .expect("selection generation exhaustion");
        self.generation.set(next);
        next
    }
    pub fn set_recipient(&self, recipient: Option<Recipient>) {
        if self.destroying.get() || self.recipient.replace(recipient) == recipient {
            return;
        }
        self.focus_generation.set(
            self.focus_generation
                .get()
                .checked_add(1)
                .expect("focus generation exhaustion"),
        );
        self.serials.borrow_mut().clear();
        self.recipient_changed.emit(());
    }
    /// Records only serials delivered to a client during its current focus.
    pub fn record_serial(&self, recipient: Recipient, serial: u32) {
        if self.destroying.get() || self.recipient() != Some(recipient) {
            return;
        }
        let sequence = self
            .sequence
            .get()
            .checked_add(1)
            .expect("serial sequence exhaustion");
        self.sequence.set(sequence);
        let mut serials = self.serials.borrow_mut();
        serials.push_back(Serial {
            value: serial,
            sequence,
        });
        if serials.len() > 256 {
            serials.pop_front();
        }
    }
    pub fn authorize(&self, recipient: Recipient, serial: u32) -> bool {
        self.authorize_for(recipient, serial, self)
    }
    /// Ordering is tracked separately by each selection (regular/primary),
    /// while the authoritative serial history belongs to the regular one.
    pub fn authorize_for(&self, recipient: Recipient, serial: u32, selection: &Self) -> bool {
        if self.destroying.get()
            || selection.destroying.get()
            || self.is_isolated()
            || selection.is_isolated()
            || self.recipient() != Some(recipient)
        {
            return false;
        }
        let serials = self.serials.borrow();
        let Some(entry) = serials.iter().rev().find(|entry| entry.value == serial) else {
            return false;
        };
        if entry.sequence < selection.last_accepted.get() {
            return false;
        }
        selection.last_accepted.set(entry.sequence);
        true
    }
    fn connect_source(&self, source: &Rc<DataSource>) {
        let controller = self.this.clone();
        let expected = Rc::downgrade(source);
        *self.source_connection.borrow_mut() = source.invalidated.connect(move |_| {
            if let (Some(controller), Some(expected)) = (controller.upgrade(), expected.upgrade()) {
                controller.source_destroyed(&expected);
            }
        });
    }
    pub fn set_isolated(&self, isolated: bool) {
        if self.destroying.get() || self.isolated.replace(isolated) == isolated {
            return;
        }
        if isolated {
            // Preserve the unlocked session source, without cancelling it.
            self.source_connection.borrow_mut().reset();
            *self.saved_source.borrow_mut() = self.source.borrow_mut().take();
            self.saved_recipient.set(self.recipient());
            self.advance_generation();
            self.set_recipient(None);
            self.selection_changed.emit(());
            return;
        }
        let restored = self.saved_source.borrow_mut().take().filter(|s| s.alive());
        let recipient = self.saved_recipient.take();
        *self.source.borrow_mut() = restored.clone();
        if let Some(source) = restored {
            self.connect_source(&source);
        }
        self.advance_generation();
        self.set_recipient(recipient);
        self.selection_changed.emit(());
    }
    pub fn set_source(&self, source: Option<Rc<DataSource>>) -> bool {
        if self.is_isolated()
            || self.destroying.get()
            || source
                .as_ref()
                .is_some_and(|source| !source.alive() || source.used())
        {
            return false;
        }
        self.source_connection.borrow_mut().reset();
        let previous = self.source.replace(source.clone());
        let generation = self.advance_generation();
        if let Some(source) = source {
            source.mark_used();
            self.connect_source(&source);
        }
        if let Some(previous) = previous {
            previous.cancel();
        }
        // Cancellation and selection notification may synchronously replace the
        // source or tear down the controller. Never report stale success.
        if self.destroying.get() || self.generation() != generation {
            return false;
        }
        self.selection_changed.emit(());
        !self.destroying.get() && self.generation() == generation
    }
    pub fn source_destroyed(&self, expected: &Rc<DataSource>) {
        if self
            .source()
            .is_some_and(|source| Rc::ptr_eq(&source, expected))
        {
            self.set_source(None);
        }
    }
    /// Logical destruction. Unlike a C++ delete-this, it can run during a
    /// callback without freeing storage that is currently borrowed on stack.
    pub fn shutdown(&self) {
        if self.destroying.replace(true) {
            return;
        }
        self.source_connection.borrow_mut().reset();
        let previous = self.source.borrow_mut().take();
        if let Some(previous) = previous {
            previous.cancel();
        }
        self.destroyed.emit(());
        self.saved_source.borrow_mut().take();
    }
}
impl Drop for SelectionController {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// An offer's delivery eligibility is irrevocably tied to both the selection
/// generation and the focus generation at creation.
pub struct DataOffer {
    eligible: Cell<bool>,
    controller: Weak<SelectionController>,
    source: Weak<DataSource>,
    formats: Vec<Vec<u8>>,
    generation: u64,
    focus_generation: u64,
    _selection_changed: Subscription,
    _recipient_changed: Subscription,
}
impl DataOffer {
    pub fn new(controller: &Rc<SelectionController>) -> Rc<Self> {
        let source = controller.source();
        Rc::new_cyclic(|this: &Weak<Self>| {
            let connect = |signal: &Signal<()>| {
                let weak = this.clone();
                signal.connect(move |_| {
                    if let Some(offer) = weak.upgrade() {
                        if !offer.valid() {
                            offer.invalidate();
                        }
                    }
                })
            };
            Self {
                eligible: Cell::new(true),
                controller: Rc::downgrade(controller),
                source: source.as_ref().map(Rc::downgrade).unwrap_or_default(),
                formats: source.as_ref().map(|s| s.formats()).unwrap_or_default(),
                generation: controller.generation(),
                focus_generation: controller.focus_generation(),
                _selection_changed: connect(&controller.selection_changed),
                _recipient_changed: connect(&controller.recipient_changed),
            }
        })
    }
    pub fn invalidate(&self) {
        self.eligible.set(false);
    }
    pub fn valid(&self) -> bool {
        self.eligible.get()
            && self.controller.upgrade().is_some_and(|c| {
                !c.destroying.get()
                    && c.recipient().is_some()
                    && c.generation() == self.generation
                    && c.focus_generation() == self.focus_generation
            })
            && self.source.upgrade().is_some_and(|s| s.alive())
    }
    pub fn formats(&self) -> &[Vec<u8>] {
        &self.formats
    }
    pub fn receive(&self, mime: impl AsRef<[u8]>, fd: OwnedFd) {
        let mime = mime.as_ref();
        let source = self.source.upgrade();
        if self.valid() && self.formats.iter().any(|f| f == mime) {
            if let Some(source) = source {
                source.send(mime, fd);
            }
        }
        // fd closes automatically on every refused receive.
    }
}
