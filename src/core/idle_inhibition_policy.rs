// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! CompositorShell::IdleInhibitionPolicy. Client counts survive session
//! transitions but never keep a blocked session's screen on.
use crate::{
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
    wayland::idle_inhibition::IdleInhibition,
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

pub struct IdleInhibitionPolicy {
    session: Weak<SessionController>,
    observer: Cell<Option<SessionObserverId>>,
    inhibition: RefCell<Option<Weak<IdleInhibition>>>,
    blocked: Cell<bool>,
}
impl IdleInhibitionPolicy {
    pub fn new(session: &Rc<SessionController>) -> Rc<Self> {
        let this = Rc::new(Self {
            session: Rc::downgrade(session),
            observer: Cell::new(None),
            inhibition: RefCell::default(),
            blocked: Cell::new(false),
        });
        let observer: Rc<dyn SessionObserver> = this.clone();
        this.observer.set(Some(session.add_observer(&observer)));
        this
    }
    pub fn set_inhibition(&self, inhibition: Option<&Rc<IdleInhibition>>) {
        self.inhibition.replace(inhibition.map(Rc::downgrade));
        if let Some(inhibition) = inhibition {
            inhibition.set_ignored(self.blocked.get());
        }
    }
}
impl SessionObserver for IdleInhibitionPolicy {
    fn on_session_state_changed(&self, state: SessionState) {
        self.blocked.set(state.is_blocked());
        let inhibition = self.inhibition.borrow().as_ref().and_then(Weak::upgrade);
        if let Some(inhibition) = inhibition {
            inhibition.set_ignored(self.blocked.get());
        }
    }
}
impl Drop for IdleInhibitionPolicy {
    fn drop(&mut self) {
        if let Some((session, observer)) = self.session.upgrade().zip(self.observer.take()) {
            session.remove_observer(observer);
        }
    }
}
