// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use super::dbus_menu::Properties;
use crate::ipc::local_dispatch::LocalEndpoint;
use futures_lite::StreamExt;
use lawn_toolkit::base::{
    dbus::{Connection, Proxy, Slot},
    event_loop::EventLoop,
    i18n::tr,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap},
    rc::Rc,
};
use zbus::zvariant::{OwnedValue, Value};
const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";
pub struct VpnNotifier {
    bus: Option<Connection>,
    proxy: Proxy,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    watch: RefCell<Slot>,
    calls: RefCell<HashMap<u64, Slot>>,
    next: Cell<u64>,
    shown: RefCell<BTreeSet<u32>>,
    ready: Cell<bool>,
    pending: RefCell<Vec<(String, String)>>,
    open_settings: RefCell<Option<Rc<dyn Fn()>>>,
}
impl VpnNotifier {
    pub fn new(ev: &Rc<EventLoop>, bus: Option<Connection>) -> Rc<Self> {
        Self::new_inner(ev, bus, SERVICE)
    }
    fn new_inner(ev: &Rc<EventLoop>, bus: Option<Connection>, service: &str) -> Rc<Self> {
        let c = Rc::new(Self {
            proxy: Proxy::new(bus.clone(), service, PATH, SERVICE),
            bus,
            endpoint: Default::default(),
            watch: Default::default(),
            calls: Default::default(),
            next: Cell::new(1),
            shown: Default::default(),
            ready: Cell::new(false),
            pending: Default::default(),
            open_settings: Default::default(),
        });
        c.endpoint.replace(Some(LocalEndpoint::register(&c, ev)));
        if let Some(b) = &c.bus {
            let p = c.proxy.clone();
            let l = c.endpoint.borrow().as_ref().unwrap().proxy();
            let _old = c.watch.replace(b.spawn(async move {
                let stream = p.signals(None).await;
                l.post(|c| {
                    c.ready.set(true);
                    for (n, m) in c.pending.take() {
                        c.vpn_failed(&n, &m);
                    }
                });
                if let Ok(mut ss) = stream {
                    while let Some(m) = ss.next().await {
                        match m.header().member().map(|m| m.as_str()) {
                            Some("ActionInvoked") => {
                                if let Ok((id, _)) = m.body().deserialize::<(u32, String)>() {
                                    l.post(move |c| {
                                        if c.shown.borrow().contains(&id) {
                                            let f = c.open_settings.borrow().clone();
                                            if let Some(f) = f {
                                                f();
                                            }
                                        }
                                    });
                                }
                            }
                            Some("NotificationClosed") => {
                                if let Ok((id, _)) = m.body().deserialize::<(u32, u32)>() {
                                    l.post(move |c| {
                                        c.shown.borrow_mut().remove(&id);
                                    });
                                }
                            }
                            _ => (),
                        }
                    }
                }
            }));
        }
        c
    }
    pub fn set_open_settings(&self, f: Option<Rc<dyn Fn()>>) {
        self.open_settings.replace(f);
    }
    pub fn vpn_failed(&self, name: &str, message: &str) {
        if self.bus.is_none() {
            return;
        }
        if !self.ready.get() {
            self.pending
                .borrow_mut()
                .push((name.into(), message.into()));
            return;
        }
        let hints = Properties::from([
            ("urgency".into(), OwnedValue::from(1u8)),
            (
                "desktop-entry".into(),
                OwnedValue::try_from(Value::from("cutefish-settings")).unwrap(),
            ),
        ]);
        let body = tr("“{name}” could not connect. {reason}")
            .replace("{name}", name)
            .replace("{reason}", message);
        let id = self.next.get();
        self.next.set(id + 1);
        let l = self.endpoint.borrow().as_ref().unwrap().proxy();
        let slot = self.proxy.call_async(
            "Notify",
            (
                String::new(),
                0u32,
                "network-vpn".to_owned(),
                tr("VPN connection failed"),
                body,
                vec!["default".to_owned(), String::new()],
                hints,
                -1i32,
            ),
            move |r: lawn_toolkit::base::dbus::Reply<u32>| {
                l.post(move |c| {
                    c.calls.borrow_mut().remove(&id);
                    if let Ok(v) = r {
                        if v != 0 {
                            c.shown.borrow_mut().insert(v);
                        }
                    }
                });
            },
        );
        self.calls.borrow_mut().insert(id, slot);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };
    type Notification = (String, String, String, Vec<String>, i32);
    struct Server(Arc<Mutex<Vec<Notification>>>);
    #[zbus::interface(name = "org.freedesktop.Notifications")]
    impl Server {
        fn notify(
            &self,
            _app: String,
            replaces: u32,
            icon: String,
            title: String,
            body: String,
            actions: Vec<String>,
            hints: Properties,
            timeout: i32,
        ) -> u32 {
            assert_eq!(replaces, 0);
            assert_eq!(
                u8::try_from(hints["urgency"].try_clone().unwrap()).unwrap(),
                1
            );
            assert_eq!(
                String::try_from(hints["desktop-entry"].try_clone().unwrap()).unwrap(),
                "cutefish-settings"
            );
            self.0
                .lock()
                .unwrap()
                .push((icon, title, body, actions, timeout));
            42
        }
    }
    #[test]
    fn source_vpn_failed_and_only_our_live_notification_opens_settings() {
        let ev = EventLoop::new().unwrap();
        let notes = Arc::new(Mutex::new(vec![]));
        let n = notes.clone();
        let (client, server) = async_io::block_on(async {
            use zbus::{
                Guid,
                connection::{Builder, socket::Channel},
            };
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            let s = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.20")
                .unwrap()
                .serve_at(PATH, Server(n))
                .unwrap()
                .build()
                .await
                .unwrap();
            let c = Builder::authenticated_socket(b, guid)
                .unwrap()
                .p2p()
                .unique_name(":1.21")
                .unwrap()
                .build()
                .await
                .unwrap();
            (Connection::from_native(c), Connection::from_native(s))
        });
        let v = VpnNotifier::new_inner(&ev, Some(client), ":1.20");
        let opened = Rc::new(Cell::new(0));
        let o = opened.clone();
        v.set_open_settings(Some(Rc::new(move || o.set(o.get() + 1))));
        v.vpn_failed("Work", "The VPN service stopped.");
        let wait = |f: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(5);
            while !f() {
                ev.dispatch().unwrap();
                assert!(Instant::now() < end);
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        wait(&|| v.shown.borrow().contains(&42));
        assert_eq!(
            &notes.lock().unwrap()[0],
            &(
                "network-vpn".into(),
                "VPN connection failed".into(),
                "“Work” could not connect. The VPN service stopped.".into(),
                vec!["default".into(), "".into()],
                -1
            )
        );
        let emit = |member: &str, b: &(u32, &str)| {
            async_io::block_on(server.emit_signal(PATH, SERVICE, member, b)).unwrap()
        };
        emit("ActionInvoked", &(41, "default"));
        emit("ActionInvoked", &(42, "default"));
        wait(&|| opened.get() == 1);
        async_io::block_on(server.emit_signal(PATH, SERVICE, "NotificationClosed", &(42u32, 1u32)))
            .unwrap();
        wait(&|| !v.shown.borrow().contains(&42));
        emit("ActionInvoked", &(42, "default"));
        for _ in 0..10 {
            ev.dispatch().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(opened.get(), 1);
    }
}
