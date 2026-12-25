// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Scope registrations to verified bus owners, exactly as the source watcher.
use crate::ipc::local_dispatch::{LocalEndpoint, LocalProxy};
use lawn_toolkit::base::{
    dbus::{Connection, Object, Slot},
    event_loop::EventLoop,
    signal::Signal,
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::{Arc, Mutex},
};
use zbus::{message::Header, object_server::ResponseDispatchNotifier};
const SERVICE: &str = "org.kde.StatusNotifierWatcher";
const PATH: &str = "/StatusNotifierWatcher";
#[derive(Default)]
struct Published {
    items: Vec<String>,
    host: bool,
}
pub struct StatusNotifierWatcher {
    bus: Option<Connection>,
    published: Arc<Mutex<Published>>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    authority: String,
    object: RefCell<Option<Object<Wire>>>,
    host_name: String,
    internal_host: Cell<bool>,
    items: RefCell<Vec<String>>,
    waiting_items: RefCell<HashMap<String, Vec<String>>>,
    waiting_hosts: RefCell<HashSet<String>>,
    hosts: RefCell<HashSet<String>>,
    watches: RefCell<HashMap<String, Slot>>,
    known: RefCell<HashSet<String>>,
    pub item_registered: Signal<String>,
    pub item_unregistered: Signal<String>,
}
impl StatusNotifierWatcher {
    pub fn new(ev: &Rc<EventLoop>, bus: Option<Connection>) -> Rc<Self> {
        Self::new_inner(ev, bus, "org.freedesktop.DBus")
    }
    fn new_inner(ev: &Rc<EventLoop>, bus: Option<Connection>, authority: &str) -> Rc<Self> {
        let c = Rc::new(Self {
            bus,
            published: Default::default(),
            authority: authority.into(),
            endpoint: Default::default(),
            object: Default::default(),
            host_name: format!("org.kde.StatusNotifierHost-{}", std::process::id()),
            internal_host: Cell::new(false),
            items: Default::default(),
            waiting_items: Default::default(),
            waiting_hosts: Default::default(),
            hosts: Default::default(),
            watches: Default::default(),
            known: Default::default(),
            item_registered: Default::default(),
            item_unregistered: Default::default(),
        });
        c.endpoint.replace(Some(LocalEndpoint::register(&c, ev)));
        c
    }
    pub fn items(&self) -> Vec<String> {
        self.items.borrow().clone()
    }
    pub fn is_host_registered(&self) -> bool {
        self.internal_host.get() || !self.hosts.borrow().is_empty()
    }
    fn local(&self) -> LocalProxy<Self> {
        self.endpoint.borrow().as_ref().unwrap().proxy()
    }
    pub fn register_service(&self) -> bool {
        if self.object.borrow().is_some() {
            return true;
        }
        let Some(bus) = &self.bus else { return false };
        let wire = Wire {
            local: self.local(),
            bus: bus.clone(),
            published: self.published.clone(),
        };
        let Ok(o) = async_io::block_on(Object::publish(bus, PATH, wire)) else {
            return false;
        };
        if !async_io::block_on(bus.request_name(SERVICE)).unwrap_or(false) {
            let _ = async_io::block_on(o.unpublish());
            return false;
        }
        self.object.replace(Some(o));
        let _ = async_io::block_on(bus.request_name(&self.host_name));
        self.internal_host.set(true);
        self.sync_properties();
        self.emit("StatusNotifierHostRegistered", ());
        true
    }
    fn sync_properties(&self) {
        let mut s = self.published.lock().unwrap();
        s.items = self.items();
        s.host = self.is_host_registered();
    }
    fn emit<B>(&self, member: &'static str, b: B)
    where
        B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
    {
        if self.object.borrow().is_none() {
            return;
        }
        let Some(bus) = self.bus.clone() else { return };
        let c = bus.clone();
        bus.native()
            .executor()
            .spawn(
                async move {
                    let _ = c.emit_signal(PATH, SERVICE, member, &b).await;
                },
                "status-notifier-signal",
            )
            .detach();
    }
    fn watch(&self, service: &str) {
        if self.watches.borrow().contains_key(service) {
            return;
        }
        let Some(bus) = self.bus.clone() else { return };
        let b = bus.clone();
        let l = self.local();
        let s = service.to_owned();
        let authority = self.authority.clone();
        let slot = bus.spawn(async move {
            use futures_lite::{StreamExt, future};
            let rule = lawn_toolkit::base::dbus::MatchRule {
                sender: authority.clone(),
                path: "/org/freedesktop/DBus".into(),
                interface: "org.freedesktop.DBus".into(),
                member: "NameOwnerChanged".into(),
                arg0: s.clone(),
                ..Default::default()
            };
            let Ok(mut stream) = b.subscribe(&rule).await else {
                return;
            };
            let auth = b.proxy(&authority, &rule.path, &rule.interface);
            enum Initial {
                Changed(Option<zbus::Result<zbus::Message>>),
                Owner(String),
            }
            let first = future::or(async { Initial::Changed(stream.next().await) }, async {
                Initial::Owner(
                    auth.call::<_, String>("GetNameOwner", &(s.as_str(),))
                        .await
                        .unwrap_or_default(),
                )
            })
            .await;
            let post = |o: String| {
                let s = s.clone();
                l.post(move |c| c.owner_changed(&s, &o));
            };
            let owner = |m: zbus::Message| {
                m.body()
                    .deserialize::<(String, String, String)>()
                    .ok()
                    .map(|(_, _, o)| o)
            };
            match first {
                Initial::Changed(Some(Ok(m))) => {
                    if let Some(o) = owner(m) {
                        post(o);
                    }
                }
                Initial::Owner(o) => post(o),
                _ => return,
            }
            while let Some(Ok(m)) = stream.next().await {
                if let Some(o) = owner(m) {
                    post(o);
                }
            }
        });
        self.watches.borrow_mut().insert(service.to_owned(), slot);
    }
    fn register_item(&self, sender: &str, value: String) {
        let (service, path) = if value.starts_with('/') {
            (sender.to_owned(), value)
        } else {
            (value, "/StatusNotifierItem".into())
        };
        if service.is_empty() {
            return;
        }
        let id = format!("{service}{path}");
        if self.items.borrow().contains(&id) {
            return;
        }
        let mut waiting = self.waiting_items.borrow_mut();
        let ids = waiting.entry(service.clone()).or_default();
        if !ids.contains(&id) {
            ids.push(id);
        }
        drop(waiting);
        if self.known.borrow().contains(&service) {
            self.owner_changed(&service, "known");
        } else {
            self.watch(&service);
        }
    }
    fn register_host(&self, s: String) {
        if !s.contains("org.kde.StatusNotifierHost-") || self.hosts.borrow().contains(&s) {
            return;
        }
        self.waiting_hosts.borrow_mut().insert(s.clone());
        if self.known.borrow().contains(&s) {
            self.owner_changed(&s, "known");
        } else {
            self.watch(&s);
        }
    }
    fn owner_changed(&self, service: &str, owner: &str) {
        if owner.is_empty() {
            if self.known.borrow().contains(service) {
                self.service_unregistered(service);
                return;
            }
            self.waiting_items.borrow_mut().remove(service);
            self.waiting_hosts.borrow_mut().remove(service);
            self.watches.borrow_mut().remove(service);
            return;
        }
        self.known.borrow_mut().insert(service.into());
        let waiting = self
            .waiting_items
            .borrow_mut()
            .remove(service)
            .unwrap_or_default();
        for id in waiting {
            if self.items.borrow().contains(&id) {
                continue;
            }
            self.items.borrow_mut().push(id.clone());
            self.sync_properties();
            self.emit("StatusNotifierItemRegistered", (id.clone(),));
            self.item_registered.emit(id);
        }
        if self.waiting_hosts.borrow_mut().remove(service)
            && self.hosts.borrow_mut().insert(service.to_owned())
        {
            self.sync_properties();
            self.emit("StatusNotifierHostRegistered", ());
        }
    }
    fn service_unregistered(&self, s: &str) {
        self.known.borrow_mut().remove(s);
        self.waiting_items.borrow_mut().remove(s);
        self.waiting_hosts.borrow_mut().remove(s);
        let prefix = format!("{s}/");
        let ids: Vec<_> = self
            .items
            .borrow()
            .iter()
            .filter(|i| i.starts_with(&prefix))
            .cloned()
            .collect();
        for id in ids {
            self.items.borrow_mut().retain(|i| *i != id);
            self.sync_properties();
            self.emit("StatusNotifierItemUnregistered", (id.clone(),));
            self.item_unregistered.emit(id);
        }
        if self.hosts.borrow_mut().remove(s) {
            self.sync_properties();
            self.emit("StatusNotifierHostUnregistered", ());
        }
        self.watches.borrow_mut().remove(s);
    }
}
impl Drop for StatusNotifierWatcher {
    fn drop(&mut self) {
        if self.object.get_mut().is_some() {
            if let Some(b) = &self.bus {
                let _ = async_io::block_on(b.release_name(SERVICE));
                let _ = async_io::block_on(b.release_name(&self.host_name));
            }
        }
    }
}
struct Wire {
    local: LocalProxy<StatusNotifierWatcher>,
    bus: Connection,
    published: Arc<Mutex<Published>>,
}
#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Wire {
    async fn register_status_notifier_item(
        &self,
        service: String,
        #[zbus(header)] header: Header<'_>,
    ) -> ResponseDispatchNotifier<()> {
        let s = header.sender().map(ToString::to_string).unwrap_or_default();
        let l = self.local.clone();
        let (r, d) = ResponseDispatchNotifier::new(());
        self.bus
            .native()
            .executor()
            .spawn(
                async move {
                    d.await;
                    l.post(move |c| c.register_item(&s, service));
                },
                "status-notifier-item",
            )
            .detach();
        r
    }
    async fn register_status_notifier_host(&self, service: String) -> ResponseDispatchNotifier<()> {
        let l = self.local.clone();
        let (r, d) = ResponseDispatchNotifier::new(());
        self.bus
            .native()
            .executor()
            .spawn(
                async move {
                    d.await;
                    l.post(move |c| c.register_host(service));
                },
                "status-notifier-host",
            )
            .detach();
        r
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.published.lock().unwrap().items.clone()
    }
    #[zbus(property(emits_changed_signal = "false"))]
    fn is_status_notifier_host_registered(&self) -> bool {
        self.published.lock().unwrap().host
    }
    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }
    #[zbus(signal)]
    async fn status_notifier_item_registered(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn status_notifier_item_unregistered(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        service: &str,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn status_notifier_host_registered(
        emitter: &zbus::object_server::SignalEmitter<'_>,
    ) -> zbus::Result<()>;
    #[zbus(signal)]
    async fn status_notifier_host_unregistered(
        emitter: &zbus::object_server::SignalEmitter<'_>,
    ) -> zbus::Result<()>;
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };
    struct Ready;
    #[zbus::interface(name = "org.lawn.Ready")]
    impl Ready {
        fn ping(&self) -> bool {
            true
        }
    }
    struct Authority;
    #[zbus::interface(name = "org.freedesktop.DBus")]
    impl Authority {
        fn get_name_owner(&self, name: String) -> zbus::fdo::Result<String> {
            if name == ":1.11" || name == "org.kde.StatusNotifierItem-42-0" {
                Ok(":1.11".into())
            } else {
                Err(zbus::fdo::Error::NameHasNoOwner(name))
            }
        }
    }
    fn wait(ev: &EventLoop, f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !f() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn call<B, R>(ev: &EventLoop, p: lawn_toolkit::base::dbus::Proxy, m: &'static str, b: B) -> R
    where
        B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
        R: for<'a> zbus::zvariant::DynamicDeserialize<'a> + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let w = thread::spawn(move || tx.send(async_io::block_on(p.call::<_, R>(m, &b))).unwrap());
        let mut result = None;
        let end = Instant::now() + Duration::from_secs(5);
        while result.is_none() {
            ev.dispatch().unwrap();
            if let Ok(r) = rx.try_recv() {
                result = Some(r.unwrap());
            }
            assert!(Instant::now() < end, "method {m} timed out");
            thread::sleep(Duration::from_millis(1));
        }
        w.join().unwrap();
        result.unwrap()
    }
    #[test]
    fn verifies_item_sender_and_service_before_registering() {
        let ev = EventLoop::new().unwrap();
        let (s, c) = async_io::block_on(async {
            use zbus::{
                Guid,
                connection::{Builder, socket::Channel},
            };
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            let s = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.10")
                .unwrap()
                .serve_at("/org/lawn/Ready", Ready)
                .unwrap()
                .build()
                .await
                .unwrap();
            let c = Builder::authenticated_socket(b, guid)
                .unwrap()
                .p2p()
                .unique_name(":1.11")
                .unwrap()
                .serve_at("/org/freedesktop/DBus", Authority)
                .unwrap()
                .build()
                .await
                .unwrap();
            (Connection::from_native(s), Connection::from_native(c))
        });
        let ready = async_io::block_on(c.native().call_method(
            Some(":1.10"),
            "/org/lawn/Ready",
            Some("org.lawn.Ready"),
            "Ping",
            &(),
        ))
        .unwrap();
        assert!(ready.body().deserialize::<bool>().unwrap());
        let w = StatusNotifierWatcher::new_inner(&ev, Some(s), ":1.11");
        assert!(w.register_service());
        let p = c.proxy(":1.10", PATH, SERVICE);
        for name in [
            "/Item",
            "org.kde.StatusNotifierItem-42-0",
            "org.example.Missing",
        ] {
            let _: () = call(
                &ev,
                p.clone(),
                "RegisterStatusNotifierItem",
                (name.to_owned(),),
            );
        }
        wait(&ev, || {
            w.items().len() == 2 && !w.waiting_items.borrow().contains_key("org.example.Missing")
        });
        let items = w.items();
        assert!(
            items.contains(&":1.11/Item".into())
                && items.contains(&"org.kde.StatusNotifierItem-42-0/StatusNotifierItem".into())
        );
        let props = c.proxy(":1.10", PATH, "org.freedesktop.DBus.Properties");
        let v: zbus::zvariant::OwnedValue = call(
            &ev,
            props,
            "Get",
            (SERVICE, "RegisteredStatusNotifierItems"),
        );
        assert_eq!(Vec::<String>::try_from(v).unwrap(), w.items());
        let _: () = call(&ev, p, "RegisterStatusNotifierItem", ("/Item",));
        assert_eq!(w.items().len(), 2);
        async_io::block_on(c.emit_signal(
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameOwnerChanged",
            &(":1.11", ":1.11", ""),
        ))
        .unwrap();
        wait(&ev, || w.items().len() == 1);
        assert_eq!(
            w.items(),
            vec!["org.kde.StatusNotifierItem-42-0/StatusNotifierItem"]
        );
        assert!(w.is_host_registered());
    }
}
