// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/{drag_drop_operation,data_device}.cc
//           chromium/src/ash/drag_drop/drag_drop_controller.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use crate::clipboard::selection::DataSource;
use lawn_toolkit::base::signal::Signal;
use std::{
    cell::{Cell, RefCell},
    os::fd::OwnedFd,
    rc::Rc,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragOfferState {
    Hover,
    Dropped,
    Finished,
    Cancelled,
}

/// One destination offer with the source's action and MIME contract.
/// Protocol adapter validates version/action arguments before forwarding.
pub struct DragOffer {
    source: Option<Rc<DataSource>>,
    formats: Vec<Vec<u8>>,
    state: Cell<DragOfferState>,
    source_actions: u32,
    actions: Cell<u32>,
    preferred: Cell<u32>,
    modifier: Cell<u32>,
    action: Cell<u32>,
    legacy: bool,
    mime: RefCell<Vec<u8>>,
    delivering_drop: Cell<bool>,
    finish_deferred: Cell<bool>,
    pub feedback_changed: Signal<()>,
    pub action_changed: Signal<u32>,
}
impl DragOffer {
    pub fn new(source: Option<Rc<DataSource>>, source_actions: u32, legacy: bool) -> Rc<Self> {
        let formats = source.as_ref().map(|s| s.formats()).unwrap_or_default();
        let offer = Rc::new(Self {
            source,
            formats,
            state: Cell::new(DragOfferState::Hover),
            source_actions,
            actions: Cell::new(if legacy { 1 } else { 0 }),
            preferred: Cell::new(0),
            modifier: Cell::new(0),
            action: Cell::new(0),
            legacy,
            mime: RefCell::default(),
            delivering_drop: Cell::new(false),
            finish_deferred: Cell::new(false),
            feedback_changed: Signal::default(),
            action_changed: Signal::default(),
        });
        offer.negotiate();
        offer
    }
    pub fn action(&self) -> u32 {
        self.action.get()
    }
    pub fn accepted_mime(&self) -> Vec<u8> {
        self.mime.borrow().clone()
    }
    pub fn source_actions(&self) -> u32 {
        self.source_actions
    }
    pub fn state(&self) -> DragOfferState {
        self.state.get()
    }
    pub fn formats(&self) -> &[Vec<u8>] {
        &self.formats
    }
    pub fn legacy(&self) -> bool {
        self.legacy
    }
    pub fn source(&self) -> Option<&Rc<DataSource>> {
        self.source.as_ref()
    }
    pub fn accept(&self, mime: Option<&[u8]>) {
        if !matches!(
            self.state(),
            DragOfferState::Hover | DragOfferState::Dropped
        ) {
            return;
        }
        let accepted = mime.filter(|mime| self.formats.iter().any(|f| f == mime));
        *self.mime.borrow_mut() = accepted.unwrap_or_default().to_vec();
        if self.state() == DragOfferState::Dropped {
            if let Some(source) = self.source().filter(|s| s.alive()) {
                source.target(accepted.filter(|m| !m.is_empty()));
            }
        }
        self.feedback_changed.emit(());
    }
    pub fn set_actions(&self, actions: u32, preferred: u32) {
        if self.state() != DragOfferState::Hover
            && !(self.state() == DragOfferState::Dropped && self.action() == 4)
        {
            return;
        }
        self.actions.set(actions);
        self.preferred.set(preferred);
        if self.state() == DragOfferState::Dropped {
            self.modifier.set(0);
        }
        self.negotiate();
        if self.state() == DragOfferState::Dropped {
            if let Some(source) = self.source().filter(|s| s.alive()) {
                source.action(self.action());
            }
        }
    }
    pub fn set_modifier_action(&self, action: u32) {
        if self.state() == DragOfferState::Hover {
            self.modifier.set(action);
            self.negotiate();
        }
    }
    fn negotiate(&self) {
        let available = self.source_actions & self.actions.get();
        let action = if available & self.modifier.get() != 0 {
            self.modifier.get()
        } else if available & self.preferred.get() != 0 {
            self.preferred.get()
        } else {
            available & available.wrapping_neg()
        };
        if self.action.replace(action) != action {
            self.action_changed.emit(action);
        }
        self.feedback_changed.emit(());
    }
    pub fn can_drop(&self) -> bool {
        self.state() == DragOfferState::Hover
            && self
                .source()
                .is_none_or(|s| s.alive() && !self.mime.borrow().is_empty() && self.action() != 0)
    }
    /// Deliver the destination drop before reporting it to the source.
    /// A compositor destination may finish synchronously inside delivery.
    pub fn perform_drop(&self, notify_destination: impl FnOnce()) -> bool {
        if !self.can_drop() {
            return false;
        }
        self.state.set(DragOfferState::Dropped);
        self.delivering_drop.set(true);
        notify_destination();
        self.delivering_drop.set(false);
        if let Some(source) = self.source().filter(|s| s.alive()) {
            if self.state() != DragOfferState::Cancelled {
                source.drop_performed();
            }
        }
        if self.finish_deferred.replace(false) {
            if let Some(source) = self.source().filter(|s| s.alive()) {
                source.finished();
                source.invalidate();
            }
        }
        true
    }
    pub fn receive(&self, mime: impl AsRef<[u8]>, fd: OwnedFd) {
        let mime = mime.as_ref();
        if matches!(
            self.state(),
            DragOfferState::Hover | DragOfferState::Dropped
        ) && self.formats.iter().any(|f| f == mime)
        {
            if let Some(source) = self.source().filter(|s| s.alive()) {
                source.send(mime, fd);
            }
        }
    }
    pub fn finish(&self) -> bool {
        if self.state() != DragOfferState::Dropped
            || self.source().is_none()
            || self.mime.borrow().is_empty()
            || self.action() == 0
            || self.action() == 4
        {
            return false;
        }
        self.state.set(DragOfferState::Finished);
        if self.delivering_drop.get() {
            self.finish_deferred.set(true);
            return true;
        }
        if let Some(source) = self.source().filter(|s| s.alive()) {
            source.finished();
            source.invalidate();
        }
        true
    }
    pub fn invalidate(&self) {
        if matches!(
            self.state(),
            DragOfferState::Cancelled | DragOfferState::Finished
        ) {
            return;
        }
        let dropped = self.state.replace(DragOfferState::Cancelled) == DragOfferState::Dropped;
        self.feedback_changed.emit(());
        if dropped {
            if let Some(source) = self.source() {
                source.cancel();
            }
        }
    }
}
impl Drop for DragOffer {
    fn drop(&mut self) {
        if self.state() == DragOfferState::Dropped {
            if let Some(source) = self.source() {
                if self.legacy {
                    self.state.set(DragOfferState::Finished);
                    source.finished();
                    source.invalidate();
                } else {
                    self.state.set(DragOfferState::Cancelled);
                    source.cancel();
                }
            }
        }
    }
}
