// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Canonical registrar, where the foreign window id is scoped to its bus owner.
#![allow(non_snake_case)]
use crate::ipc::local_dispatch::{LocalEndpoint, LocalProxy};
use futures_lite::StreamExt;
use lawn_toolkit::base::{
    dbus::{Connection, MatchRule, Object, Slot},
    event_loop::EventLoop,
    signal::Signal,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};
use zbus::{message::Header, object_server::ResponseDispatchNotifier, zvariant::OwnedObjectPath};
pub const SERVICE: &str = "com.canonical.AppMenu.Registrar";
pub const PATH: &str = "/com/canonical/AppMenu/Registrar";
const AUTH: &str = "org.freedesktop.DBus";
const AUTH_PATH: &str = "/org/freedesktop/DBus";
#[derive(Clone, Debug, PartialEq, Eq)]
struct Registration {
    window_id: u32,
    service: String,
    path: String,
    pid: u32,
}
pub struct AppMenuRegistrar {
    bus: Connection,
    authority: RefCell<String>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    object: RefCell<Option<Object<Wire>>>,
    watch: RefCell<Slot>,
    registrations: RefCell<Vec<Registration>>,
    calls: RefCell<HashMap<u64, Slot>>,
    next: Cell<u64>,
    pub window_registered: Signal<(u32, String, String)>,
    pub window_unregistered: Signal<u32>,
}
impl AppMenuRegistrar {
    pub fn new(ev: &Rc<EventLoop>, bus: &Connection) -> Rc<Self> {
        let s = Rc::new(Self {
            bus: bus.clone(),
            authority: RefCell::new(AUTH.into()),
            endpoint: Default::default(),
            object: Default::default(),
            watch: Default::default(),
            registrations: Default::default(),
            calls: Default::default(),
            next: Cell::new(0),
            window_registered: Default::default(),
            window_unregistered: Default::default(),
        });
        s.endpoint.replace(Some(LocalEndpoint::register(&s, ev)));
        s
    }
    fn local(&self) -> LocalProxy<Self> {
        self.endpoint.borrow().as_ref().unwrap().proxy()
    }
    pub fn register_service(&self) -> bool {
        self.register_service_inner(AUTH)
    }
    fn register_service_inner(&self, authority: &str) -> bool {
        if self.object.borrow().is_some() {
            return true;
        }
        self.authority.replace(authority.into());
        let wire = Wire {
            local: self.local(),
            bus: self.bus.clone(),
        };
        let Ok(object) = async_io::block_on(Object::publish(&self.bus, PATH, wire)) else {
            return false;
        };
        if !async_io::block_on(self.bus.request_name(SERVICE)).unwrap_or(false) {
            let _ = async_io::block_on(object.unpublish());
            return false;
        }
        let loc = self.local();
        let rule = MatchRule {
            sender: authority.into(),
            path: AUTH_PATH.into(),
            interface: AUTH.into(),
            member: "NameOwnerChanged".into(),
            ..Default::default()
        };
        if let Ok(mut stream) = async_io::block_on(self.bus.subscribe(&rule)) {
            let _old = self.watch.replace(self.bus.spawn(async move {
                while let Some(Ok(msg)) = stream.next().await {
                    if let Ok((name, _, new)) = msg.body().deserialize::<(String, String, String)>()
                    {
                        if new.is_empty() {
                            loc.post(move |c| c.owner_gone(&name));
                        }
                    }
                }
            }));
        }
        self.object.replace(Some(object));
        true
    }
    fn register(&self, sender: String, id: u32, path: String) {
        if sender.is_empty() || path.is_empty() {
            return;
        }
        let mut v = self.registrations.borrow_mut();
        v.retain(|r| r.service != sender || r.window_id != id);
        v.push(Registration {
            window_id: id,
            service: sender.clone(),
            path: path.clone(),
            pid: 0,
        });
        drop(v);
        let local = self.local();
        let call = self.next.get() + 1;
        self.next.set(call);
        let sender_arg = sender.clone();
        let slot = self
            .bus
            .proxy(&self.authority.borrow(), AUTH_PATH, AUTH)
            .call_async(
                "GetConnectionUnixProcessID",
                (sender_arg,),
                move |r: lawn_toolkit::base::dbus::Reply<u32>| {
                    local.post(move |c| {
                        c.calls.borrow_mut().remove(&call);
                        c.resolved(sender, id, path, r.unwrap_or(0));
                    });
                },
            );
        self.calls.borrow_mut().insert(call, slot);
    }
    fn resolved(&self, sender: String, id: u32, path: String, pid: u32) {
        let mut v = self.registrations.borrow_mut();
        if let Some(r) = v
            .iter_mut()
            .rev()
            .find(|r| r.window_id == id && r.service == sender && r.path == path)
        {
            r.pid = pid;
            drop(v);
            self.window_registered.emit((id, sender, path));
        }
    }
    fn unregister(&self, sender: &str, id: u32) {
        let mut v = self.registrations.borrow_mut();
        if let Some(i) = v
            .iter()
            .rposition(|r| r.window_id == id && (sender.is_empty() || r.service == sender))
        {
            v.remove(i);
            drop(v);
            self.window_unregistered.emit(id);
        }
    }
    fn owner_gone(&self, owner: &str) {
        let ids: Vec<_> = self
            .registrations
            .borrow()
            .iter()
            .rev()
            .filter(|r| r.service == owner)
            .map(|r| r.window_id)
            .collect();
        for id in ids {
            self.unregister(owner, id);
        }
    }
    pub fn menu_for_window(&self, id: u32) -> (String, OwnedObjectPath) {
        self.registrations
            .borrow()
            .iter()
            .rev()
            .find(|r| r.window_id == id)
            .map(|r| {
                (
                    r.service.clone(),
                    OwnedObjectPath::try_from(r.path.clone())
                        .unwrap_or_else(|_| OwnedObjectPath::try_from("/").unwrap()),
                )
            })
            .unwrap_or_else(|| (String::new(), OwnedObjectPath::try_from("/").unwrap()))
    }
    pub fn service_for_pid(&self, pid: u32) -> String {
        if pid == 0 {
            return String::new();
        }
        self.registrations
            .borrow()
            .iter()
            .rev()
            .find(|r| r.pid == pid)
            .map(|r| r.service.clone())
            .unwrap_or_default()
    }
    pub fn path_for_pid(&self, pid: u32) -> String {
        if pid == 0 {
            return String::new();
        }
        self.registrations
            .borrow()
            .iter()
            .rev()
            .find(|r| r.pid == pid)
            .map(|r| r.path.clone())
            .unwrap_or_default()
    }
}
impl Drop for AppMenuRegistrar {
    fn drop(&mut self) {
        if self.object.get_mut().is_some() {
            let _ = async_io::block_on(self.bus.release_name(SERVICE));
        }
    }
}
struct Wire {
    local: LocalProxy<AppMenuRegistrar>,
    bus: Connection,
}
#[zbus::interface(name = "com.canonical.AppMenu.Registrar")]
impl Wire {
    async fn register_window(
        &self,
        windowId: u32,
        menuObjectPath: OwnedObjectPath,
        #[zbus(header)] header: Header<'_>,
    ) -> ResponseDispatchNotifier<()> {
        let sender = header.sender().map(ToString::to_string).unwrap_or_default();
        let (result, dispatched) = ResponseDispatchNotifier::new(());
        let local = self.local.clone();
        self.bus
            .native()
            .executor()
            .spawn(
                async move {
                    dispatched.await;
                    local.post(move |c| c.register(sender, windowId, menuObjectPath.to_string()));
                },
                "app-menu-registered",
            )
            .detach();
        result
    }
    async fn unregister_window(
        &self,
        windowId: u32,
        #[zbus(header)] header: Header<'_>,
    ) -> ResponseDispatchNotifier<()> {
        let sender = header.sender().map(ToString::to_string).unwrap_or_default();
        let (result, dispatched) = ResponseDispatchNotifier::new(());
        let local = self.local.clone();
        self.bus
            .native()
            .executor()
            .spawn(
                async move {
                    dispatched.await;
                    local.post(move |c| c.unregister(&sender, windowId));
                },
                "app-menu-unregistered",
            )
            .detach();
        result
    }
    #[zbus(out_args("service", "menuObjectPath"))]
    async fn get_menu_for_window(&self, windowId: u32) -> (String, OwnedObjectPath) {
        self.local
            .call(move |c| c.menu_for_window(windowId))
            .await
            .unwrap_or_else(|| (String::new(), OwnedObjectPath::try_from("/").unwrap()))
    }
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
        #[zbus(name = "GetConnectionUnixProcessID")]
        fn get_connection_unix_process_id(&self, sender: String) -> u32 {
            assert_eq!(sender, ":1.11");
            42
        }
    }
    fn wait(ev: &EventLoop, cond: impl Fn() -> bool) {
        let until = Instant::now() + Duration::from_secs(5);
        while !cond() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < until, "registrar timeout");
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn call<B, R>(ev: &EventLoop, p: Proxy, m: &'static str, b: B) -> R
    where
        B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
        R: for<'a> zbus::zvariant::DynamicDeserialize<'a> + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let worker =
            thread::spawn(move || tx.send(async_io::block_on(p.call::<_, R>(m, &b))).unwrap());
        let mut out = None;
        let until = Instant::now() + Duration::from_secs(5);
        while out.is_none() {
            ev.dispatch().unwrap();
            if let Ok(v) = rx.try_recv() {
                out = Some(v.unwrap());
            }
            assert!(Instant::now() < until, "missing reply {m}");
            thread::sleep(Duration::from_millis(1));
        }
        worker.join().unwrap();
        out.unwrap()
    }
    use lawn_toolkit::base::dbus::Proxy;
    #[test]
    fn original_registrar_pid_newest_and_owner_leaving() {
        let ev = EventLoop::new().unwrap();
        let (server, client) = async_io::block_on(async {
            use zbus::{
                Guid,
                connection::{Builder, socket::Channel},
            };
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            let server = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.10")
                .unwrap()
                .serve_at("/org/lawn/Ready", Ready)
                .unwrap()
                .build()
                .await
                .unwrap();
            let client = Builder::authenticated_socket(b, guid)
                .unwrap()
                .p2p()
                .unique_name(":1.11")
                .unwrap()
                .serve_at(AUTH_PATH, Authority)
                .unwrap()
                .build()
                .await
                .unwrap();
            (
                Connection::from_native(server),
                Connection::from_native(client),
            )
        });
        let ready = async_io::block_on(client.native().call_method(
            Some(":1.10"),
            "/org/lawn/Ready",
            Some("org.lawn.Ready"),
            "Ping",
            &(),
        ))
        .unwrap();
        assert!(ready.body().deserialize::<bool>().unwrap());
        let c = AppMenuRegistrar::new(&ev, &server);
        assert!(c.register_service_inner(":1.11"));
        let reg = Rc::new(RefCell::new(vec![]));
        let r = reg.clone();
        let _reg = c.window_registered.connect(move |v| r.borrow_mut().push(v));
        let gone = Rc::new(RefCell::new(vec![]));
        let g = gone.clone();
        let _gone = c
            .window_unregistered
            .connect(move |id| g.borrow_mut().push(id));
        let p = client.proxy(":1.10", PATH, SERVICE);
        for (id, path) in [(7, "/menu/7"), (8, "/menu/8")] {
            let _: () = call(
                &ev,
                p.clone(),
                "RegisterWindow",
                (id as u32, OwnedObjectPath::try_from(path).unwrap()),
            );
        }
        wait(&ev, || reg.borrow().len() == 2);
        assert_eq!(c.service_for_pid(42), ":1.11");
        assert_eq!(c.path_for_pid(42), "/menu/8");
        let (s, o): (String, OwnedObjectPath) = call(&ev, p.clone(), "GetMenuForWindow", (7u32,));
        assert_eq!((s, o.to_string()), (":1.11".into(), "/menu/7".into()));
        let _: () = call(&ev, p.clone(), "UnregisterWindow", (8u32,));
        wait(&ev, || c.path_for_pid(42) == "/menu/7");
        assert_eq!(&*gone.borrow(), &[8]);
        async_io::block_on(client.emit_signal(
            AUTH_PATH,
            AUTH,
            "NameOwnerChanged",
            &(":1.11", ":1.11", ""),
        ))
        .unwrap();
        wait(&ev, || gone.borrow().len() == 2);
        assert_eq!(&*gone.borrow(), &[8, 7]);
        assert_eq!(c.path_for_pid(42), "");
        let (s, o): (String, OwnedObjectPath) = call(&ev, p, "GetMenuForWindow", (7u32,));
        assert_eq!((s, o.to_string()), ("".into(), "/".into()));
    }
}
