// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    session_controller::{SessionController, SessionObserverId},
    session_state::{SessionObserver, SessionState},
};
use crate::ipc::local_dispatch::{LocalEndpoint, LocalProxy};
use lawn_toolkit::base::{
    dbus::{Connection, NameWatch, Object},
    event_loop::EventLoop,
    signal::Signal,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};
use zbus::{fdo, message::Header, object_server::SignalEmitter};

pub const SERVICE: &str = "org.freedesktop.ScreenSaver";
pub const PATHS: [&str; 2] = ["/ScreenSaver", "/org/freedesktop/ScreenSaver"];
type Hook = Rc<dyn Fn()>;
fn shutdown() -> fdo::Error {
    fdo::Error::Failed("Compositor is shutting down".into())
}

pub struct ScreenSaverService {
    session: Rc<SessionController>,
    observer: Cell<Option<SessionObserverId>>,
    bus: Option<Connection>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    objects: RefCell<Vec<Object<Wire>>>,
    owners: RefCell<BTreeMap<String, NameWatch>>,
    pending: RefCell<Vec<async_channel::Sender<()>>>,
    inhibition: RefCell<(Option<Hook>, Option<Hook>)>,
    cookies: RefCell<BTreeMap<u32, String>>,
    next_cookie: Cell<u32>,
    active: Cell<bool>,
    pub active_changed: Signal<bool>,
}
impl ScreenSaverService {
    /// Supply the compositor's session bus, not the system bus.
    pub fn new(
        ev: &EventLoop,
        session: Rc<SessionController>,
        bus: Option<Connection>,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            active: Cell::new(session.is_blocked()),
            session: session.clone(),
            observer: Cell::new(None),
            bus,
            endpoint: RefCell::default(),
            objects: RefCell::default(),
            owners: RefCell::default(),
            pending: RefCell::default(),
            inhibition: RefCell::default(),
            cookies: RefCell::default(),
            next_cookie: Cell::new(0),
            active_changed: Signal::default(),
        });
        this.endpoint
            .replace(Some(LocalEndpoint::register(&this, ev)));
        this.observer.set(Some(
            session.add_observer(&(this.clone() as Rc<dyn SessionObserver>)),
        ));
        this
    }
    fn proxy(&self) -> LocalProxy<Self> {
        self.endpoint.borrow().as_ref().unwrap().proxy()
    }
    pub fn register_service(&self) -> bool {
        if !self.objects.borrow().is_empty() {
            return true;
        }
        let Some(bus) = &self.bus else { return false };
        let mut objects = Vec::new();
        for path in PATHS {
            match async_io::block_on(Object::publish(
                bus,
                path,
                Wire {
                    local: self.proxy(),
                },
            )) {
                Ok(o) => objects.push(o),
                Err(_) => {
                    for o in objects {
                        let _ = async_io::block_on(o.unpublish());
                    }
                    return false;
                }
            }
        }
        if !async_io::block_on(bus.request_name(SERVICE)).unwrap_or(false) {
            for o in objects {
                let _ = async_io::block_on(o.unpublish());
            }
            return false;
        }
        self.objects.replace(objects);
        true
    }
    pub fn set_inhibition(&self, acquire: Option<Hook>, release: Option<Hook>) {
        self.clear_inhibition();
        self.inhibition.replace((acquire, release));
    }
    /// Release every cookie on the original counter before dropping its
    /// owner. Removing the hooks alone would strand shared inhibition.
    pub fn clear_inhibition(&self) {
        let (_, release) = self.inhibition.take();
        self.owners.take();
        let count = self.cookies.take().len();
        if let Some(release) = release {
            for _ in 0..count {
                release();
            }
        }
    }
    pub fn lock(&self) {
        let _ = self.lock_request(None);
    }
    fn lock_request(&self, reply: Option<async_channel::Sender<()>>) -> fdo::Result<()> {
        if !self.session.lock_available() {
            return Err(fdo::Error::NotSupported(
                "Secure lock is unavailable in this session".into(),
            ));
        }
        if self.session.state() == SessionState::Locked {
            if let Some(reply) = reply {
                let _ = reply.try_send(());
            }
            return Ok(());
        }
        if self.session.state() != SessionState::Locking && !self.session.request_lock() {
            return Err(fdo::Error::Failed(
                "Session is not available for locking".into(),
            ));
        }
        if let Some(reply) = reply {
            self.pending.borrow_mut().push(reply);
        }
        Ok(())
    }
    pub fn get_active(&self) -> bool {
        self.session.is_blocked()
    }
    fn inhibit(&self, owner: String) -> fdo::Result<u32> {
        let (acquire, release) = self.inhibition.borrow().clone();
        let (acquire, release) = acquire.zip(release).ok_or_else(|| {
            fdo::Error::NotSupported("Idle inhibition is not available in this session".into())
        })?;
        let cookie = loop {
            let n = self.next_cookie.get().wrapping_add(1);
            self.next_cookie.set(n);
            if n != 0 && !self.cookies.borrow().contains_key(&n) {
                break n;
            }
        };
        self.cookies.borrow_mut().insert(cookie, owner.clone());
        acquire();
        if !self.owners.borrow().contains_key(&owner) {
            let local = self.proxy();
            let watch_owner = owner.clone();
            let bus = self.bus.as_ref().expect("registered D-Bus object");
            let watch = async_io::block_on(bus.watch_name(&owner, move |name| {
                if name.is_empty() {
                    let owner = watch_owner.clone();
                    local.post(move |s| s.release_owner(&owner));
                }
            }));
            match watch {
                Ok(watch) => {
                    self.owners.borrow_mut().insert(owner, watch);
                }
                Err(_) => {
                    self.cookies.borrow_mut().remove(&cookie);
                    release();
                    return Err(fdo::Error::Failed("Cannot watch inhibitor owner".into()));
                }
            }
        }
        Ok(cookie)
    }
    fn uninhibit(&self, owner: &str, cookie: u32) {
        if !self
            .cookies
            .borrow()
            .get(&cookie)
            .is_some_and(|s| s == owner)
        {
            return;
        }
        self.cookies.borrow_mut().remove(&cookie);
        if !self.cookies.borrow().values().any(|s| s == owner) {
            self.owners.borrow_mut().remove(owner);
        }
        let hooks = self.inhibition.borrow().clone();
        if let (_, Some(release)) = hooks {
            release();
        }
    }
    fn release_owner(&self, owner: &str) {
        let before = self.cookies.borrow().len();
        self.cookies.borrow_mut().retain(|_, s| s != owner);
        let count = before - self.cookies.borrow().len();
        let hooks = self.inhibition.borrow().clone();
        if let (_, Some(release)) = hooks {
            for _ in 0..count {
                release();
            }
        }
        self.owners.borrow_mut().remove(owner);
    }
}
impl SessionObserver for ScreenSaverService {
    fn on_session_state_changed(&self, state: SessionState) {
        let active = state.is_blocked();
        if self.active.replace(active) != active {
            self.active_changed.emit(active);
            if !self.objects.borrow().is_empty()
                && let Some(bus) = &self.bus
            {
                for path in PATHS {
                    let _ = async_io::block_on(bus.emit_signal(
                        path,
                        SERVICE,
                        "ActiveChanged",
                        &(active,),
                    ));
                }
            }
        }
        if state == SessionState::Locked {
            for reply in self.pending.take() {
                let _ = reply.try_send(());
            }
        }
    }
}
impl Drop for ScreenSaverService {
    fn drop(&mut self) {
        self.clear_inhibition();
        if let Some(id) = self.observer.take() {
            self.session.remove_observer(id);
        }
        self.pending.get_mut().clear();
        if !self.objects.get_mut().is_empty()
            && let Some(bus) = &self.bus
        {
            let _ = async_io::block_on(bus.release_name(SERVICE));
            for o in self.objects.take() {
                let _ = async_io::block_on(o.unpublish());
            }
        }
    }
}
struct Wire {
    local: LocalProxy<ScreenSaverService>,
}
fn sender(h: &Header<'_>) -> fdo::Result<String> {
    h.sender()
        .map(|s| s.as_str().to_owned())
        .ok_or_else(|| fdo::Error::Failed("No D-Bus sender".into()))
}
#[zbus::interface(name = "org.freedesktop.ScreenSaver")]
impl Wire {
    async fn lock(&self) -> fdo::Result<()> {
        let (tx, rx) = async_channel::bounded(1);
        self.local
            .call(move |s| s.lock_request(Some(tx)))
            .await
            .ok_or_else(shutdown)??;
        rx.recv().await.map_err(|_| shutdown())
    }
    async fn get_active(&self) -> fdo::Result<bool> {
        self.local
            .call(|s| s.get_active())
            .await
            .ok_or_else(shutdown)
    }
    #[zbus(out_args("result"))]
    async fn inhibit(
        &self,
        application_name: &str,
        reason_for_inhibit: &str,
        #[zbus(header)] h: Header<'_>,
    ) -> fdo::Result<u32> {
        let _ = (application_name, reason_for_inhibit);
        let owner = sender(&h)?;
        self.local
            .call(move |s| s.inhibit(owner))
            .await
            .ok_or_else(shutdown)?
    }
    #[zbus(name = "UnInhibit")]
    async fn uninhibit(
        &self,
        cookie: u32,
        #[zbus(header)] h: Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> after_reply::Result<()> {
        let owner = sender(&h)?;
        // UnInhibit has zero out-arguments. Send the reply before its release
        // hook (which may itself block, e.g. during idle transition).
        let (response, dispatched) = zbus::object_server::ResponseDispatchNotifier::new(());
        let local = self.local.clone();
        connection
            .executor()
            .spawn(
                async move {
                    dispatched.await;
                    local.post(move |s| s.uninhibit(&owner, cookie));
                },
                "screensaver-after-reply",
            )
            .detach();
        Ok(response)
    }
    #[zbus(signal)]
    async fn active_changed(signal_emitter: &SignalEmitter<'_>, active: bool) -> zbus::Result<()>;
}

// Keep the logical D-Bus result type first so the zbus interface macro
// introspects Result<()> as zero outputs, not an <arg type="">. The native
// notifier has exactly the wrapped serialization/signature on the wire.
mod after_reply {
    pub(super) type Result<T> = zbus::fdo::Result<zbus::object_server::ResponseDispatchNotifier<T>>;
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unavailable_lock_returns_not_supported_without_changing_session() {
        let ev = EventLoop::new().unwrap();
        let session = SessionController::new(None, None, SessionState::Active);
        session.set_lock_available(false);
        let saver = ScreenSaverService::new(&ev, session.clone(), None);
        assert!(matches!(
            saver.lock_request(None),
            Err(fdo::Error::NotSupported(_))
        ));
        assert_eq!(session.state(), SessionState::Active);
    }

    #[test]
    fn cookie_releases_only_its_authenticated_owner_and_only_once() {
        let ev = EventLoop::new().unwrap();
        let session = SessionController::new(None, None, SessionState::Active);
        let saver = ScreenSaverService::new(&ev, session, None);
        let releases = Rc::new(Cell::new(0));
        let r = releases.clone();
        saver.set_inhibition(None, Some(Rc::new(move || r.set(r.get() + 1))));
        saver.cookies.borrow_mut().extend([
            (3, ":1.8".to_owned()),
            (4, ":1.8".to_owned()),
            (9, ":1.9".to_owned()),
        ]);
        saver.uninhibit(":1.9", 3);
        assert_eq!(releases.get(), 0);
        saver.uninhibit(":1.8", 3);
        saver.uninhibit(":1.8", 3);
        assert_eq!(releases.get(), 1);
        saver.release_owner(":1.8");
        assert_eq!(releases.get(), 2);
        assert_eq!(saver.cookies.borrow().get(&9).unwrap(), ":1.9");
        saver.release_owner(":1.9");
        assert_eq!(releases.get(), 3);
        saver.release_owner(":1.9");
        assert_eq!(releases.get(), 3);
    }
}
