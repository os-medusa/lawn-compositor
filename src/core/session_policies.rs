// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source CompositorShell secure-scanout and GPU sleep session observers.
use crate::{
    backend::drm::amdgpu_boost::AmdgpuBoost,
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

/// The source DisplayRuntime supplies these operations. Its full HDR and
/// all-output transaction implementation is not yet part of this interface.
pub trait SecurePresentationRuntime {
    fn set_secure_scanout(&self, secure: bool);
    fn withdraw_secure_presentation(&self);
    /// Session admission is only one input to a native head's own VRR
    /// policy, not an accepted KMS mode or an instruction to enable it.
    fn set_vrr_session_allowed(&self, _allowed: bool) {}
}

pub struct SecureScanoutPolicy {
    session: Weak<SessionController>,
    observer: Cell<Option<SessionObserverId>>,
    runtime: RefCell<Option<Weak<dyn SecurePresentationRuntime>>>,
    blocked: Cell<bool>,
}
impl SecureScanoutPolicy {
    pub fn new(session: &Rc<SessionController>) -> Rc<Self> {
        let this = Rc::new(Self {
            session: Rc::downgrade(session),
            observer: Cell::new(None),
            runtime: RefCell::default(),
            blocked: Cell::new(false),
        });
        let observer: Rc<dyn SessionObserver> = this.clone();
        this.observer.set(Some(session.add_observer(&observer)));
        this
    }
    fn vrr_session_allowed(&self) -> bool {
        self.session
            .upgrade()
            .is_some_and(|session| session.allows_supervised_shell())
    }
    fn sync_vrr_session(&self) {
        let runtime = self.runtime.borrow().as_ref().and_then(Weak::upgrade);
        if let Some(runtime) = runtime {
            runtime.set_vrr_session_allowed(self.vrr_session_allowed());
        }
    }
    pub fn set_runtime(&self, runtime: Option<&Rc<dyn SecurePresentationRuntime>>) {
        let old = self
            .runtime
            .replace(runtime.map(Rc::downgrade))
            .and_then(|old| old.upgrade());
        if let Some(old) = old
            && runtime.is_none_or(|next| !Rc::ptr_eq(&old, next))
        {
            old.set_vrr_session_allowed(false);
        }
        if let Some(runtime) = runtime {
            // add_observer seeds state, but not the already-current sleep
            // and seat flags. Never assume an initially awake/active seat.
            if !self.vrr_session_allowed() {
                runtime.set_vrr_session_allowed(false);
            }
            runtime.set_secure_scanout(self.blocked.get());
            runtime.set_vrr_session_allowed(self.vrr_session_allowed());
        }
    }
}
impl SessionObserver for SecureScanoutPolicy {
    fn on_session_state_changed(&self, state: SessionState) {
        self.blocked.set(state.is_blocked());
        let runtime = self.runtime.borrow().as_ref().and_then(Weak::upgrade);
        if let Some(runtime) = runtime {
            // Close every native gate before the secure callback can
            // service a draw on one of those heads. Only the current live
            // session may grant admission again after source callbacks.
            if !self.vrr_session_allowed() {
                runtime.set_vrr_session_allowed(false);
            }
            runtime.set_secure_scanout(state.is_blocked());
            // Locking and Unlocking are distinct secure phases. A frame
            // drawn for the prior phase must not end this transition.
            if matches!(
                state,
                SessionState::Locking | SessionState::Locked | SessionState::Unlocking
            ) {
                runtime.withdraw_secure_presentation();
            }
            runtime.set_vrr_session_allowed(self.vrr_session_allowed());
        }
    }
    fn on_session_sleeping_changed(&self, _: bool) {
        // SleepLock publishes this edge before requesting the secure lock,
        // including monitor-only mode with no trusted lock owner.
        self.sync_vrr_session();
    }
    fn on_session_seat_active_changed(&self, _: bool) {
        self.sync_vrr_session();
    }
    fn on_auth_ui_presentation_changed(&self, presented: bool) {
        if !presented && self.blocked.get() {
            if let Some(runtime) = self.runtime.borrow().as_ref().and_then(Weak::upgrade) {
                // An old prompt/identity's pending flip cannot reopen the
                // credential gate; force a newly rendered secure image.
                runtime.withdraw_secure_presentation();
            }
        }
    }
}
impl Drop for SecureScanoutPolicy {
    fn drop(&mut self) {
        if let Some(runtime) = self
            .runtime
            .get_mut()
            .take()
            .and_then(|owner| owner.upgrade())
        {
            runtime.set_vrr_session_allowed(false);
        }
        if let Some((session, observer)) = self.session.upgrade().zip(self.observer.take()) {
            session.remove_observer(observer);
        }
    }
}

/// Source DrmBackend::setSleeping forwards to its optional AMDGPU boost.
pub struct GpuSleepPolicy {
    session: Weak<SessionController>,
    observer: Cell<Option<SessionObserverId>>,
    boost: RefCell<Weak<AmdgpuBoost>>,
}
impl GpuSleepPolicy {
    pub fn new(session: &Rc<SessionController>) -> Rc<Self> {
        let this = Rc::new(Self {
            session: Rc::downgrade(session),
            observer: Cell::new(None),
            boost: RefCell::default(),
        });
        let observer: Rc<dyn SessionObserver> = this.clone();
        this.observer.set(Some(session.add_observer(&observer)));
        this
    }
    pub fn set_boost(&self, boost: Option<&Rc<AmdgpuBoost>>) {
        self.boost
            .replace(boost.map_or_else(Weak::new, Rc::downgrade));
        if let Some(boost) = boost {
            // An unavailable session is never a performance authorization.
            boost.set_blocked(
                self.session
                    .upgrade()
                    .is_none_or(|session| session.is_blocked()),
            );
        }
    }
}
impl SessionObserver for GpuSleepPolicy {
    fn on_session_state_changed(&self, state: SessionState) {
        if let Some(boost) = self.boost.borrow().upgrade() {
            boost.set_blocked(state.is_blocked());
        }
    }
    fn on_session_sleeping_changed(&self, sleeping: bool) {
        let boost = self.boost.borrow().upgrade();
        if let Some(boost) = boost {
            boost.set_sleeping(sleeping);
        }
    }
}
impl Drop for GpuSleepPolicy {
    fn drop(&mut self) {
        if let Some((session, observer)) = self.session.upgrade().zip(self.observer.take()) {
            session.remove_observer(observer);
        }
    }
}
