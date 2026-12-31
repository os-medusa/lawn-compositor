use super::{
    session_controller::{SessionController, SessionObserverId},
    session_state::{SessionObserver, SessionState},
};
use crate::ipc::local_dispatch::{LocalEndpoint, LocalProxy};
use lawn_toolkit::base::{
    dbus::{Connection, Match, PendingCall, Proxy},
    event_loop::EventLoop,
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    os::fd::OwnedFd,
    rc::Rc,
};

pub(super) const SERVICE: &str = "org.freedesktop.login1";
pub(super) const PATH: &str = "/org/freedesktop/login1";
pub(super) const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION_PATH: &str = "/org/freedesktop/login1/session/auto";
const SESSION_INTERFACE: &str = "org.freedesktop.login1.Session";
/// logind's delay fd may be dropped only after the controller's presentation
/// barrier, never merely because request_lock() accepted the request.
pub struct SleepLock {
    session: Rc<SessionController>,
    observer: Cell<Option<SessionObserverId>>,
    manager: Proxy,
    logind_session: Proxy,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    prepare: RefCell<Match>,
    inhibiting: RefCell<PendingCall>,
    inhibitor: RefCell<Option<OwnedFd>>,
    relock: Rc<Timer>,
    sleeping: Cell<bool>,
    locked_hint: Cell<bool>,
    started: Cell<bool>,
    locks: Cell<bool>,
}

impl SleepLock {
    /// The owner passes its system bus (or None if unavailable).
    pub fn new(
        ev: &Rc<EventLoop>,
        session: Rc<SessionController>,
        bus: Option<Connection>,
    ) -> Rc<Self> {
        Self::with_service(ev, session, bus, SERVICE)
    }
    /// Native sessions still need logind's preparation edge when secure
    /// authentication is unavailable (e.g. no input or an absent PAM helper).
    /// Only a real lock owner may request locking or advertise a locked hint;
    /// monitor-only mode prepares the display and existing sleep observers.
    pub fn start_native(
        ev: &Rc<EventLoop>,
        session: &Rc<SessionController>,
        bus: Connection,
    ) -> Option<Rc<Self>> {
        let lock = Self::new(ev, session.clone(), Some(bus));
        let locks = session.state() != SessionState::Login && session.lock_available();
        lock.start(locks).then_some(lock)
    }

    fn with_service(
        ev: &Rc<EventLoop>,
        session: Rc<SessionController>,
        bus: Option<Connection>,
        service: &str,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            session: session.clone(),
            observer: Cell::new(None),
            manager: Proxy::new(bus.clone(), service, PATH, MANAGER),
            logind_session: Proxy::new(bus, service, SESSION_PATH, SESSION_INTERFACE),
            endpoint: RefCell::default(),
            prepare: RefCell::default(),
            inhibiting: RefCell::default(),
            inhibitor: RefCell::default(),
            relock: Timer::new(ev),
            sleeping: Cell::new(false),
            locked_hint: Cell::new(false),
            started: Cell::new(false),
            locks: Cell::new(true),
        });
        this.endpoint
            .replace(Some(LocalEndpoint::register(&this, ev)));
        this.relock.set_single_shot(true);
        let weak = Rc::downgrade(&this);
        this.relock.on_timeout(move |_| {
            if let Some(this) = weak.upgrade()
                && this.sleeping.get()
                && !this.session.is_blocked()
            {
                this.session.request_lock();
            }
        });
        this.observer.set(Some(
            session.add_observer(&(this.clone() as Rc<dyn SessionObserver>)),
        ));
        this
    }
    fn proxy(&self) -> LocalProxy<Self> {
        self.endpoint.borrow().as_ref().unwrap().proxy()
    }
    pub fn start(&self, locks: bool) -> bool {
        if self.started.get() {
            return true;
        }
        if locks && !self.session.lock_available() {
            return false;
        }
        self.locks.set(locks);
        let this = self.proxy();
        let Ok(watch) = async_io::block_on(self.manager.on_signal("PrepareForSleep", move |m| {
            if let Ok(sleeping) = m.body().deserialize::<bool>() {
                this.post(move |s| s.prepare_for_sleep(sleeping));
            }
        })) else {
            return false;
        };
        drop(self.prepare.replace(watch));
        self.started.set(true);
        self.inhibit();
        self.update_locked_hint(self.session.state());
        true
    }
    pub fn holds_inhibitor(&self) -> bool {
        self.inhibitor.borrow().is_some()
    }
    fn inhibit(&self) {
        if !self.inhibiting.borrow().is_null() || self.holds_inhibitor() {
            return;
        }
        let why = if self.locks.get() {
            "Lock the screen before sleeping"
        } else {
            "Prepare the display before sleeping"
        };
        let this = self.proxy();
        let pending = self.manager.call_async::<_, zbus::zvariant::OwnedFd>(
            "Inhibit",
            ("sleep", "Cutefish", why, "delay"),
            move |reply| {
                this.post(move |s| {
                    s.inhibiting.borrow_mut().reset();
                    if let Ok(fd) = reply
                        && !s.sleeping.get()
                    {
                        s.inhibitor.replace(Some(fd.into()));
                    }
                });
            },
        );
        drop(self.inhibiting.replace(pending));
    }
    fn prepare_for_sleep(&self, sleeping: bool) {
        if self.sleeping.replace(sleeping) == sleeping {
            if !sleeping {
                self.inhibit();
            }
            return;
        }
        // Publish the sleep edge while we still own the delay fd. Native
        // session observers and the secure presentation barrier remain intact.
        self.session.set_sleeping(sleeping);
        if !sleeping {
            self.inhibit();
            return;
        }
        if self.locks.get() {
            self.session.request_lock();
        }
        self.release_after_lock();
    }
    fn release_after_lock(&self) {
        if !self.sleeping.get() {
            return;
        }
        if self.locks.get()
            && !matches!(
                self.session.state(),
                SessionState::Locked | SessionState::Login
            )
        {
            return;
        }
        self.inhibitor.take();
    }
    fn update_locked_hint(&self, state: SessionState) {
        if !self.started.get() || !self.locks.get() {
            return;
        }
        let locked = match state {
            SessionState::Locked => true,
            SessionState::Active => false,
            _ => return,
        };
        if self.locked_hint.replace(locked) != locked {
            let _ = async_io::block_on(self.logind_session.send("SetLockedHint", &(locked,)));
        }
    }
}
impl SessionObserver for SleepLock {
    fn on_session_state_changed(&self, state: SessionState) {
        self.update_locked_hint(state);
        if !self.sleeping.get() || !self.locks.get() {
            return;
        }
        if state == SessionState::Active {
            let _ = self.relock.start();
        } else {
            self.release_after_lock();
        }
    }
}

impl Drop for SleepLock {
    fn drop(&mut self) {
        if let Some(id) = self.observer.take() {
            self.session.remove_observer(id);
        }
    }
}
