// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    core::{main_loop::MainLoop, preferences::set_config_home_for_testing},
    input::{
        mouse_settings::MouseSettings, touchpad_settings::TouchpadSettings,
        touchscreen_settings::TouchscreenSettings,
    },
};
use lawn_toolkit::base::{
    dbus::{Connection, Error},
    settings::Settings,
    signal::{Signal, Subscription},
    uuid::Uuid,
};
use std::{
    cell::Cell,
    fs,
    future::Future,
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lawn-input-settings-{}", Uuid::generate()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn file(&self) -> PathBuf {
        self.0.join("compositor.conf")
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn count(signal: &Signal<()>) -> (Rc<Cell<usize>>, Subscription) {
    let count = Rc::new(Cell::new(0));
    let copy = count.clone();
    let subscription = signal.connect(move |_| copy.set(copy.get() + 1));
    (count, subscription)
}
#[test]
fn source_mouse_defaults_persistence_keys_and_notifications() {
    let dir = Directory::new();
    let file = dir.file();
    {
        let s = MouseSettings::new(Some(file.clone()));
        assert!(!s.available());
        assert!(!s.left_handed());
        assert!(s.natural_scroll());
        assert!(s.acceleration());
        assert_eq!(s.pointer_acceleration(), 0.);
        let (changes, _s) = count(&s.settings_changed);
        let (availability, _a) = count(&s.available_changed);
        s.set_left_handed(true);
        s.set_left_handed(true);
        s.set_natural_scroll(false);
        s.set_acceleration(false);
        s.set_pointer_acceleration(0.25);
        assert_eq!(changes.get(), 4);
        s.set_available(true);
        s.set_available(true);
        s.set_available(false);
        assert_eq!(availability.get(), 2);
        assert_eq!(changes.get(), 4);
    }
    let restored = MouseSettings::new(Some(file.clone()));
    assert!(restored.left_handed());
    assert!(!restored.natural_scroll());
    assert!(!restored.acceleration());
    assert_eq!(restored.pointer_acceleration(), 0.25);
    assert!(!restored.available());
    let stored = Settings::new(file);
    assert_eq!(
        stored.raw_value("Mouse/leftHanded"),
        Some(b"true".as_slice())
    );
    assert_eq!(
        stored.raw_value("Mouse/acceleration"),
        Some(b"false".as_slice())
    );
    assert_eq!(
        stored.raw_value("Mouse/pointerAcceleration"),
        Some(b"0.25".as_slice())
    );
}
#[test]
fn source_mouse_rejects_nonfinite_and_clamps() {
    let dir = Directory::new();
    let s = MouseSettings::new(Some(dir.file()));
    let (changes, _subscription) = count(&s.settings_changed);
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        s.set_pointer_acceleration(value);
    }
    assert_eq!(changes.get(), 0);
    assert_eq!(s.pointer_acceleration(), 0.);
    s.set_pointer_acceleration(10.);
    assert_eq!(s.pointer_acceleration(), 1.);
    s.set_pointer_acceleration(-10.);
    assert_eq!(s.pointer_acceleration(), -1.);
}
#[test]
fn source_touchpad_defaults_and_persist_without_devices() {
    let dir = Directory::new();
    let file = dir.file();
    {
        let s = TouchpadSettings::new(Some(file.clone()));
        assert!(!s.available());
        assert!(s.enabled());
        assert!(!s.disable_with_mouse());
        assert!(s.disable_while_typing());
        assert!(!s.tap_to_click());
        assert!(!s.tap_dragging());
        assert!(s.natural_scroll());
        assert_eq!(s.pointer_acceleration(), 0.);
        assert_eq!(s.scroll_speed(), 0.5);
        assert!(!s.secondary_click_configurable());
        assert!(s.two_finger_secondary_click());
        let (changes, _subscription) = count(&s.settings_changed);
        let (available, _a) = count(&s.available_changed);
        let (configurable, _c) = count(&s.secondary_click_configurable_changed);
        s.set_enabled(false);
        s.set_disable_with_mouse(true);
        s.set_disable_while_typing(false);
        s.set_tap_to_click(true);
        s.set_tap_dragging(true);
        s.set_natural_scroll(false);
        s.set_pointer_acceleration(0.5);
        s.set_scroll_speed(1.2);
        s.set_two_finger_secondary_click(false);
        assert_eq!(changes.get(), 9);
        s.set_enabled(false);
        s.set_available(true);
        s.set_available(true);
        s.set_secondary_click_configurable(true);
        assert_eq!(available.get(), 1);
        assert_eq!(configurable.get(), 1);
        assert_eq!(changes.get(), 9);
    }
    let s = TouchpadSettings::new(Some(file));
    assert!(!s.available());
    assert!(!s.secondary_click_configurable());
    assert!(!s.enabled());
    assert!(s.disable_with_mouse());
    assert!(!s.disable_while_typing());
    assert!(s.tap_to_click());
    assert!(s.tap_dragging());
    assert!(!s.natural_scroll());
    assert_eq!(s.pointer_acceleration(), 0.5);
    assert_eq!(s.scroll_speed(), 1.2);
    assert!(!s.two_finger_secondary_click());
}
#[test]
fn source_touchpad_nonfinite_settings_and_speed_clamp() {
    let dir = Directory::new();
    let mut settings = Settings::new(dir.file());
    settings.set_value("Touchpad/pointerAcceleration", "nan");
    settings.set_value("Touchpad/scrollSpeed", "inf");
    settings.sync().unwrap();
    let s = TouchpadSettings::new(Some(dir.file()));
    assert_eq!(s.pointer_acceleration(), 0.);
    assert_eq!(s.scroll_speed(), 0.5);
    let (changes, _subscription) = count(&s.settings_changed);
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        s.set_pointer_acceleration(value);
        s.set_scroll_speed(value);
    }
    assert_eq!(changes.get(), 0);
    s.set_pointer_acceleration(10.);
    s.set_scroll_speed(10.);
    assert_eq!(s.pointer_acceleration(), 1.);
    assert_eq!(s.scroll_speed(), 2.);
    s.set_pointer_acceleration(-10.);
    s.set_scroll_speed(-1.);
    assert_eq!(s.pointer_acceleration(), -1.);
    assert_eq!(s.scroll_speed(), 0.1);
}
#[test]
fn lawn_pointer_defaults_ignore_legacy_and_persist_independently() {
    let dir = Directory::new();
    set_config_home_for_testing(dir.0.clone());
    let legacy = dir.0.join("cutefish/compositor.conf");
    fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    let mut old = Settings::new(legacy.clone());
    old.set_bool("Mouse/leftHanded", true);
    old.set_bool("Mouse/accelerationProfile", true);
    old.set_bool("Touchpad/tapToClick", true);
    old.sync().unwrap();
    let original = fs::read(&legacy).unwrap();

    let mouse = MouseSettings::new(None);
    let pad = TouchpadSettings::new(None);
    assert!(!mouse.left_handed());
    assert!(mouse.acceleration());
    assert!(!pad.tap_to_click());
    let mouse_file = dir.0.join("medusium/ru.medusium.lawn.Mouse.conf");
    let pad_file = dir.0.join("medusium/ru.medusium.lawn.Touchpad.conf");
    assert!(!mouse_file.exists());
    assert!(!pad_file.exists());

    mouse.set_pointer_acceleration(0.4);
    pad.set_tap_to_click(true);
    mouse.set_natural_scroll(false);
    pad.set_scroll_speed(1.5);

    let mouse = MouseSettings::new(None);
    let pad = TouchpadSettings::new(None);
    assert_eq!(mouse.pointer_acceleration(), 0.4);
    assert!(!mouse.natural_scroll());
    assert!(pad.tap_to_click());
    assert_eq!(pad.scroll_speed(), 1.5);
    assert!(mouse_file.is_file());
    assert!(pad_file.is_file());
    assert_eq!(fs::read(legacy).unwrap(), original);
    set_config_home_for_testing(PathBuf::new());
}
const ELAN: &str = "ELAN2514:00 04F3:2AF1";
const WACOM: &str = "Wacom HID 5256 Finger";
#[test]
fn source_touchscreen_device_choices_survive_replug_and_preserve_other_settings() {
    let dir = Directory::new();
    let file = dir.file();
    let mouse = MouseSettings::new(Some(file.clone()));
    let touchpad = TouchpadSettings::new(Some(file.clone()));
    {
        let s = TouchscreenSettings::new(Some(file.clone()));
        assert!(s.devices().is_empty());
        assert!(s.disabled_devices().is_empty());
        assert!(s.device_enabled(ELAN));
        let (changes, _subscription) = count(&s.settings_changed);
        let (disabled, _d) = count(&s.disabled_devices_changed);
        let (devices, _v) = count(&s.devices_changed);
        s.set_device_enabled(ELAN, false);
        s.set_device_enabled(ELAN, false);
        s.set_device_enabled(WACOM, true);
        s.set_device_enabled("", false);
        assert_eq!(changes.get(), 1);
        assert_eq!(disabled.get(), 1);
        assert!(!s.device_enabled(ELAN));
        s.set_devices(vec![ELAN.into()]);
        s.set_devices(vec![ELAN.into()]);
        s.set_devices(vec![]);
        assert_eq!(devices.get(), 2);
        assert_eq!(changes.get(), 1);
        mouse.set_left_handed(true);
        touchpad.set_tap_to_click(true);
    }
    let s = TouchscreenSettings::new(Some(file.clone()));
    assert_eq!(s.disabled_devices(), vec![ELAN]);
    assert!(s.devices().is_empty());
    s.set_device_enabled(ELAN, true);
    assert!(
        TouchscreenSettings::new(Some(file.clone()))
            .disabled_devices()
            .is_empty()
    );
    assert!(MouseSettings::new(Some(file.clone())).left_handed());
    assert!(TouchpadSettings::new(Some(file)).tap_to_click());
}
struct Ready;
#[zbus::interface(name = "org.lawn.Ready")]
impl Ready {
    fn ping(&self) -> bool {
        true
    }
}
struct Bus {
    main: MainLoop,
    server: Connection,
    client: Connection,
}
impl Bus {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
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
                .build()
                .await
                .unwrap();
            (
                Connection::from_native(server),
                Connection::from_native(client),
            )
        });
        Self {
            main,
            server,
            client,
        }
    }
    fn run<T: Send + 'static>(&self, future: impl Future<Output = T> + Send + 'static) -> T {
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let _ = tx.send(async_io::block_on(future));
        });
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match rx.try_recv() {
                Ok(v) => {
                    worker.join().unwrap();
                    return v;
                }
                Err(mpsc::TryRecvError::Disconnected) => panic!("native D-Bus peer failed"),
                _ => {}
            }
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end, "D-Bus peer timeout");
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn prop(
        &self,
        path: &'static str,
        iface: &'static str,
        name: &'static str,
    ) -> zbus::zvariant::OwnedValue {
        let client = self.client.clone();
        self.run(async move {
            client
                .proxy(":1.10", path, iface)
                .get_property(name)
                .await
                .unwrap()
        })
    }
    fn call<B>(
        &self,
        path: &'static str,
        iface: &'static str,
        name: &'static str,
        body: B,
    ) -> Result<(), Error>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
    {
        let client = self.client.clone();
        self.run(async move { client.proxy(":1.10", path, iface).call(name, &body).await })
    }
}
const MOUSE: &str = "ru.medusium.lawn.Mouse1";
const MOUSE_PATH: &str = "/ru/medusium/lawn/Mouse";
const PAD: &str = "ru.medusium.lawn.Touchpad1";
const PAD_PATH: &str = "/ru/medusium/lawn/Touchpad";
const SCREEN: &str = "org.cutefish.Touchscreen1";
const SCREEN_PATH: &str = "/org/cutefish/Touchscreen1";
#[test]
fn source_mouse_native_properties_methods_signals_and_restart() {
    let dir = Directory::new();
    let bus = Bus::new();
    for iteration in 0..2 {
        let s = MouseSettings::new(Some(dir.file()));
        assert!(s.register_with_bus(bus.main.event_loop(), bus.server.clone()));
        assert!(
            bus.call(
                "/org/cutefish/Mouse1",
                "org.cutefish.Mouse1",
                "setLeftHanded",
                (true,)
            )
            .is_err()
        );
        assert!(
            bus.call(MOUSE_PATH, "org.cutefish.Mouse1", "setLeftHanded", (true,))
                .is_err()
        );
        assert_eq!(
            bool::try_from(bus.prop(MOUSE_PATH, MOUSE, "leftHanded")).unwrap(),
            iteration != 0
        );
        if iteration == 0 {
            use futures_lite::StreamExt;
            let client = bus.client.clone();
            let received = bus.run(async move {
                let proxy = client.proxy(":1.10", MOUSE_PATH, MOUSE);
                let mut signals = proxy.signals(None).await.unwrap();
                let _: () = proxy.call("setLeftHanded", &(true,)).await.unwrap();
                let mut received = vec![];
                while received.len() < 2 {
                    let msg = signals.next().await.unwrap();
                    received.push((
                        msg.header().member().unwrap().as_str().to_string(),
                        msg.body().signature().to_string_no_parens(),
                    ));
                }
                received
            });
            assert_eq!(
                received,
                vec![
                    ("settingsChanged".into(), "".into()),
                    ("leftHandedChanged".into(), "".into())
                ]
            );
        }
        for (method, value) in [
            ("setLeftHanded", true),
            ("setNaturalScroll", false),
            ("setAcceleration", false),
        ] {
            bus.call(MOUSE_PATH, MOUSE, method, (value,)).unwrap();
        }
        bus.call(MOUSE_PATH, MOUSE, "setPointerAcceleration", (0.4f64,))
            .unwrap();
        s.set_available(true);
        for (name, value) in [
            ("leftHanded", true),
            ("naturalScroll", false),
            ("acceleration", false),
            ("available", true),
        ] {
            assert_eq!(
                bool::try_from(bus.prop(MOUSE_PATH, MOUSE, name)).unwrap(),
                value
            );
        }
        assert_eq!(
            f64::try_from(bus.prop(MOUSE_PATH, MOUSE, "pointerAcceleration")).unwrap(),
            0.4
        );
    }
}
#[test]
fn source_touchpad_native_properties_methods_and_restart() {
    let dir = Directory::new();
    let bus = Bus::new();
    for iteration in 0..2 {
        let s = TouchpadSettings::new(Some(dir.file()));
        assert!(s.register_with_bus(bus.main.event_loop(), bus.server.clone()));
        assert!(
            bus.call(
                "/org/cutefish/Touchpad1",
                "org.cutefish.Touchpad1",
                "setEnabled",
                (false,)
            )
            .is_err()
        );
        assert!(
            bus.call(PAD_PATH, "org.cutefish.Touchpad1", "setEnabled", (false,))
                .is_err()
        );
        assert_eq!(
            bool::try_from(bus.prop(PAD_PATH, PAD, "enabled")).unwrap(),
            iteration == 0
        );
        for (method, value) in [
            ("setEnabled", false),
            ("setDisableWithMouse", true),
            ("setDisableWhileTyping", false),
            ("setTapToClick", true),
            ("setTapDragging", true),
            ("setNaturalScroll", false),
            ("setTwoFingerSecondaryClick", false),
        ] {
            bus.call(PAD_PATH, PAD, method, (value,)).unwrap();
        }
        bus.call(PAD_PATH, PAD, "setPointerAcceleration", (0.4f64,))
            .unwrap();
        bus.call(PAD_PATH, PAD, "setScrollSpeed", (1.5f64,))
            .unwrap();
        s.set_available(true);
        s.set_secondary_click_configurable(true);
        for (name, value) in [
            ("enabled", false),
            ("disableWithMouse", true),
            ("disableWhileTyping", false),
            ("tapToClick", true),
            ("tapDragging", true),
            ("naturalScroll", false),
            ("twoFingerSecondaryClick", false),
            ("available", true),
            ("secondaryClickConfigurable", true),
        ] {
            assert_eq!(
                bool::try_from(bus.prop(PAD_PATH, PAD, name)).unwrap(),
                value
            );
        }
        assert_eq!(
            f64::try_from(bus.prop(PAD_PATH, PAD, "pointerAcceleration")).unwrap(),
            0.4
        );
        assert_eq!(
            f64::try_from(bus.prop(PAD_PATH, PAD, "scrollSpeed")).unwrap(),
            1.5
        );
    }
}
#[test]
fn source_touchscreen_native_properties_methods_and_restart() {
    let dir = Directory::new();
    let bus = Bus::new();
    for iteration in 0..2 {
        let s = TouchscreenSettings::new(Some(dir.file()));
        assert!(s.register_with_bus(bus.main.event_loop(), bus.server.clone()));
        assert_eq!(
            Vec::<String>::try_from(bus.prop(SCREEN_PATH, SCREEN, "disabledDevices"))
                .unwrap()
                .is_empty(),
            iteration == 0
        );
        s.set_devices(vec![ELAN.into(), WACOM.into()]);
        assert_eq!(
            Vec::<String>::try_from(bus.prop(SCREEN_PATH, SCREEN, "devices")).unwrap(),
            vec![ELAN, WACOM]
        );
        bus.call(SCREEN_PATH, SCREEN, "setDeviceEnabled", (WACOM, false))
            .unwrap();
        assert_eq!(
            Vec::<String>::try_from(bus.prop(SCREEN_PATH, SCREEN, "disabledDevices")).unwrap(),
            vec![WACOM]
        );
        assert!(!s.device_enabled(WACOM));
    }
}
