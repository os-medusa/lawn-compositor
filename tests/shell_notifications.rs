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

#[test]
fn native_frame_registry_curve_and_banner_timeouts_stack_hover() {
    use lawn_compositor::shell::notification::{
        notification_motion::{MOTION_DURATION, Tween, motion_easing, out_cubic},
        notification_popups::{Banner, NotificationPopups},
    };
    use lawn_toolkit::{
        base::geometry::{Point, Rect},
        ui::frame_client::FrameClients,
    };
    assert_eq!(motion_easing(0.), 0.);
    assert_eq!(motion_easing(1.), 1.);
    assert!((motion_easing(0.2) - 0.5960).abs() < 1e-3);
    assert!((motion_easing(0.5) - 0.9341).abs() < 1e-3);
    assert!((out_cubic(0.5) - 0.875).abs() < 1e-9);
    let frames = FrameClients::new(|| {});
    let tween = Tween::new(Some(&frames), MOTION_DURATION, motion_easing);
    tween.snap(50.);
    tween.set_target(150., true);
    frames.tick(1_000_000_000);
    assert_eq!(tween.value(), 50.);
    frames.tick(1_190_000_000);
    assert!(tween.value() > 143. && tween.value() < 144.);
    frames.tick(1_380_000_000);
    assert_eq!(tween.value(), 150.);
    assert!(!tween.is_ticking());
    let f = Fixture::new(None, None);
    let e = f.ev.clone();
    let m = f.n.banners().clone();
    let frames_ref = frames.clone();
    let popups = NotificationPopups::new(
        &f.ev,
        f.n.banners().clone(),
        Rc::new(move |n| Banner::new(&e, m.clone(), n, Some(&frames_ref), 150)),
    );
    popups.set_work_area(Some(Rect::new(0, 32, 1440, 840)));
    f.ev.dispatch().unwrap();
    let s = f.n.server();
    let short = s.notify(
        ":1.60",
        Request {
            summary: "Short".into(),
            expire_timeout: 1000,
            ..Default::default()
        },
    );
    let long = s.notify(
        ":1.60",
        Request {
            summary: "Long".into(),
            expire_timeout: 9000,
            ..Default::default()
        },
    );
    let sticky = s.notify(
        ":1.60",
        Request {
            summary: "Sticky".into(),
            expire_timeout: 0,
            ..Default::default()
        },
    );
    let critical = s.notify(
        ":1.60",
        Request {
            summary: "Critical".into(),
            hints: HashMap::from([("urgency".into(), OwnedValue::from(2u8))]),
            ..Default::default()
        },
    );
    f.until(|| popups.banners().len() == 4);
    let rows = popups.banners();
    assert_eq!(
        rows.iter().map(|r| r.id()).collect::<Vec<_>>(),
        [short, long, sticky, critical]
    );
    assert_eq!(rows[0].timeout(), Duration::from_secs(3));
    assert_eq!(rows[1].timeout(), Duration::from_secs(9));
    assert_eq!(rows[2].timeout(), Duration::ZERO);
    assert_eq!(rows[3].timeout(), Duration::ZERO);
    assert_eq!(rows[3].stack_position(), Point::new(1072, 40));
    assert_eq!(rows[3].window_position(), Point::new(1057, 30));
    assert!(!rows[0].is_shown());
    assert!(!rows[0].is_timer_running());
    assert!(rows[1].is_shown());
    assert!(rows[1].is_timer_running());
    rows[1].set_hovered_with_close(true);
    assert!(!rows[1].is_timer_running());
    rows[1].set_hovered_with_close(false);
    assert!(rows[1].is_timer_running());
    rows[3].click_close();
    f.until(|| popups.banners().len() == 3);
    assert!(rows[0].is_shown());
    assert!(rows[0].is_timer_running());
    rows[0].set_hovered_with_close(true);
    assert!(!rows[0].is_timer_running());
    rows[0].set_hovered_with_close(false);
    f.until(|| popups.banners().len() == 2);
    assert!(f.n.history().notifications().iter().any(|n| n.id == short));
}
#[test]
fn centre_collapses_fans_out_and_commits_pending_removals() {
    use lawn_compositor::shell::notification::notification_centre::{
        NotificationCentre, placement_for,
    };
    use lawn_toolkit::base::geometry::{Point, Rect};
    let f = Fixture::new(None, None);
    let h = f.n.history();
    for (app, summary) in [
        ("Mail", "Mail 1"),
        ("Chat", "Chat 1"),
        ("Chat", "Chat 2"),
        ("Chat", "Chat 3"),
    ] {
        h.add(&Notification {
            app_name: app.into(),
            summary: summary.into(),
            ..Default::default()
        });
    }
    let c = NotificationCentre::new(
        &f.ev,
        h.clone(),
        f.n.banners().clone(),
        Rc::new(|_, d| if d { 140. } else { 80. }),
    );
    let r = placement_for(
        Some(Rect::new(0, 0, 1440, 960)),
        Rect::new(0, 32, 1440, 840),
        Point::new(1320, 32),
    );
    assert_eq!(r, Rect::new(1036, 32, 404, 840));
    c.set_view(0., 840.);
    c.open(1, r);
    assert!(c.is_open());
    assert!(f.n.banners().banners_suppressed());
    let rows = c.rows();
    assert_eq!(rows[0].notification().summary, "Chat 3");
    assert!(rows[0].is_stacked());
    assert_eq!(rows[0].stack_count.get(), 2);
    assert_eq!(rows[0].peek_count(), 2);
    assert_eq!(rows[0].target_height(), 104.);
    assert!(!rows[1].is_shown());
    assert_eq!(rows[3].target_y(), 116.);
    assert_eq!(c.live_count(), 4);
    c.set_expanded("chat", true);
    assert!(c.is_in_motion());
    assert_eq!(rows[0].target_y(), 48.);
    assert!(rows[1].is_shown());
    assert_eq!(c.group_headers().len(), 1);
    assert!(c.group_headers()[0].shown);
    c.set_expanded("chat", false);
    assert!(rows[0].is_stacked());
    c.toggle_detail(3);
    assert!(rows[3].detailed.get());
    c.dismiss_row(3);
    assert!(rows[3].dismissing.get());
    assert_eq!(h.count(), 4);
    f.until(|| rows[3].gone.get());
    assert_eq!(h.count(), 4);
    f.until(|| h.count() == 3);
    c.set_expanded("chat", true);
    c.toggle_detail(1);
    c.dismiss_row(1);
    assert_eq!(h.count(), 3);
    c.close();
    assert_eq!(h.count(), 2);
    assert!(!c.is_expanded("chat"));
    assert!(!f.n.banners().banners_suppressed());
    c.open(1, r);
    assert!(c.rows()[0].is_stacked());
    assert!(!c.rows()[0].detailed.get());
    c.dismiss_all();
    f.until(|| h.count() == 0);
    assert_eq!(c.live_count(), 0);
}

#[test]
fn markup_to_toolkit_spans_and_ink_and_clear_control() {
    use lawn_compositor::shell::notification::{
        notification_card::styled_text_spans,
        notification_controls::{ClearButton, ClearKind, ink_is_dark, ink_on, rgba},
    };
    use lawn_toolkit::ui::{event::MouseButton, frame_client::FrameClients, geometry::Color};
    let link = Color {
        r: 1,
        g: 2,
        b: 3,
        a: 255,
    };
    let spans = styled_text_spans(
        "A <b>bold</b> &amp; <a href=\"x\">link</a><br/>next &#x263A;",
        link,
    );
    assert_eq!(
        spans.iter().map(|s| s.text.as_str()).collect::<String>(),
        "A bold & link\nnext ☺"
    );
    assert_eq!(spans[1].weight, 700);
    assert_eq!(spans[1].text, "bold");
    assert_eq!(spans[3].link, "x");
    assert_eq!(spans[3].color.as_ref().unwrap().fixed_color(), Some(link));
    let spans = styled_text_spans(
        "<i>it</i><u>under</u><a href='https://e.org/a b'>go</a>",
        link,
    );
    assert_eq!(spans.len(), 3);
    assert!(spans[0].italic);
    assert!(spans[1].underline);
    assert!(!spans[1].italic);
    assert_eq!(spans[2].link, "https://e.org/a b");
    assert!(!ink_is_dark(rgba(
        240. / 255.,
        240. / 255.,
        240. / 255.,
        0.82
    )));
    assert!(ink_is_dark(rgba(77. / 255., 77. / 255., 77. / 255., 0.65)));
    assert!(ink_is_dark(Color::rgb(0x2c2c2d)));
    assert_eq!(
        ink_on(Color::rgb(0xffffff), 0.06),
        Color {
            r: 0,
            g: 0,
            b: 0,
            a: 15
        }
    );
    let frames = FrameClients::new(|| {});
    let button = ClearButton::new(ClearKind::CardClose, Some(&frames));
    button.set_confirm(true);
    let clicks = Rc::new(std::cell::Cell::new(0));
    let c = clicks.clone();
    let _sub = button.clicked.connect(move |()| c.set(c.get() + 1));
    button.pointer_press(MouseButton::Left);
    button.pointer_release(true);
    assert!(button.is_armed());
    assert_eq!(clicks.get(), 0);
    frames.tick(1_000_000_000);
    frames.tick(1_240_000_000);
    assert_eq!(button.progress.value(), 1.);
    assert_eq!(button.current_width(32.), 52.);
    button.disarm_unless(true, false);
    assert!(!button.is_armed());
    button.pointer_press(MouseButton::Left);
    button.pointer_release(true);
    button.pointer_press(MouseButton::Left);
    button.pointer_release(true);
    assert_eq!(clicks.get(), 1);
    let clear = ClearButton::new(ClearKind::Clear, None);
    clear.pointer_enter();
    assert!(clear.is_armed());
    clear.pointer_leave();
    assert!(!clear.is_armed());
}

#[test]
fn native_banner_applies_compositor_role_glass_input_and_keeps_focus_policy() {
    use lawn_compositor::{
        compositor::{
            fence_watch::SurfaceDispatcher, shell_buffer::ShellBitmapBuffer, surface::SurfaceBuffer,
        },
        input::seat::Seat,
        scene::scene::Scene,
        shell::notification::{
            notification_controls::close_button_glass, notification_native as native,
            notification_popups::Banner,
        },
        wm::{
            types::{FocusPolicy, WindowRole},
            window_manager::WindowManager,
        },
    };
    use lawn_toolkit::{
        base::{
            geometry::{Point, Rect},
            region::Region,
        },
        ui::geometry::RectF,
    };
    let f = Fixture::new(None, None);
    let scene = Scene::default();
    let dispatcher = SurfaceDispatcher::with_surface_container(f.ev.clone(), scene.root());
    let seat = Seat::new();
    let wm = WindowManager::new(dispatcher.clone(), f.ev.clone(), Some(seat.clone()));
    let n = Notification {
        id: 1,
        summary: "Synthetic".into(),
        timeout: 0,
        ..Default::default()
    };
    let banner = Banner::new(&f.ev, f.n.banners().clone(), n, None, 100);
    banner.place(Point::new(1072, 40));
    banner.set_shown(true);
    let mut window = dispatcher
        .mutate(|t| {
            wm.set_output_bounds(t, Rect::new(0, 0, 1440, 960));
            native::create_window(t, dispatcher.clone(), wm.clone(), 500).unwrap()
        })
        .unwrap();
    let surface = window.surface();
    dispatcher
        .mutate(|t| {
            // A fixture's existing real bitmap buffer maps the host surface. This
            // test exercises role and material, not actual notification pixels.
            window.set_size(t, banner.window_size());
            let buffer: Rc<dyn SurfaceBuffer> =
                ShellBitmapBuffer::new(Bitmap::new(375, 110, Format::Argb32Premultiplied));
            window.set_buffer(t, buffer, &Region::default());
            let close = RectF {
                x: 6.,
                y: 6.,
                width: 22.,
                height: 22.,
            };
            native::apply_presentation(t, &mut window, &banner, "", Some(close), false);
            assert_eq!(window.geometry(), Rect::new(1057, 30, 375, 110));
            let w = window.window().unwrap();
            assert_eq!(w.role(), WindowRole::Notification);
            assert_eq!(w.focus_policy(), FocusPolicy::NoFocus);
            assert!(seat.focused_surface().is_none());
            let s = t.surface(surface).unwrap();
            let items = s.background_blur_items();
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].radius, 20.);
            assert_eq!(items[1].radius, 11.);
            assert!(items[1].circular);
            assert_eq!(items[1].glass, Some(close_button_glass(false)));
            let input = s.input_region().unwrap();
            assert!(input.contains(Point::new(20, 40)));
            assert!(input.contains(Point::new(7, 7)));
            assert!(!input.contains(Point::new(0, 0)));
            assert!(!s.body_shape().is_empty());
            native::update_glass(t, &window, banner.height(), None, true);
            let s = t.surface(surface).unwrap();
            assert_eq!(s.background_blur_items().len(), 1);
            assert!(!s.input_region().unwrap().contains(Point::new(7, 7)));
            banner.set_shown(false);
            native::apply_presentation(t, &mut window, &banner, "", None, true);
            assert!(!window.shown());
            assert!(window.window().is_none());
        })
        .unwrap();
}

#[test]
fn notification_entities_search_only_the_source_token_width() {
    use lawn_compositor::shell::notification::notification_card::styled_text_spans;
    use lawn_toolkit::ui::geometry::Color;

    let mut body = "&".repeat(256 * 1024);
    body.push_str("&amp;&#00000001;&1234567890;é&#x1f41f;");
    let spans = styled_text_spans(&body, Color::rgb(0x336699));
    assert_eq!(spans.len(), 1);
    assert_eq!(
        spans[0].text,
        "&".repeat(256 * 1024 + 1) + "\u{1}&1234567890;é🐟"
    );
}

#[cfg(feature = "gpui-content-test")]
#[test]
fn actual_gpui_centre_text_uses_row_layout_link_and_thumbnail_lifetime() {
    use gpui::{Context, IntoElement, Render, TestApp, Window};
    use lawn_compositor::shell::notification::{
        centre_card_content::{CentreCardText, init_content},
        notification_centre::{NotificationCentre, Row},
    };
    use lawn_toolkit::{base::geometry::Rect, ui::geometry::PointF};
    struct Content {
        row: Rc<Row>,
        labels: CentreCardText,
        thumbnail_failed: bool,
    }
    impl Render for Content {
        fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.labels
                .element_for_row(&self.row, 360., self.thumbnail_failed, w, cx)
        }
    }
    let f = Fixture::new(None, None);
    let h = f.n.history();
    for title in ["Previous", "Now"] {
        h.add(&Notification {
            created: Some(1_760_000_000_000),
            app_name: "Mail".into(),
            summary: title.into(),
            body: r#"<a href="docs">Read</a>"#.into(),
            image: "image-from-model".into(),
            value: 25,
            actions: vec!["reply".into(), "Reply".into()],
            ..Default::default()
        });
    }
    let centre =
        NotificationCentre::new(&f.ev, h.clone(), f.n.banners().clone(), Rc::new(|_, _| 0.));
    centre.open(1, Rect::new(0, 0, 404, 600));
    let row = centre.rows()[0].clone();
    assert!(row.is_stacked());
    let mut app = TestApp::new();
    app.update(init_content);
    app.update(init_content);
    let mut window = app.open_window_with_options(Default::default(), |_, _| Content {
        row: row.clone(),
        labels: CentreCardText::default(),
        thumbnail_failed: false,
    });
    window.draw();
    window.read(|c, _| {
        let g = c.labels.layout();
        let title = g.title.unwrap();
        assert_eq!((title.x, title.y), (63., 12.));
        let time = g.time.unwrap();
        assert_eq!(time.right(), 346.);
        if time.x - 8. > title.x {
            assert_eq!(title.right(), time.x - 8.);
        }
        assert_eq!(g.app_name.unwrap().y, title.bottom() + 1.);
        let body = g.body.unwrap();
        assert_eq!(body.y, g.app_name.unwrap().bottom() + 2.);
        assert_eq!(body.right(), g.thumbnail.unwrap().x - 10.);
        assert_eq!(g.more.unwrap().y, body.bottom() + 5.);
        assert!(g.height >= g.thumbnail.unwrap().bottom() + 12.);
        assert!(c.row.content_height() > g.height);
        // Actual last native prepaint, not byte-count or guessed glyph boxes.
        assert_eq!(
            c.labels.link_at(PointF {
                x: body.x + 1.,
                y: body.y + body.height / 2.
            }),
            Some("docs")
        );
        assert!(c.labels.link_at(PointF { x: 0., y: 0. }).is_none());
    });
    centre.set_expanded("mail", true);
    window.update(|c, _, cx| {
        c.thumbnail_failed = true;
        cx.notify();
    });
    window.draw();
    window.read(|c, _| {
        let g = c.labels.layout();
        assert!(g.thumbnail.is_none());
        assert!(g.more.is_none());
        assert_eq!(g.body.unwrap().right(), 346.);
        assert_eq!(c.row.content_height(), g.height);
        assert_eq!(g.height, g.body.unwrap().bottom().max(12. + 38.) + 12.);
        // The history model is unchanged; centre content never paints action/progress rows.
        assert_eq!(c.row.notification().value, 25);
    });

    // The existing Centre model drives detail mode; a real native Label
    // determines both heights at the same width, not an assumed line pitch.
    h.add(&Notification {
        app_name: "Another app".into(),
        app_icon: "mail".into(),
        summary: "Details".into(),
        body: "first\nsecond\nthird\nfourth\nfifth\nsixth\nseventh".into(),
        ..Default::default()
    });
    let long = centre.rows()[0].clone();
    window.update(|c, _, cx| {
        c.row = long;
        cx.notify();
    });
    window.draw();
    let compact = window.read(|c, _| {
        let g = c.labels.layout();
        assert!(g.app_name.is_none());
        g.body.unwrap().height
    });
    centre.toggle_detail(0);
    window.update(|_, _, cx| cx.notify());
    window.draw();
    window.read(|c, _| {
        let expanded = c.labels.layout().body.unwrap().height;
        assert!(expanded > compact);
        assert_eq!(expanded * 4., compact * 7.);
    });

    // Many explicit paragraphs and a multibyte summary exceed the render
    // budget. The actual row still reports four / one thousand native line
    // pitches, while the model/history retains the unmodified message.
    let huge_summary = "🐟".repeat(20_000);
    let huge_body = "row\n".repeat(100_001);
    h.add(&Notification {
        app_name: "Third app".into(),
        app_icon: "message".into(),
        summary: huge_summary.clone(),
        body: huge_body.clone(),
        ..Default::default()
    });
    let extreme = centre.rows()[0].clone();
    window.update(|c, _, cx| {
        c.row = extreme;
        cx.notify();
    });
    window.draw();
    window.read(|c, _| {
        assert_eq!(c.labels.layout().body.unwrap().height, compact);
    });
    centre.toggle_detail(0);
    window.update(|_, _, cx| cx.notify());
    window.draw();
    window.read(|c, _| {
        let expanded = c.labels.layout().body.unwrap().height;
        assert_eq!(expanded * 4., compact * 1000.);
        let notification = c.row.notification();
        assert_eq!(notification.summary, huge_summary);
        assert_eq!(notification.body, huge_body);
    });
    assert_eq!(h.notifications()[0].summary, huge_summary);
    assert_eq!(h.notifications()[0].body, huge_body);
}
