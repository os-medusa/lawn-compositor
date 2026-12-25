// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use super::dbus_menu::Properties;
use crate::ipc::local_dispatch::LocalEndpoint;
use futures_lite::StreamExt;
use lawn_toolkit::base::{
    dbus::{Connection, MatchRule, Proxy, Slot},
    event_loop::EventLoop,
    signal::{Signal, Subscription},
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::{Rc, Weak},
};
use zbus::zvariant::OwnedValue;
const ROOT: &str = "org.mpris.MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PREFIX: &str = "org.mpris.MediaPlayer2.";
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlaybackStatus {
    #[default]
    Stopped,
    Playing,
    Paused,
}
pub struct MprisPlayer {
    bus: Connection,
    service: String,
    root: Proxy,
    player: Proxy,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    watch: RefCell<Slot>,
    calls: RefCell<HashMap<u64, Slot>>,
    next: Cell<u64>,
    root_ready: Cell<bool>,
    player_ready: Cell<bool>,
    properties: RefCell<[Properties; 2]>,
    metadata: RefCell<Properties>,
    pub changed: Signal<()>,
    pub playback_status_changed: Signal<()>,
}
fn value<T: TryFrom<OwnedValue>>(p: &Properties, k: &str) -> Option<T> {
    p.get(k)?.try_clone().ok()?.try_into().ok()
}
impl MprisPlayer {
    pub fn new(ev: &Rc<EventLoop>, bus: &Connection, service: String) -> Rc<Self> {
        let c = Rc::new(Self {
            bus: bus.clone(),
            root: bus.proxy(&service, PATH, ROOT),
            player: bus.proxy(&service, PATH, PLAYER),
            service,
            endpoint: Default::default(),
            watch: Default::default(),
            calls: Default::default(),
            next: Cell::new(1),
            root_ready: Cell::new(false),
            player_ready: Cell::new(false),
            properties: Default::default(),
            metadata: Default::default(),
            changed: Default::default(),
            playback_status_changed: Default::default(),
        });
        c.endpoint.replace(Some(LocalEndpoint::register(&c, ev)));
        let l = c.endpoint.borrow().as_ref().unwrap().proxy();
        let p = bus.proxy(&c.service, PATH, "org.freedesktop.DBus.Properties");
        let _old = c.watch.replace(bus.spawn(async move {
            let mut stream = p.signals(Some("PropertiesChanged")).await.ok();
            l.post(|c| {
                c.load(0);
                c.load(1);
            });
            if let Some(s) = stream.as_mut() {
                while let Some(m) = s.next().await {
                    if let Ok((iface, props, invalid)) =
                        m.body().deserialize::<(String, Properties, Vec<String>)>()
                    {
                        let x = match iface.as_str() {
                            ROOT => 0,
                            PLAYER => 1,
                            _ => continue,
                        };
                        l.post(move |c| {
                            c.apply(x, props);
                            if !invalid.is_empty() {
                                c.load(x);
                            }
                        });
                    }
                }
            }
        }));
        c
    }
    fn load(&self, x: usize) {
        let local = self.endpoint.borrow().as_ref().unwrap().proxy();
        let p = if x == 0 {
            self.root.clone()
        } else {
            self.player.clone()
        };
        let id = self.next.get();
        self.next.set(id + 1);
        let slot = self.bus.spawn(async move {
            let r = p.get_all().await;
            local.post(move |c| {
                c.calls.borrow_mut().remove(&id);
                if x == 0 {
                    c.root_ready.set(true);
                } else {
                    c.player_ready.set(true);
                }
                c.apply(x, r.unwrap_or_default().into_iter().collect());
            });
        });
        self.calls.borrow_mut().insert(id, slot);
    }
    fn apply(&self, x: usize, p: Properties) {
        let before = self.playback_status();
        let mut old = self.properties.borrow_mut();
        for (k, v) in p {
            if x == 1 && k == "Metadata" {
                self.metadata.replace(
                    v.try_clone()
                        .ok()
                        .and_then(|v| v.try_into().ok())
                        .unwrap_or_default(),
                );
            }
            old[x].insert(k, v);
        }
        drop(old);
        self.changed.emit(());
        if self.playback_status() != before {
            self.playback_status_changed.emit(());
        }
    }
    pub fn service(&self) -> &str {
        &self.service
    }
    pub fn is_ready(&self) -> bool {
        self.root_ready.get() && self.player_ready.get()
    }
    pub fn identity(&self) -> String {
        value(&self.properties.borrow()[0], "Identity").unwrap_or_default()
    }
    pub fn playback_status(&self) -> PlaybackStatus {
        match value::<String>(&self.properties.borrow()[1], "PlaybackStatus").as_deref() {
            Some("Playing") => PlaybackStatus::Playing,
            Some("Paused") => PlaybackStatus::Paused,
            _ => PlaybackStatus::Stopped,
        }
    }
    fn flag(&self, key: &str) -> bool {
        value(&self.properties.borrow()[1], key).unwrap_or(false)
    }
    pub fn can_control(&self) -> bool {
        self.flag("CanControl")
    }
    pub fn can_go_next(&self) -> bool {
        self.flag("CanGoNext")
    }
    pub fn can_go_previous(&self) -> bool {
        self.flag("CanGoPrevious")
    }
    pub fn can_play(&self) -> bool {
        self.flag("CanPlay")
    }
    pub fn can_pause(&self) -> bool {
        self.flag("CanPause")
    }
    pub fn title(&self) -> String {
        value(&self.metadata.borrow(), "xesam:title").unwrap_or_default()
    }
    pub fn artist(&self) -> String {
        let m = self.metadata.borrow();
        value::<Vec<String>>(&m, "xesam:artist")
            .map(|v| v.join(", "))
            .or_else(|| value(&m, "xesam:artist"))
            .unwrap_or_default()
    }
    pub fn art_url(&self) -> String {
        value(&self.metadata.borrow(), "mpris:artUrl").unwrap_or_default()
    }
    fn call(&self, m: &'static str) {
        if !self.can_control() {
            return;
        }
        let p = self.player.clone();
        self.bus
            .native()
            .executor()
            .spawn(
                async move {
                    let _ = p.send(m, &()).await;
                },
                "mpris-command",
            )
            .detach();
    }
    pub fn play(&self) {
        self.call("Play");
    }
    pub fn pause(&self) {
        self.call("Pause");
    }
    pub fn play_pause(&self) {
        self.call("PlayPause");
    }
    pub fn stop(&self) {
        self.call("Stop");
    }
    pub fn next(&self) {
        self.call("Next");
    }
    pub fn previous(&self) {
        self.call("Previous");
    }
}
struct Entry {
    player: Rc<MprisPlayer>,
    active: u64,
    _status: Subscription,
}
pub struct MprisManager {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    bus: Option<Connection>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    watch: RefCell<Slot>,
    entries: RefCell<Vec<Entry>>,
    current: RefCell<Option<Rc<MprisPlayer>>>,
    clock: Cell<u64>,
    current_subscription: RefCell<Option<Subscription>>,
    pub current_changed: Signal<()>,
    pub current_player_changed: Signal<()>,
}
impl MprisManager {
    pub fn new(ev: &Rc<EventLoop>, bus: Option<Connection>) -> Rc<Self> {
        let c = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ev: ev.clone(),
            bus,
            endpoint: Default::default(),
            watch: Default::default(),
            entries: Default::default(),
            current: Default::default(),
            clock: Cell::new(0),
            current_subscription: Default::default(),
            current_changed: Default::default(),
            current_player_changed: Default::default(),
        });
        c.endpoint.replace(Some(LocalEndpoint::register(&c, ev)));
        if let Some(bus) = &c.bus {
            let b = bus.clone();
            let l = c.endpoint.borrow().as_ref().unwrap().proxy();
            let _old = c.watch.replace(bus.spawn(async move {
                let rule = MatchRule {
                    sender: "org.freedesktop.DBus".into(),
                    path: "/org/freedesktop/DBus".into(),
                    interface: "org.freedesktop.DBus".into(),
                    member: "NameOwnerChanged".into(),
                    ..Default::default()
                };
                let mut stream = b.subscribe(&rule).await.ok();
                let p = b.proxy(&rule.sender, &rule.path, &rule.interface);
                let names = p
                    .call::<_, Vec<String>>("ListNames", &())
                    .await
                    .unwrap_or_default();
                l.post(move |c| {
                    for n in names {
                        if n.starts_with(PREFIX) {
                            c.add(n);
                        }
                    }
                });
                if let Some(s) = stream.as_mut() {
                    while let Some(Ok(m)) = s.next().await {
                        if let Ok((n, old, new)) =
                            m.body().deserialize::<(String, String, String)>()
                        {
                            if n.starts_with(PREFIX) {
                                l.post(move |c| {
                                    if old.is_empty() {
                                        c.add(n);
                                    } else if new.is_empty() {
                                        c.remove(&n);
                                    }
                                });
                            }
                        }
                    }
                }
            }));
        }
        c
    }
    pub fn current(&self) -> Option<Rc<MprisPlayer>> {
        self.current.borrow().clone()
    }
    pub fn current_service(&self) -> String {
        self.current()
            .map(|p| p.service.clone())
            .unwrap_or_default()
    }
    pub fn available_services(&self) -> Vec<String> {
        let cur = self.current_service();
        let es = self.entries.borrow();
        let mut others: Vec<_> = es.iter().filter(|e| e.player.service != cur).collect();
        others.sort_by_key(|e| std::cmp::Reverse(e.active));
        let mut out = Vec::new();
        if es.iter().any(|e| e.player.service == cur) {
            out.push(cur);
        }
        out.extend(others.into_iter().map(|e| e.player.service.clone()));
        out
    }
    fn tick(&self) -> u64 {
        let n = self.clock.get() + 1;
        self.clock.set(n);
        n
    }
    fn add(&self, s: String) {
        let n = self.tick();
        if let Some(e) = self
            .entries
            .borrow_mut()
            .iter_mut()
            .find(|e| e.player.service == s)
        {
            e.active = n;
            return;
        }
        let Some(bus) = &self.bus else { return };
        let p = MprisPlayer::new(&self.ev, bus, s);
        self.add_player(p, n);
    }
    fn add_player(&self, p: Rc<MprisPlayer>, active: u64) {
        let s = p.service.clone();
        let w = self.this.clone();
        let status = p.playback_status_changed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.status(&s);
            }
        });
        self.entries.borrow_mut().push(Entry {
            player: p.clone(),
            active,
            _status: status,
        });
        if self
            .current()
            .is_none_or(|p| p.playback_status() != PlaybackStatus::Playing)
        {
            self.show(Some(p));
        }
    }
    fn remove(&self, s: &str) {
        self.entries.borrow_mut().retain(|e| e.player.service != s);
        if self.current_service() == s {
            self.show(self.choose());
        }
    }
    fn status(&self, s: &str) {
        let mut es = self.entries.borrow_mut();
        let Some(e) = es.iter_mut().find(|e| e.player.service == s) else {
            return;
        };
        if e.player.playback_status() == PlaybackStatus::Playing {
            e.active = self.tick();
        }
        drop(es);
        self.show(self.choose());
    }
    fn choose(&self) -> Option<Rc<MprisPlayer>> {
        let cur = self.current();
        let es = self.entries.borrow();
        let present = cur
            .as_ref()
            .is_some_and(|p| es.iter().any(|e| Rc::ptr_eq(p, &e.player)));
        if present
            && cur
                .as_ref()
                .is_some_and(|p| p.playback_status() == PlaybackStatus::Playing)
        {
            return cur;
        }
        if let Some(e) = es
            .iter()
            .filter(|e| e.player.playback_status() == PlaybackStatus::Playing)
            .max_by_key(|e| e.active)
        {
            return Some(e.player.clone());
        }
        if present {
            return cur;
        }
        es.iter().max_by_key(|e| e.active).map(|e| e.player.clone())
    }
    fn show(&self, p: Option<Rc<MprisPlayer>>) {
        let old = self.current();
        if match (&old, &p) {
            (None, None) => true,
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            _ => false,
        } {
            return;
        }
        self.current.replace(p.clone());
        let w = self.this.clone();
        self.current_subscription.replace(p.map(|p| {
            p.changed.connect(move |_| {
                if let Some(c) = w.upgrade() {
                    c.current_player_changed.emit(());
                }
            })
        }));
        self.current_changed.emit(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };
    struct Root(String);
    #[zbus::interface(name = "org.mpris.MediaPlayer2")]
    impl Root {
        #[zbus(property)]
        fn identity(&self) -> &str {
            &self.0
        }
    }
    struct Player(Arc<Mutex<Vec<String>>>);
    #[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
    impl Player {
        #[zbus(property)]
        fn playback_status(&self) -> &str {
            "Stopped"
        }
        #[zbus(property)]
        fn metadata(&self) -> Properties {
            use zbus::zvariant::Value;
            Properties::from([
                (
                    "xesam:title".into(),
                    OwnedValue::try_from(Value::from("Song")).unwrap(),
                ),
                (
                    "xesam:artist".into(),
                    OwnedValue::try_from(Value::from(vec!["A", "B"])).unwrap(),
                ),
                (
                    "mpris:artUrl".into(),
                    OwnedValue::try_from(Value::from("file:///art.png")).unwrap(),
                ),
            ])
        }
        #[zbus(property)]
        fn can_control(&self) -> bool {
            true
        }
        #[zbus(property)]
        fn can_go_next(&self) -> bool {
            true
        }
        fn play_pause(&self) {
            self.0.lock().unwrap().push("PlayPause".into());
        }
        fn pause(&self) {
            self.0.lock().unwrap().push("Pause".into());
        }
    }
    struct Peer {
        player: Rc<MprisPlayer>,
        exporter: Connection,
        calls: Arc<Mutex<Vec<String>>>,
    }
    impl Peer {
        fn new(ev: &Rc<EventLoop>, service: &str, name: &str) -> Self {
            let calls = Arc::new(Mutex::new(vec![]));
            let c = calls.clone();
            let (client, exporter) = async_io::block_on(async {
                use zbus::{
                    Guid,
                    connection::{Builder, socket::Channel},
                };
                let (a, b) = Channel::pair();
                let guid = Guid::generate();
                let exp = Builder::authenticated_socket(a, guid.clone())
                    .unwrap()
                    .p2p()
                    .unique_name(service)
                    .unwrap()
                    .serve_at(PATH, Root(name.into()))
                    .unwrap()
                    .serve_at(PATH, Player(c))
                    .unwrap()
                    .build()
                    .await
                    .unwrap();
                let cli = Builder::authenticated_socket(b, guid)
                    .unwrap()
                    .p2p()
                    .unique_name(":1.50")
                    .unwrap()
                    .build()
                    .await
                    .unwrap();
                (Connection::from_native(cli), Connection::from_native(exp))
            });
            let player = MprisPlayer::new(ev, &client, service.into());
            Self {
                player,
                exporter,
                calls,
            }
        }
        fn status(&self, s: &str) {
            let p = Properties::from([(
                "PlaybackStatus".into(),
                OwnedValue::try_from(zbus::zvariant::Value::from(s.to_owned())).unwrap(),
            )]);
            async_io::block_on(self.exporter.emit_signal(
                PATH,
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                &(PLAYER, p, Vec::<String>::new()),
            ))
            .unwrap();
        }
    }
    #[test]
    fn source_current_player_selection_metadata_and_media_commands() {
        let ev = EventLoop::new().unwrap();
        let c = MprisManager::new(&ev, None);
        assert!(c.current().is_none());
        let music = Peer::new(&ev, ":1.20", "music");
        c.add_player(music.player.clone(), c.tick());
        let until = |f: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(5);
            while !f() {
                ev.dispatch().unwrap();
                assert!(Instant::now() < end);
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        until(&|| music.player.is_ready());
        let p = c.current().unwrap();
        assert_eq!(p.identity(), "music");
        assert_eq!(p.title(), "Song");
        assert_eq!(p.artist(), "A, B");
        assert_eq!(p.art_url(), "file:///art.png");
        assert!(p.can_go_next());
        music.status("Playing");
        until(&|| p.playback_status() == PlaybackStatus::Playing);
        let video = Peer::new(&ev, ":1.21", "video");
        c.add_player(video.player.clone(), c.tick());
        until(&|| video.player.is_ready());
        assert_eq!(c.available_services(), vec![":1.20", ":1.21"]);
        video.status("Playing");
        until(&|| video.player.playback_status() == PlaybackStatus::Playing);
        assert_eq!(c.current_service(), ":1.20");
        music.status("Paused");
        until(&|| c.current_service() == ":1.21");
        c.current().unwrap().play_pause();
        c.current().unwrap().pause();
        until(&|| video.calls.lock().unwrap().len() == 2);
        assert_eq!(&*video.calls.lock().unwrap(), &["PlayPause", "Pause"]);
        c.remove(":1.21");
        assert_eq!(c.current_service(), ":1.20");
        c.remove(":1.20");
        assert!(c.current().is_none());
    }
}
