// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use crate::ipc::local_dispatch::LocalEndpoint;
use lawn_toolkit::base::{
    dbus::{Connection, Proxy, Slot},
    event_loop::EventLoop,
    signal::Signal,
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::Duration,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Action {
    #[default]
    None,
    Logout,
    Reboot,
    Shutdown,
}
pub struct PowerActions {
    bus: Option<Connection>,
    session: Proxy,
    screensaver: Proxy,
    pending: Cell<Action>,
    clear: Rc<Timer>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    calls: RefCell<HashMap<u64, Slot>>,
    next: Cell<u64>,
    pub pending_changed: Signal<()>,
    pub requested: Signal<()>,
}
impl PowerActions {
    pub fn new(ev: &Rc<EventLoop>, bus: Option<Connection>) -> Rc<Self> {
        let p = |service: &str, path: &str| Proxy::new(bus.clone(), service, path, service);
        let c = Rc::new(Self {
            session: p("org.cutefish.Session", "/Session"),
            screensaver: p("org.freedesktop.ScreenSaver", "/ScreenSaver"),
            bus,
            pending: Default::default(),
            clear: Timer::new(ev),
            endpoint: Default::default(),
            calls: Default::default(),
            next: Cell::new(1),
            pending_changed: Default::default(),
            requested: Default::default(),
        });
        c.endpoint.replace(Some(LocalEndpoint::register(&c, ev)));
        c.clear.set_single_shot(true);
        let w = Rc::downgrade(&c);
        c.clear.on_timeout(move |_| {
            if let Some(c) = w.upgrade() {
                c.set_pending(Action::None);
            }
        });
        c
    }
    pub fn pending(&self) -> Action {
        self.pending.get()
    }
    fn set_pending(&self, a: Action) {
        if self.pending.replace(a) != a {
            self.pending_changed.emit(());
        }
    }
    pub fn request(&self, a: Action) {
        if a == Action::None {
            return;
        }
        self.clear.stop();
        self.set_pending(a);
        self.requested.emit(());
    }
    pub fn confirm(&self) {
        let a = self.pending();
        let _ = self.clear.start_with(Duration::ZERO);
        match a {
            Action::Logout => self.logout(),
            Action::Reboot => self.reboot(),
            Action::Shutdown => self.shutdown(),
            Action::None => (),
        }
    }
    pub fn cancel(&self) {
        let _ = self.clear.start_with(Duration::ZERO);
    }
    fn call_session(&self, method: &'static str) {
        let Some(bus) = &self.bus else { return };
        let p = self.session.clone();
        bus.native()
            .executor()
            .spawn(
                async move {
                    if let Err(e) = p.send(method, &()).await {
                        eprintln!("Cannot request {method}: {e}");
                    }
                },
                "session-power-action",
            )
            .detach();
    }
    pub fn logout(&self) {
        self.call_session("logout");
    }
    pub fn reboot(&self) {
        self.call_session("reboot");
    }
    pub fn shutdown(&self) {
        self.call_session("powerOff");
    }
    fn call(&self, p: &Proxy, method: &'static str) {
        if !p.is_valid() {
            return;
        }
        let id = self.next.get();
        self.next.set(id + 1);
        let l = self.endpoint.borrow().as_ref().unwrap().proxy();
        let slot = p.call_async(method, (), move |r: lawn_toolkit::base::dbus::Reply<()>| {
            if let Err(e) = r {
                eprintln!("Cannot request {method}: {e}");
            }
            l.post(move |c| {
                c.calls.borrow_mut().remove(&id);
            });
        });
        self.calls.borrow_mut().insert(id, slot);
    }
    pub fn suspend(&self) {
        self.call(&self.session, "suspend");
    }
    pub fn lock_screen(&self) {
        self.call(&self.screensaver, "Lock");
    }
}
