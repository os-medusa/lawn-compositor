// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Port of tests/shell/notification_service_test.cpp. All bytes, entries and
// DBus traffic are synthetic; default paths are never opened by these tests.
use lawn_compositor::shell::{
    common::{
        applications::{Applications, DesktopEntryPtr},
        file_thread::wait_for_file_thread,
    },
    notification::{
        notification::Notification,
        notification_images::{self, ImageData, ImageHint},
        notification_models::friendly_time,
        notification_server::{self, CloseReason, Request},
        notification_settings::ApplicationMode,
        notifications::{self, Files, Notifications},
    },
};
use lawn_toolkit::{
    base::{
        dbus::Connection, desktop_entry::DesktopEntry, event_loop::EventLoop,
        file::TemporaryDirectory, json::Value, settings::Settings, signal::Signal,
    },
    ui::bitmap::{Bitmap, Format},
};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    future::Future,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};
use zbus::{
    Guid,
    connection::{Builder, socket::Channel},
    zvariant::{OwnedValue, Str, Structure},
};
struct Apps {
    entries: BTreeMap<String, Rc<DesktopEntry>>,
    changed: Signal<()>,
}
impl Apps {
    fn new() -> Rc<Self> {
        let entries = [
            ("org.example.Chat", "Chat", "chat-icon"),
            ("org.example.Mail", "Mail", "mail-icon"),
        ]
        .into_iter()
        .map(|(id, name, icon)| {
            (
                id.into(),
                Rc::new(DesktopEntry {
                    id: id.into(),
                    name: name.into(),
                    icon: icon.into(),
                    entry_type: "Application".into(),
                    ..Default::default()
                }),
            )
        })
        .collect();
        Rc::new(Self {
            entries,
            changed: Signal::default(),
        })
    }
}
impl Applications for Apps {
    fn is_loading(&self) -> bool {
        false
    }
    fn by_id(&self, id: &str) -> Option<DesktopEntryPtr> {
        self.entries.get(id).cloned()
    }
    fn by_path(&self, _: &Path) -> Option<DesktopEntryPtr> {
        None
    }
    fn resolve_window(&self, id: &str, _: &str, _: &str, _: &str) -> Option<DesktopEntryPtr> {
        self.by_id(id)
    }
    fn applications(&self) -> Vec<DesktopEntryPtr> {
        self.entries.values().cloned().collect()
    }
    fn changed(&self) -> &Signal<()> {
        &self.changed
    }
}
struct Ready;
#[zbus::interface(name = "org.lawn.PeerReady")]
impl Ready {
    fn ping(&self) -> bool {
        true
    }
}
struct Fixture {
    ev: Rc<EventLoop>,
    path: PathBuf,
    client: Connection,
    n: Rc<Notifications>,
    _dir: TemporaryDirectory,
}
fn until(ev: &EventLoop, p: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(8);
    while !p() {
        ev.dispatch().unwrap();
        assert!(Instant::now() < end, "timeout");
        std::thread::sleep(Duration::from_millis(1));
    }
}
impl Fixture {
    fn new(settings: Option<&str>, history: Option<&[u8]>) -> Self {
        let ev = EventLoop::new().unwrap();
        let dir = TemporaryDirectory::new().unwrap();
        let path = dir.path().to_owned();
        if let Some(settings) = settings {
            fs::write(path.join("shell.conf"), settings).unwrap();
        }
        if let Some(history) = history {
            fs::write(path.join("history"), history).unwrap();
        }
        let (server, client) = async_io::block_on(async {
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            let s = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.60")
                .unwrap()
                .serve_at("/org/lawn/Ready", Ready)
                .unwrap()
                .build()
                .await
                .unwrap();
            let c = Builder::authenticated_socket(b, guid)
                .unwrap()
                .p2p()
                .unique_name(":1.61")
                .unwrap()
                .build()
                .await
                .unwrap();
            (Connection::from_native(s), Connection::from_native(c))
        });
        let n = Notifications::new(
            &ev,
            Some(server),
            Apps::new(),
            None,
            Files {
                settings: path.join("shell.conf"),
                history: path.join("history"),
                images: path.join("images"),
            },
            None,
        );
        assert!(n.register_services());
        assert!(n.register_services());
        let f = Self {
            ev,
            _dir: dir,
            path,
            client,
            n,
        };
        f.until(|| f.n.settings().is_ready() && f.n.history().is_loaded());
        f
    }
    fn until(&self, p: impl Fn() -> bool) {
        until(&self.ev, p);
    }
    fn run<T: Send + 'static>(&self, f: impl Future<Output = T> + Send + 'static) -> T {
        let h = std::thread::spawn(move || async_io::block_on(f));
        self.until(|| h.is_finished());
        h.join().unwrap()
    }
    fn notify(
        &self,
        summary: &str,
        replace: u32,
        mut hints: notification_server::Hints,
        actions: Vec<String>,
    ) -> u32 {
        hints
            .entry("desktop-entry".into())
            .or_insert_with(|| OwnedValue::from(Str::from("org.example.Chat")));
        let c = self.client.clone();
        let summary = summary.to_owned();
        self.run(async move {
            c.proxy(
                ":1.60",
                notification_server::PATH,
                notification_server::SERVICE,
            )
            .call::<_, u32>(
                "Notify",
                &(
                    "chat",
                    replace,
                    "chat-icon",
                    summary,
                    "body",
                    actions,
                    hints,
                    -1i32,
                ),
            )
            .await
            .unwrap()
        })
    }
    fn call_close(&self, id: u32) -> bool {
        let c = self.client.clone();
        self.run(async move {
            c.proxy(
                ":1.60",
                notification_server::PATH,
                notification_server::SERVICE,
            )
            .call::<_, ()>("CloseNotification", &(id,))
            .await
            .is_ok()
        })
    }
    fn set_dnd(&self, v: bool) {
        let c = self.client.clone();
        self.run(async move {
            c.proxy(":1.60", notifications::PATH, notifications::SERVICE)
                .call::<_, ()>("setDoNotDisturb", &(v,))
                .await
                .unwrap();
        });
    }
}
#[test]
fn exact_service_names_methods_and_folded_replacement() {
    let f = Fixture::new(None, None);
    let c = f.client.clone();
    let (caps, info) = f.run(async move {
        let p = c.proxy(
            ":1.60",
            notification_server::PATH,
            notification_server::SERVICE,
        );
        (
            p.call::<_, Vec<String>>("GetCapabilities", &())
                .await
                .unwrap(),
            p.call::<_, (String, String, String, String)>("GetServerInformation", &())
                .await
                .unwrap(),
        )
    });
    assert_eq!(
        caps,
        [
            "body",
            "body-hyperlinks",
            "body-markup",
            "icon-static",
            "actions",
            "persistence"
        ]
    );
    assert_eq!(
        info,
        (
            "Cutefish".into(),
            "CutefishOS".into(),
            "1.0".into(),
            "1.2".into()
        )
    );
    let actions = vec![
        "default".into(),
        "Open".into(),
        "reply".into(),
        "Reply".into(),
    ];
    let first = f.notify("Progress", 0, HashMap::new(), actions.clone());
    assert_eq!(first, 1);
    f.until(|| f.n.banners().count() == 1);
    let b = f.n.banners().notifications()[0].clone();
    assert_eq!(b.service, ":1.61");
    assert_eq!(b.desktop_entry, "org.example.Chat");
    assert_eq!(b.action_list()[0].key, "reply");
    assert_eq!(
        f.notify("50%", first, HashMap::new(), actions.clone()),
        first
    );
    f.until(|| f.n.banners().notifications()[0].summary == "50%");
    let b2 = f.n.banners().notifications()[0].clone();
    assert_eq!(b2.created, b.created);
    assert!(b2.updated.is_some());
    assert_eq!(f.notify("50%", 0, HashMap::new(), actions), first);
    assert!(f.call_close(first));
    f.until(|| f.n.banners().count() == 0);
    assert!(!f.call_close(first));
    assert_eq!(f.n.history().count(), 0);
    let second = f.notify("again", first, HashMap::new(), vec![]);
    assert_eq!(second, 2);
}
#[test]
fn settings_and_critical_and_suppressed_banners() {
    let f = Fixture::new(
        Some(
            "[Notifications]\nApplications\\org.example.Chat\\Name=Chat\nApplications\\org.example.Chat\\Icon=chat-icon\nApplications\\org.example.Chat\\Mode=2\n",
        ),
        None,
    );
    assert_eq!(
        f.n.settings().application_mode("org.example.Chat"),
        ApplicationMode::Off
    );
    let id = f.notify("Muted", 0, HashMap::new(), vec![]);
    assert!(!f.call_close(id));
    assert_eq!(f.n.banners().count(), 0);
    assert_eq!(f.n.history().count(), 0);
    let c = f.client.clone();
    f.run(async move {
        c.proxy(":1.60", notifications::PATH, notifications::SERVICE)
            .call::<_, ()>("setApplicationMode", &("org.example.Chat", 1i32))
            .await
            .unwrap()
    });
    f.notify("Quiet", 0, HashMap::new(), vec![]);
    f.until(|| f.n.history().count() == 1);
    assert_eq!(f.n.banners().count(), 0);
    f.n.settings().set_application_mode("org.example.Chat", 0);
    f.set_dnd(true);
    f.notify("DND", 0, HashMap::new(), vec![]);
    f.until(|| f.n.history().count() == 2);
    f.notify(
        "Battery",
        0,
        HashMap::from([
            ("urgency".into(), OwnedValue::from(2u8)),
            ("value".into(), OwnedValue::from(40i32)),
        ]),
        vec![],
    );
    f.until(|| f.n.banners().count() == 1);
    assert_eq!(f.n.banners().notifications()[0].urgency, 2);
    assert_eq!(f.n.banners().notifications()[0].value, 40);
    let c = f.client.clone();
    let apps = f.run(async move {
        c.proxy(":1.60", notifications::PATH, notifications::SERVICE)
            .call::<_, Vec<HashMap<String, OwnedValue>>>("applications", &())
            .await
            .unwrap()
    });
    assert_eq!(apps.len(), 1);
    assert_eq!(
        <&str>::try_from(apps[0].get("name").unwrap()).unwrap(),
        "Chat"
    );
    wait_for_file_thread();
    let settings = Settings::new(f.path.join("shell.conf"));
    assert!(settings.bool_value("Notifications/DoNotDisturb", false));
    f.n.banners().set_banners_suppressed(true);
    f.until(|| f.n.banners().count() == 0);
    assert_eq!(f.n.history().count(), 3);
}
#[test]
fn at_most_five_and_expiration_archives_without_actions() {
    let f = Fixture::new(None, None);
    for i in 0..7 {
        f.notify(
            &format!("Note {i}"),
            0,
            HashMap::new(),
            vec!["reply".into(), "Reply".into()],
        );
    }
    f.until(|| f.n.banners().count() == 5 && f.n.history().count() == 2);
    assert_eq!(f.n.banners().notifications()[0].summary, "Note 2");
    assert_eq!(f.n.history().notifications()[0].summary, "Note 1");
    assert!(f.n.history().notifications()[0].actions.is_empty());
    f.n.banners().set_banners_suppressed(true);
    f.until(|| f.n.banners().count() == 0);
    assert_eq!(f.n.history().count(), 7);
}
fn image_hint(data: ImageData) -> OwnedValue {
    OwnedValue::try_from(Structure::from(data)).unwrap()
}
#[test]
fn caches_square_thumbnail_and_validates_raw_image_precedence() {
    let f = Fixture::new(None, None);
    let mut bytes = vec![];
    for _ in 0..(200 * 150) {
        bytes.extend([0x33, 0x66, 0x99, 0xff]);
    }
    let id = f.notify(
        "Photo",
        0,
        HashMap::from([(
            "image-data".into(),
            image_hint((200, 150, 800, true, 8, 4, bytes)),
        )]),
        vec![],
    );
    f.until(|| f.n.banners().count() == 1);
    let path = f.n.banners().notifications()[0].image.clone();
    assert_eq!(
        Path::new(&path).parent(),
        Some(f.path.join("images").as_path())
    );
    let thumb = Bitmap::decode(&fs::read(&path).unwrap());
    assert_eq!(thumb.width(), 132);
    assert_eq!(thumb.height(), 132);
    assert_eq!(thumb.pixel(3, 4), 0xff336699);
    assert_eq!(
        fs::metadata(f.path.join("images"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    f.notify(
        "Broken",
        0,
        HashMap::from([
            (
                "image-data".into(),
                image_hint((10000, 1, 4, true, 8, 4, vec![])),
            ),
            (
                "image-path".into(),
                OwnedValue::from(Str::from("file:///tmp/synthetic-notification.png")),
            ),
        ]),
        vec![],
    );
    f.until(|| f.n.banners().count() == 2);
    assert!(f.n.banners().notifications()[1].image.is_empty());
    f.notify(
        "Named",
        0,
        HashMap::from([(
            "image-path".into(),
            OwnedValue::from(Str::from("file:///tmp/synthetic-notification.png")),
        )]),
        vec![],
    );
    f.until(|| f.n.banners().count() == 3);
    assert_eq!(
        f.n.banners().notifications()[2].image,
        "/tmp/synthetic-notification.png"
    );
    assert!(f.call_close(id));
    wait_for_file_thread();
    assert!(!Path::new(&path).exists());
}
#[test]
fn history_persistence_and_grouping_and_non_json() {
    let legacy=br#"[{"service":":1.42","summary":"Hi","body":"Body","appName":"App","appIcon":"dialog-information","created":1760000000123,"desktopEntry":"org.example.App","image":""},{"service":"S","summary":"","body":"","appName":"","appIcon":"","created":1760000001000,"updated":1760000002000,"desktopEntry":"","image":"/tmp/synthetic-x.png"}]"#;
    let f = Fixture::new(None, Some(legacy));
    let h = f.n.history();
    assert_eq!(h.count(), 2);
    assert_eq!(h.notifications()[0].desktop_entry, "org.example.App");
    assert_eq!(h.notifications()[1].image, "/tmp/synthetic-x.png");
    h.add(&Notification {
        desktop_entry: "org.example.App".into(),
        summary: "New".into(),
        created: Some(1760000003000),
        ..Default::default()
    });
    wait_for_file_thread();
    let index = Value::parse(&fs::read_to_string(f.path.join("history")).unwrap()).unwrap();
    assert_eq!(index.size(), 3);
    assert_eq!(Notification::from_json(&index[0]).summary, "New");
    assert_eq!(
        Notification::from_json(&index[2]).updated,
        Some(1760000002000)
    );
    assert_eq!(
        fs::metadata(f.path.join("history"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    h.remove(vec![0, 2, 2, -1, 12]);
    assert_eq!(h.count(), 1);
    h.clear_all();
    assert_eq!(h.count(), 0);
    let f = Fixture::new(None, Some(b"\0\0\0\x02\0\0\0\x02"));
    assert!(f.n.history().notifications().is_empty());
}
#[test]
fn friendly_times_and_image_prune_limits() {
    let now = 1760000000000i64;
    for (delta, s) in [
        (20_000, "Now"),
        (60_000, "1 minute ago"),
        (5 * 60_000, "5 minutes ago"),
        (90 * 60_000, "2 hours ago"),
        (30 * 3_600_000, "1 day ago"),
        (3 * 86_400_000, "3 days ago"),
    ] {
        assert_eq!(friendly_time(Some(now - delta), now), s);
    }
    assert!(!friendly_time(Some(now - 30 * 86_400_000), now).is_empty());
    let tmp = TemporaryDirectory::new().unwrap();
    let dir = tmp.path().join("images");
    let mut b = Bitmap::new(200, 100, Format::Argb32Premultiplied);
    b.fill(0xff336699);
    let kept = notification_images::save(&dir, &b);
    let orphan = notification_images::save(&dir, &b);
    fs::write(dir.join("note.txt"), b"not ours").unwrap();
    fs::write(dir.join("0a1b2c3d.png"), b"not uuid").unwrap();
    notification_images::prune(&dir, &[kept.clone()]);
    assert!(Path::new(&kept).exists());
    assert!(!Path::new(&orphan).exists());
    assert!(dir.join("note.txt").exists());
    assert!(dir.join("0a1b2c3d.png").exists());
    let outside = tmp.path().join("outside");
    fs::write(&outside, b"do not delete").unwrap();
    notification_images::remove(&dir, &dir.join("../outside").to_string_lossy());
    assert!(outside.exists());
    let hint = ImageHint::from_data((1, 1, 4, true, 8, 4, vec![255, 64, 3, 128])).unwrap();
    assert_eq!(hint.to_bitmap().pixel(0, 0), 0x80802002);
    assert!(ImageHint::from_data((1, 2, 8, true, 8, 4, vec![0; 11])).is_none());
}

#[test]
fn emits_close_and_action_signals_and_custom_dnd_signal() {
    use futures_lite::StreamExt;
    use lawn_toolkit::base::dbus::MatchRule;
    let f = Fixture::new(None, None);
    let mut wire = async_io::block_on(f.client.subscribe(&MatchRule {
        path: notification_server::PATH.into(),
        interface: notification_server::SERVICE.into(),
        ..Default::default()
    }))
    .unwrap();
    let id = f.notify(
        "Visit",
        0,
        HashMap::new(),
        vec!["default".into(), "Open".into()],
    );
    f.until(|| f.n.banners().count() == 1);
    f.n.banners().invoke_default_action(id);
    f.n.banners().close(id);
    let (a, b) = f.run(async move {
        (
            wire.next().await.unwrap().unwrap(),
            wire.next().await.unwrap().unwrap(),
        )
    });
    assert_eq!(a.header().member().unwrap().as_str(), "ActionInvoked");
    assert_eq!(
        a.body().deserialize::<(u32, String)>().unwrap(),
        (id, "default".into())
    );
    assert_eq!(b.header().member().unwrap().as_str(), "NotificationClosed");
    assert_eq!(
        b.body().deserialize::<(u32, u32)>().unwrap(),
        (id, CloseReason::DismissedByUser as u32)
    );
    let mut wire = async_io::block_on(f.client.subscribe(&MatchRule {
        path: notifications::PATH.into(),
        interface: notifications::SERVICE.into(),
        ..Default::default()
    }))
    .unwrap();
    f.set_dnd(true);
    let message = f.run(async move { wire.next().await.unwrap().unwrap() });
    assert_eq!(
        message.header().member().unwrap().as_str(),
        "doNotDisturbChanged"
    );
    let c = f.client.clone();
    let value = f.run(async move {
        c.proxy(
            ":1.60",
            notifications::PATH,
            "org.freedesktop.DBus.Properties",
        )
        .call::<_, OwnedValue>("Get", &(notifications::SERVICE, "doNotDisturb"))
        .await
        .unwrap()
    });
    assert!(bool::try_from(value).unwrap());
}

#[test]
fn pending_close_and_fifo_resolution_before_settings_ready() {
    let ev = EventLoop::new().unwrap();
    let d = TemporaryDirectory::new().unwrap();
    let p = d.path();
    let n = Notifications::new(
        &ev,
        None,
        Apps::new(),
        None,
        Files {
            settings: p.join("settings"),
            history: p.join("history"),
            images: p.join("images"),
        },
        None,
    );
    assert!(!n.register_services());
    let s = n.server();
    let events = Rc::new(std::cell::RefCell::new(vec![]));
    let e = events.clone();
    let _sub = s
        .notification_added
        .connect(move |n| e.borrow_mut().push((n.id, n.summary)));
    let first = s.notify(
        ":1.11",
        Request {
            app_icon: "chat-icon".into(),
            summary: "Slow image".into(),
            hints: HashMap::from([(
                "image-data".into(),
                image_hint((240, 180, 960, true, 8, 4, vec![0; 240 * 180 * 4])),
            )]),
            ..Default::default()
        },
    );
    let second = s.notify(
        ":1.11",
        Request {
            summary: "Fast text".into(),
            ..Default::default()
        },
    );
    assert_eq!((first, second), (1, 2));
    assert!(s.is_open(first));
    assert!(s.close_from_bus(first));
    assert!(events.borrow().is_empty());
    until(&ev, || {
        events.borrow().len() == 2 && n.banners().count() == 1
    });
    assert_eq!(
        *events.borrow(),
        [(first, "Slow image".into()), (second, "Fast text".into())]
    );
    assert!(!s.is_open(first));
    assert_eq!(n.banners().notifications()[0].id, second);
}
