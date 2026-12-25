// SPDX-License-Identifier: BSD-3-Clause
//! Bounded child polling only while the owned PAM helper is outstanding.
use super::{PamBackend, PamHelper};
use crate::auth::{
    auth_backend::{AuthBackend, BackendEvent},
    secret::Secret,
};
use lawn_toolkit::base::{event_loop::EventLoop, signal::Subscription, timer::Timer};
use std::{
    rc::Rc,
    time::{Duration, Instant},
};

pub struct PamLoopBackend {
    backend: PamBackend,
    timer: Rc<Timer>,
}
impl PamLoopBackend {
    pub fn new(ev: &Rc<EventLoop>, helper: Box<dyn PamHelper>) -> Rc<Self> {
        let this = Rc::new(Self {
            backend: PamBackend::new(helper),
            timer: Timer::new(ev),
        });
        this.timer.set_single_shot(true);
        let weak = Rc::downgrade(&this);
        this.timer.on_timeout(move |_| {
            if let Some(this) = weak.upgrade() {
                this.backend.dispatch(Instant::now());
                this.arm();
            }
        });
        this
    }
    fn arm(&self) {
        self.timer.stop();
        if let Some(deadline) = self.backend.next_deadline() {
            let delay = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(25));
            if self.timer.start_with(delay).is_err() {
                self.backend.unavailable();
            }
        }
    }
}
impl AuthBackend for PamLoopBackend {
    fn subscribe(&self, callback: Box<dyn Fn(BackendEvent)>) -> Subscription {
        self.backend.subscribe(callback)
    }
    fn default_user_name(&self) -> String {
        self.backend.default_user_name()
    }
    fn start(&self) {
        self.backend.start();
    }
    fn authenticate(&self, user: &str, secret: Secret) {
        self.backend.authenticate(user, secret);
        self.arm();
    }
    fn reset(&self) {
        self.timer.stop();
        self.backend.reset();
    }
    fn accept(&self) {
        self.timer.stop();
        self.backend.accept();
    }
}
impl Drop for PamLoopBackend {
    fn drop(&mut self) {
        self.timer.stop();
        self.backend.reset();
    }
}
