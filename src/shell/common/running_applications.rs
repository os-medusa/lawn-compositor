// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Source application runtime catalogue, per org.cutefish.Application.*.
//! Only the explicitly supplied host connection and trusted TaskManager
//! resolve public app metadata; no ambient session bus or arbitrary launch.
use super::{applications::DesktopEntryPtr, task_manager::TaskManager};
use crate::ipc::local_dispatch::{LocalEndpoint, LocalProxy};
use futures_lite::StreamExt;
use lawn_toolkit::base::{
    dbus::{Connection, MatchRule, Slot},
    dbus_types::VariantMap,
    event_loop::EventLoop,
    signal::{Signal, Subscription},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};
pub const NAME_PREFIX: &str = "org.cutefish.Application.";
pub const PATH: &str = "/org/cutefish/Application";
pub const INTERFACE: &str = "org.cutefish.Application";
const DAEMON_PATH: &str = "/org/freedesktop/DBus";
const DAEMON_IFACE: &str = "org.freedesktop.DBus";
pub fn is_application_name(name: &str) -> bool {
    name.strip_prefix(NAME_PREFIX)
        .is_some_and(|s| !s.is_empty())
}
type Resolver = Rc<dyn Fn(&str, i64) -> Option<DesktopEntryPtr>>;
struct Instance {
    generation: u64,
    app_id: String,
    pid: i64,
    shows: bool,
    have_properties: bool,
    have_pid: bool,
    application: String,
    entry: Option<DesktopEntryPtr>,
    _calls: Vec<Slot>,
}
impl Instance {
    fn new(generation: u64) -> Self {
        Self {
            generation,
            app_id: Default::default(),
            pid: 0,
            shows: false,
            have_properties: false,
            have_pid: false,
            application: Default::default(),
            entry: None,
            _calls: vec![],
        }
    }
    fn pending(&self) -> bool {
        !self.have_properties || !self.have_pid
    }
    fn read_properties(&mut self, properties: VariantMap) {
        if let Some(v) = properties
            .get("AppId")
            .and_then(|v| <&str>::try_from(v).ok())
        {
            self.app_id = v.into();
        }
        if let Some(v) = properties
            .get("ShowsInDock")
            .and_then(|v| bool::try_from(v).ok())
        {
            self.shows = v;
        }
    }
}
pub struct RunningApplications {
    connection: RefCell<Option<Connection>>,
    authority: RefCell<String>,
    resolver: Resolver,
    instances: RefCell<BTreeMap<String, Instance>>,
    order: RefCell<Vec<String>>,
    generation: Cell<u64>,
    endpoint: LocalEndpointPlaceholder,
    owner: RefCell<Option<Slot>>,
    list: RefCell<Option<Slot>>,
    subscription: RefCell<Option<Subscription>>,
    pub changed: Signal<String>,
}
type LocalEndpointPlaceholder = RefCell<Option<LocalEndpoint<RunningApplications>>>;
impl RunningApplications {
    pub fn new(ev: &Rc<EventLoop>, tasks: Rc<TaskManager>) -> Rc<Self> {
        let t = tasks.clone();
        let a = Self::with_resolver(ev, Rc::new(move |id, pid| t.resolve_process(id, pid, id)));
        let w = Rc::downgrade(&a);
        a.subscription
            .replace(Some(tasks.application_source().changed().connect(
                move |_| {
                    if let Some(a) = w.upgrade() {
                        a.reconcile();
                    }
                },
            )));
        a
    }
    fn with_resolver(ev: &Rc<EventLoop>, resolver: Resolver) -> Rc<Self> {
        let a = Rc::new(Self {
            connection: Default::default(),
            authority: DAEMON_IFACE.to_owned().into(),
            resolver,
            instances: Default::default(),
            order: Default::default(),
            generation: 0.into(),
            endpoint: Default::default(),
            owner: Default::default(),
            list: Default::default(),
            subscription: Default::default(),
            changed: Default::default(),
        });
        a.endpoint.replace(Some(LocalEndpoint::register(&a, ev)));
        a
    }
    /// Source constructor accepted an optional bus. Attach exactly once when
    /// host has a verified session connection; otherwise retain empty list.
    pub fn attach(&self, bus: Connection) -> bool {
        self.attach_inner(bus, DAEMON_IFACE)
    }
    fn local(&self) -> LocalProxy<Self> {
        self.endpoint.borrow().as_ref().unwrap().proxy()
    }
    fn attach_inner(&self, bus: Connection, authority: &str) -> bool {
        if self.connection.borrow().is_some() {
            return true;
        }
        let rule = MatchRule {
            sender: authority.into(),
            path: DAEMON_PATH.into(),
            interface: DAEMON_IFACE.into(),
            member: "NameOwnerChanged".into(),
            ..Default::default()
        };
        let Ok(mut stream) = async_io::block_on(bus.subscribe(&rule)) else {
            return false;
        };
        self.connection.replace(Some(bus.clone()));
        self.authority.replace(authority.into());
        let local = self.local();
        self.owner.replace(Some(bus.spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                if let Ok((name, old, new)) =
                    message.body().deserialize::<(String, String, String)>()
                    && is_application_name(&name)
                {
                    local.post(move |a| {
                        if !old.is_empty() {
                            a.remove(&name);
                        }
                        if !new.is_empty() {
                            a.add(&name);
                        }
                    });
                }
            }
        })));
        let local = self.local();
        let proxy = bus.proxy(authority, DAEMON_PATH, DAEMON_IFACE);
        self.list.replace(Some(bus.spawn(async move {
            if let Ok(names) = proxy.call::<_, Vec<String>>("ListNames", &()).await {
                local.post(move |a| {
                    for name in names {
                        if is_application_name(&name) && !a.instances.borrow().contains_key(&name) {
                            a.add(&name);
                        }
                    }
                });
            }
        })));
        true
    }
    pub fn applications(&self) -> Vec<String> {
        let instances = self.instances.borrow();
        let mut list = vec![];
        for name in self.order.borrow().iter() {
            if let Some(i) = instances.get(name)
                && i.shows
                && !i.application.is_empty()
                && !list.contains(&i.application)
            {
                list.push(i.application.clone());
            }
        }
        list
    }
    pub fn shows_in_dock(&self, application: &str) -> bool {
        self.instances
            .borrow()
            .values()
            .any(|i| i.shows && i.application == application)
    }
    pub fn entry(&self, application: &str) -> Option<DesktopEntryPtr> {
        self.instances.borrow().values().find_map(|i| {
            if i.application == application {
                i.entry.clone()
            } else {
                None
            }
        })
    }
    pub fn quit(&self, application: &str) -> bool {
        if application.is_empty() {
            return false;
        }
        let Some(bus) = self.connection.borrow().clone() else {
            return false;
        };
        let names: Vec<_> = self
            .instances
            .borrow()
            .iter()
            .filter(|(_, i)| i.application == application)
            .map(|(n, _)| n.clone())
            .collect();
        // Send no-reply Quit to the runtime service(s) just as source. Only
        // invoked by a trusted Dock action; background discovery never quits.
        for name in &names {
            let proxy = bus.proxy(name, PATH, INTERFACE);
            bus.native()
                .executor()
                .spawn(
                    async move {
                        let _ = proxy.send("Quit", &()).await;
                    },
                    "lawn-running-app-quit",
                )
                .detach();
        }
        !names.is_empty()
    }
    fn announce(&self, before: &str, after: &str) {
        if !before.is_empty() {
            self.changed.emit(before.into());
        }
        if !after.is_empty() && after != before {
            self.changed.emit(after.into());
        }
    }
    fn reconcile(&self) {
        let names = self.order.borrow().clone();
        for n in names {
            self.resolve(&n);
        }
    }
    fn resolve(&self, name: &str) {
        let mut instances = self.instances.borrow_mut();
        let Some(i) = instances.get_mut(name) else {
            return;
        };
        if i.pending() {
            return;
        }
        let before = i.application.clone();
        i.entry = if i.app_id.is_empty() {
            None
        } else {
            (self.resolver)(&i.app_id, i.pid)
        };
        i.application = i
            .entry
            .as_ref()
            .map(|e| e.id.clone())
            .unwrap_or_else(|| i.app_id.clone());
        let after = if i.shows {
            i.application.clone()
        } else {
            String::new()
        };
        drop(instances);
        self.announce(&before, &after);
    }
    fn remove(&self, name: &str) {
        let Some(i) = self.instances.borrow_mut().remove(name) else {
            return;
        };
        self.order.borrow_mut().retain(|n| n != name);
        if i.shows {
            self.announce(&i.application, "");
        }
    }
    fn begin_instance(&self, name: &str) -> u64 {
        self.remove(name);
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        self.instances
            .borrow_mut()
            .insert(name.into(), Instance::new(generation));
        self.order.borrow_mut().push(name.into());
        generation
    }
    fn properties(&self, name: &str, generation: u64, properties: VariantMap, initial: bool) {
        let mut instances = self.instances.borrow_mut();
        let Some(i) = instances
            .get_mut(name)
            .filter(|i| i.generation == generation)
        else {
            return;
        };
        let before = if i.shows {
            i.application.clone()
        } else {
            String::new()
        };
        i.read_properties(properties);
        if initial {
            i.have_properties = true;
        }
        let pending = i.pending();
        drop(instances);
        if !pending {
            self.resolve(name);
        } else if !initial {
            self.announce(&before, "");
        }
    }
    fn pid(&self, name: &str, generation: u64, pid: u32) {
        let mut instances = self.instances.borrow_mut();
        let Some(i) = instances
            .get_mut(name)
            .filter(|i| i.generation == generation)
        else {
            return;
        };
        i.pid = i64::from(pid);
        i.have_pid = true;
        drop(instances);
        self.resolve(name);
    }
    fn add(&self, name: &str) {
        let Some(bus) = self.connection.borrow().clone() else {
            return;
        };
        let g = self.begin_instance(name);
        let mut calls = vec![];
        let proxy = bus.proxy(name, PATH, INTERFACE);
        let local = self.local();
        let n = name.to_owned();
        let p = proxy.clone();
        calls.push(bus.spawn(async move {
            let props = p.get_all().await.unwrap_or_default();
            local.post(move |a| a.properties(&n, g, props, true));
        }));
        let local = self.local();
        let n = name.to_owned();
        let p = bus.proxy(self.authority.borrow().as_str(), DAEMON_PATH, DAEMON_IFACE);
        calls.push(bus.spawn(async move {
            let pid = p
                .call::<_, u32>("GetConnectionUnixProcessID", &(&n,))
                .await
                .unwrap_or_default();
            local.post(move |a| a.pid(&n, g, pid));
        }));
        let local = self.local();
        let n = name.to_owned();
        // Match PropertiesChanged against the unique owner returned by
        // the actual daemon, not a sender-supplied well-known string.
        let daemon = bus.proxy(self.authority.borrow().as_str(), DAEMON_PATH, DAEMON_IFACE);
        let conn = bus.clone();
        calls.push(bus.spawn(async move {
            let Ok(owner) = daemon.call::<_, String>("GetNameOwner", &(&n,)).await else {
                return;
            };
            if !owner.starts_with(':') {
                return;
            }
            let rule = MatchRule {
                sender: owner,
                path: PATH.into(),
                interface: "org.freedesktop.DBus.Properties".into(),
                member: "PropertiesChanged".into(),
                ..Default::default()
            };
            let Ok(mut stream) = conn.subscribe(&rule).await else {
                return;
            };
            while let Some(Ok(m)) = stream.next().await {
                if let Ok((iface, props, _)) =
                    m.body().deserialize::<(String, VariantMap, Vec<String>)>()
                    && iface == INTERFACE
                {
                    let n = n.clone();
                    local.post(move |a| a.properties(&n, g, props, false));
                }
            }
        }));
        if let Some(i) = self
            .instances
            .borrow_mut()
            .get_mut(name)
            .filter(|i| i.generation == g)
        {
            i._calls = calls;
        }
    }
}
#[cfg(test)]
impl RunningApplications {
    pub(crate) fn fixture_instance(&self, name: &str, app_id: &str, pid: u32, shows: bool) {
        use lawn_toolkit::base::dbus_types::{Value, Variant};
        let g = self.begin_instance(name);
        let mut p = VariantMap::new();
        p.insert(
            "AppId".into(),
            Variant::try_from(Value::from(app_id)).unwrap(),
        );
        p.insert("ShowsInDock".into(), Variant::from(shows));
        self.properties(name, g, p, true);
        self.pid(name, g, pid);
    }
    pub(crate) fn fixture_remove(&self, name: &str) {
        self.remove(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lawn_toolkit::base::{
        dbus_types::{Value, Variant},
        desktop_entry::DesktopEntry,
    };
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicU32, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };
    const APP: &str = "org.cutefish.Application.Fixture";
    struct Daemon;
    #[zbus::interface(name = "org.freedesktop.DBus")]
    impl Daemon {
        #[zbus(name = "ListNames")]
        fn list_names(&self) -> Vec<String> {
            vec![
                APP.into(),
                "org.cutefish.Application.".into(),
                "org.example.Other".into(),
            ]
        }
        #[zbus(name = "GetConnectionUnixProcessID")]
        fn get_pid(&self, name: &str) -> u32 {
            assert_eq!(name, APP);
            4321
        }
        #[zbus(name = "GetNameOwner")]
        fn get_name_owner(&self, _name: &str) -> String {
            ":1.61".into()
        }
    }
    struct App {
        shows: Arc<AtomicBool>,
        quits: Arc<AtomicU32>,
    }
    #[zbus::interface(name = "org.cutefish.Application")]
    impl App {
        #[zbus(property, name = "AppId")]
        fn app_id(&self) -> &str {
            "fixture-runtime"
        }
        #[zbus(property, name = "ShowsInDock")]
        fn shows_in_dock(&self) -> bool {
            self.shows.load(Ordering::Relaxed)
        }
        #[zbus(name = "Quit")]
        fn quit(&self) {
            self.quits.fetch_add(1, Ordering::SeqCst);
        }
    }
    fn pump(ev: &EventLoop, mut done: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(5);
        while !done() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn properties(id: &str, shows: bool) -> VariantMap {
        let mut m = VariantMap::new();
        m.insert("AppId".into(), Variant::try_from(Value::from(id)).unwrap());
        m.insert("ShowsInDock".into(), Variant::from(shows));
        m
    }
    #[test]
    fn peer_catalog_list_names_properties_show_toggle_owner_removal_and_quit() {
        use zbus::{
            Guid,
            connection::{Builder, socket::Channel},
        };
        let ev = EventLoop::new().unwrap();
        let shows = Arc::new(AtomicBool::new(true));
        let quits = Arc::new(AtomicU32::new(0));
        let (server, client) = async_io::block_on(async {
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            let server = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.61")
                .unwrap()
                .serve_at(DAEMON_PATH, Daemon)
                .unwrap()
                .serve_at(
                    PATH,
                    App {
                        shows: shows.clone(),
                        quits: quits.clone(),
                    },
                )
                .unwrap()
                .build()
                .await
                .unwrap();
            let client = Builder::authenticated_socket(b, guid)
                .unwrap()
                .p2p()
                .unique_name(":1.62")
                .unwrap()
                .build()
                .await
                .unwrap();
            (
                Connection::from_native(server),
                Connection::from_native(client),
            )
        });
        let a = RunningApplications::with_resolver(
            &ev,
            Rc::new(|id, pid| {
                assert_eq!(id, "fixture-runtime");
                assert_eq!(pid, 4321);
                Some(Rc::new(DesktopEntry {
                    id: "fixture-desktop".into(),
                    name: "Fixture".into(),
                    ..Default::default()
                }))
            }),
        );
        assert!(a.applications().is_empty());
        assert!(a.attach_inner(client, ":1.61"));
        pump(&ev, || a.shows_in_dock("fixture-desktop"));
        assert_eq!(a.applications(), ["fixture-desktop"]);
        assert_eq!(a.entry("fixture-desktop").unwrap().name, "Fixture");
        assert!(!a.quit("missing"));
        assert!(a.quit("fixture-desktop"));
        pump(&ev, || quits.load(Ordering::SeqCst) == 1);
        shows.store(false, Ordering::Relaxed);
        let mut tries = 0;
        while a.shows_in_dock("fixture-desktop") && tries < 20 {
            async_io::block_on(server.emit_signal(
                PATH,
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                &(
                    INTERFACE,
                    properties("fixture-runtime", false),
                    Vec::<String>::new(),
                ),
            ))
            .unwrap();
            for _ in 0..8 {
                ev.dispatch().unwrap();
                thread::sleep(Duration::from_millis(1));
            }
            tries += 1;
        }
        assert!(!a.shows_in_dock("fixture-desktop"));
        assert!(a.applications().is_empty());
        assert!(a.entry("fixture-desktop").is_some());
        shows.store(true, Ordering::Relaxed);
        async_io::block_on(server.emit_signal(
            PATH,
            "org.freedesktop.DBus.Properties",
            "PropertiesChanged",
            &(
                INTERFACE,
                properties("fixture-runtime", true),
                Vec::<String>::new(),
            ),
        ))
        .unwrap();
        pump(&ev, || a.shows_in_dock("fixture-desktop"));
        async_io::block_on(server.emit_signal(
            DAEMON_PATH,
            DAEMON_IFACE,
            "NameOwnerChanged",
            &(APP, ":1.61", ""),
        ))
        .unwrap();
        pump(&ev, || a.applications().is_empty());
        assert!(a.entry("fixture-desktop").is_none());
        assert!(!a.quit("fixture-desktop"));
    }
    #[test]
    fn generations_do_not_apply_old_property_or_pid_after_replacement() {
        let ev = EventLoop::new().unwrap();
        let a = RunningApplications::with_resolver(&ev, Rc::new(|_, _| None));
        let old = a.begin_instance(APP);
        a.properties(APP, old, properties("old", true), true);
        let new = a.begin_instance(APP);
        a.pid(APP, old, 1);
        a.properties(APP, old, properties("old", true), true);
        assert!(a.applications().is_empty());
        a.pid(APP, new, 2);
        a.properties(APP, new, properties("new", true), true);
        assert_eq!(a.applications(), ["new"]);
        a.properties(APP, old, properties("old", true), false);
        assert_eq!(a.applications(), ["new"]);
        let b = a.begin_instance("org.cutefish.Application.Second");
        a.pid("org.cutefish.Application.Second", b, 3);
        a.properties(
            "org.cutefish.Application.Second",
            b,
            properties("new", true),
            true,
        );
        assert_eq!(a.applications(), ["new"]);
        a.remove(APP);
        assert_eq!(a.applications(), ["new"]);
    }
}
