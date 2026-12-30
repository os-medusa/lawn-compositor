// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
// Ported from tests/keyboard_settings_test.cpp; assertions use private config files and isolated zbus channels.
use lawn_compositor::{
    accelerators::hot_corner_settings::HotCornerSettings,
    core::{main_loop::MainLoop, preferences::set_config_home_for_testing},
    input::{
        keyboard_settings::{KeyboardSettings as K, read_system_keyboard_layout},
        seat::Seat,
        types::ShortcutConvention::{Command, Pc},
    },
};
use lawn_toolkit::base::{
    dbus::{Connection, Error},
    settings::Settings,
    signal::{Signal, Subscription},
    uuid::Uuid,
};
use std::{
    cell::{Cell, RefCell},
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
        let path =
            std::env::temp_dir().join(format!("lawn-keyboard-settings-{}", Uuid::generate()));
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
fn empty_sys(file: PathBuf) -> Rc<K> {
    K::with_system_files(Some(file), &[] as &[PathBuf])
}
fn names(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}
#[test]
fn defaults_and_clamped_stored_values() {
    let d = Directory::new();
    let s = empty_sys(d.file());
    assert!(s.repeat_enabled());
    assert_eq!(
        (s.repeat_delay(), s.repeat_interval(), s.layout()),
        (500, 40, "us".into())
    );
    let mut stored = Settings::new(d.file());
    stored.set_int("Keyboard/repeatDelay", 1);
    stored.set_value("Keyboard/repeatInterval", "fast");
    stored.sync().unwrap();
    let s = empty_sys(d.file());
    assert_eq!((s.repeat_delay(), s.repeat_interval()), (150, 40));
    stored.set_int("Keyboard/repeatDelay", i32::MAX as i64 + 1);
    stored.sync().unwrap();
    assert_eq!(empty_sys(d.file()).repeat_delay(), 500);
}
#[test]
fn default_lawn_keyboard_ignores_cutefish_configuration() {
    let dir = Directory::new();
    set_config_home_for_testing(dir.0.clone());
    let legacy = dir.0.join("cutefish/compositor.conf");
    let mut old = Settings::new(legacy.clone());
    old.set_int("Keyboard/repeatDelay", 999);
    old.set_bool("Keyboard/repeatEnabled", false);
    old.sync().unwrap();
    let original = fs::read(&legacy).unwrap();
    let keyboard = K::with_system_files(None, &[] as &[PathBuf]);
    assert_eq!(keyboard.repeat_delay(), 500);
    assert!(keyboard.repeat_enabled());
    keyboard.set_repeat_delay(333);
    let lawn = dir.0.join("medusium/ru.medusium.lawn.Keyboard.conf");
    assert!(lawn.is_file());
    assert_eq!(
        K::with_system_files(None, &[] as &[PathBuf]).repeat_delay(),
        333
    );
    assert_eq!(fs::read(legacy).unwrap(), original);
    set_config_home_for_testing(PathBuf::new());
}
#[test]
fn repeat_persists_and_notifies_only_on_change() {
    let d = Directory::new();
    let s = empty_sys(d.file());
    let (delay, _d) = count(&s.repeat_delay_changed);
    let (interval, _i) = count(&s.repeat_interval_changed);
    let (enabled, _e) = count(&s.repeat_enabled_changed);
    for _ in 0..2 {
        s.set_repeat_delay(300);
        s.set_repeat_interval(2);
        s.set_repeat_enabled(false);
    }
    assert_eq!((delay.get(), interval.get(), enabled.get()), (1, 1, 1));
    let s = empty_sys(d.file());
    assert_eq!(
        (s.repeat_enabled(), s.repeat_delay(), s.repeat_interval()),
        (false, 300, 20)
    );
}
#[test]
fn layout_saves_only_if_it_applies() {
    let d = Directory::new();
    let s = empty_sys(d.file());
    assert!(!s.set_layout("de"));
    s.set_layout_applier(Some(Rc::new(|n| n != "broken")));
    let (changes, _c) = count(&s.layout_changed);
    assert!(s.set_layout("de"));
    assert!(s.set_layout("de"));
    assert!(!s.set_layout("broken"));
    assert_eq!((changes.get(), s.layout()), (1, "de".into()));
    assert_eq!(empty_sys(d.file()).layout(), "de");
    assert!(s.set_layout(""));
    assert_eq!(s.layout(), "us");
    assert!(!Settings::new(d.file()).contains("Keyboard/layout"));
}
#[test]
fn rejected_saved_layout_falls_back() {
    let d = Directory::new();
    let mut raw = Settings::new(d.file());
    raw.set_value("Keyboard/layout", "broken");
    raw.sync().unwrap();
    let s = empty_sys(d.file());
    let (n, _c) = count(&s.layout_changed);
    s.set_layout_applier(Some(Rc::new(|_| false)));
    assert_eq!((n.get(), s.layout()), (1, "us".into()));
}
#[test]
fn shortcut_convention_defaults_to_command() {
    let d = Directory::new();
    let s = empty_sys(d.file());
    let (n, _c) = count(&s.shortcut_convention_changed);
    assert_eq!(s.shortcut_convention(), Command);
    assert!(!s.set_shortcut_convention("mac"));
    assert!(s.set_shortcut_convention("pc"));
    assert!(s.set_shortcut_convention("pc"));
    assert_eq!(n.get(), 1);
    let s = empty_sys(d.file());
    assert_eq!(s.shortcut_convention(), Pc);
    assert!(s.set_shortcut_convention("command"));
    assert!(!Settings::new(d.file()).contains("Keyboard/shortcutConvention"));
}
#[test]
fn reads_first_layout_and_variant_without_parsing_shell() {
    let d = Directory::new();
    let p = d.0.join("keyboard");
    let v = d.0.join("vconsole");
    for (text, want) in [
        ("XKBLAYOUT=\"fr,us\"\nXKBVARIANT=\"mac,oss\"", "fr-mac"),
        ("XKBLAYOUT=us", ""),
        ("XKBLAYOUT=be # comment", "be"),
        ("XKBLAYOUT=de\nXKBVARIANT='bad token'", "de"),
        ("XKBLAYOUT='us'\nXKBVARIANT='intl'", "us-intl"),
    ] {
        fs::write(&p, text).unwrap();
        assert_eq!(read_system_keyboard_layout(&[&p, &v]), want);
    }
    fs::write(&p, "XKBLAYOUT=$(invalid)").unwrap();
    fs::write(&v, "XKBLAYOUT=be").unwrap();
    assert_eq!(read_system_keyboard_layout(&[p, v]), "be");
}
#[test]
fn system_layout_applies_and_restores() {
    let d = Directory::new();
    let p = d.0.join("keyboard");
    fs::write(&p, "XKBLAYOUT=fr\nXKBVARIANT=mac").unwrap();
    let s = K::with_system_files(Some(d.file()), &[p]);
    assert_eq!(s.saved_layout(), "");
    let got = Rc::new(RefCell::new(Vec::new()));
    let read = got.clone();
    s.set_layout_applier(Some(Rc::new(move |n| {
        read.borrow_mut().push(n.to_string());
        true
    })));
    assert!(s.set_layout("us"));
    assert!(s.set_layout(""));
    assert_eq!(*got.borrow(), names(&["fr-mac", "us", "fr-mac"]));
    assert!(s.saved_layout().is_empty());
    assert!(!Settings::new(d.file()).contains("Keyboard/layout"));
}
#[test]
fn inherited_groups_variants_and_options_reach_both_native_trackers() {
    use lawn_compositor::input::evdev_codes as ev;
    use xkbcommon::xkb::keysyms::{KEY_Escape, KEY_Multi_key};

    let d = Directory::new();
    let p = d.0.join("keyboard");
    fs::write(
        &p,
        "XKBLAYOUT=\"us,ru,de\" # positional groups\n\
         XKBVARIANT=\",,nodeadkeys\"\n\
         XKBOPTIONS=\"caps:escape,grp:alt_shift_toggle,compose:ralt\"",
    )
    .unwrap();
    let s = K::with_system_files(Some(d.file()), &[&p]);
    let seat = Seat::new();
    s.attach_seat_layouts(&seat);
    assert_eq!(s.layouts(), names(&["us", "ru", "de-nodeadkeys"]));
    assert_eq!(s.saved_layout(), "");
    assert_eq!(s.layout(), "us");
    assert_eq!(s.layout_switch_shortcut(), "Alt+Shift");
    for tracker in [seat.xkb_tracker(), seat.client_xkb_tracker()] {
        assert_eq!(tracker.layout_name(), "us");
        assert_eq!(tracker.keysym(ev::KEY_CAPSLOCK), KEY_Escape);
        assert_eq!(tracker.keysym(ev::KEY_RIGHTALT), KEY_Multi_key);
    }
    {
        // Group switching stays with the compositor's physical chord filter.
        let mut tracker = seat.xkb_tracker_mut();
        tracker.update_key(ev::KEY_LEFTALT, true);
        tracker.update_key(ev::KEY_LEFTSHIFT, true);
        tracker.update_key(ev::KEY_LEFTSHIFT, false);
        tracker.update_key(ev::KEY_LEFTALT, false);
        assert_eq!(tracker.layout_name(), "us");
    }
    let initial = seat.xkb_tracker().shared_keymap().unwrap();
    assert!(Rc::ptr_eq(
        &initial,
        &seat.client_xkb_tracker().shared_keymap().unwrap()
    ));
    assert!(s.cycle_layout());
    assert_eq!(s.layout(), "ru");
    assert_eq!(seat.xkb_tracker().layout_name(), "ru");
    assert_eq!(seat.client_xkb_tracker().layout_name(), "ru");
    assert!(Rc::ptr_eq(
        &initial,
        &seat.xkb_tracker().shared_keymap().unwrap()
    ));
    assert_eq!(seat.xkb_tracker().keysym(ev::KEY_CAPSLOCK), KEY_Escape);
    assert!(s.set_layout_switch_shortcut("Super+Space"));
    assert!(s.set_layout("fr"));
    assert!(s.set_layout(""));
    assert_eq!(s.layout(), "us");
    assert_eq!(s.layouts(), names(&["us", "ru", "de-nodeadkeys"]));
    let reloaded = K::with_system_files(Some(d.file()), &[&p]);
    assert_eq!(reloaded.layouts(), s.layouts());
    assert_eq!(reloaded.layout_switch_shortcut(), "Super+Space");
    assert!(!Settings::new(d.file()).contains("Keyboard/layouts"));
}
#[test]
fn replacing_xkb_options_on_same_groups_rebuilds_the_shared_keymap() {
    use lawn_compositor::input::evdev_codes::KEY_CAPSLOCK;
    use xkbcommon::xkb::keysyms::{KEY_Caps_Lock, KEY_Escape};

    let seat = Seat::new();
    let layouts = names(&["us", "ru"]);
    assert!(seat.set_keyboard_layouts(&layouts, "us"));
    assert!(seat.set_keyboard_layouts_with_options(&layouts, "ru", "caps:escape"));
    assert_eq!(seat.xkb_tracker().keysym(KEY_CAPSLOCK), KEY_Escape);
    assert_eq!(seat.client_xkb_tracker().keysym(KEY_CAPSLOCK), KEY_Escape);
    assert_eq!(seat.xkb_tracker().layout_name(), "ru");
    assert!(seat.set_keyboard_layouts(&layouts, "us"));
    assert_eq!(seat.xkb_tracker().keysym(KEY_CAPSLOCK), KEY_Caps_Lock);
    assert_eq!(
        seat.client_xkb_tracker().keysym(KEY_CAPSLOCK),
        KEY_Caps_Lock
    );
}
#[test]
fn invalid_system_layout_falls_back() {
    let d = Directory::new();
    let p = d.0.join("keyboard");
    fs::write(&p, "XKBLAYOUT=broken").unwrap();
    let s = K::with_system_files(Some(d.file()), &[p]);
    assert_eq!(s.layout(), "broken");
    let (n, _c) = count(&s.layout_changed);
    s.set_layout_applier(Some(Rc::new(|name| name != "broken")));
    assert_eq!((n.get(), s.layout()), (1, "us".into()));
}
#[test]
fn num_lock_defaults_off_and_persists() {
    let d = Directory::new();
    let s = empty_sys(d.file());
    assert!(!s.num_lock());
    s.set_num_lock(true);
    let s = empty_sys(d.file());
    assert!(s.num_lock());
    s.set_num_lock(false);
    assert!(!Settings::new(d.file()).contains("Keyboard/numLock"));
}
#[test]
fn layouts_applier_rejection_is_atomic() {
    let d = Directory::new();
    let s = empty_sys(d.file());
    s.set_layouts_applier(Some(Rc::new(|v, _| !v.contains(&"broken".into()))));
    assert!(s.set_layouts(&names(&["de", "us"])));
    let (l, _1) = count(&s.layouts_changed);
    let (a, _2) = count(&s.layout_changed);
    assert!(!s.set_layouts(&names(&["de", "broken"])));
    assert_eq!(
        (s.layouts(), s.layout(), l.get(), a.get()),
        (names(&["de", "us"]), "us".into(), 0, 0)
    );
}
#[test]
fn legacy_set_layout_applies_through_list_applier() {
    let d = Directory::new();
    let s = empty_sys(d.file());
    let seen = Rc::new(RefCell::new(Vec::new()));
    let c = seen.clone();
    s.set_layouts_applier(Some(Rc::new(move |v, a| {
        c.borrow_mut().push((v.to_vec(), a.to_string()));
        true
    })));
    assert!(s.set_layout("de"));
    assert_eq!(*seen.borrow(), [(names(&["de"]), "de".into())]);
}
#[test]
fn layouts_keep_one_to_four_unique_tokens() {
    let d = Directory::new();
    let s = empty_sys(d.file());
    s.set_layout_applier(Some(Rc::new(|_| true)));
    for list in [
        vec![],
        vec!["de", "de"],
        vec!["de-"],
        vec!["-de"],
        vec!["invalid token"],
        vec!["a", "b", "c", "d", "e"],
    ] {
        assert!(!s.set_layouts(&names(&list)));
    }
    assert!(s.set_layouts(&names(&["us", "de-neo", "fr-mac", "gb"])));
}
#[test]
fn reorder_preserves_active() {
    let d = Directory::new();
    let s = empty_sys(d.file());
    s.set_layout_applier(Some(Rc::new(|_| true)));
    assert!(s.set_layouts(&names(&["us", "de", "gb"])));
    assert!(s.set_layout("de"));
    assert!(s.set_layouts(&names(&["gb", "de", "us"])));
    assert_eq!(s.layout(), "de");
}
#[test]
fn cycle_advances_and_wraps() {
    let d = Directory::new();
    let s = empty_sys(d.file());
    assert!(!s.cycle_layout());
    s.set_layout_applier(Some(Rc::new(|_| true)));
    assert!(s.set_layouts(&names(&["us", "de-neo", "fr"])));
    for expected in ["de-neo", "fr", "us"] {
        assert!(s.cycle_layout());
        assert_eq!(s.layout(), expected);
    }
}
#[test]
fn layouts_and_shortcut_persist_fallback_after_reload() {
    let d = Directory::new();
    let s = empty_sys(d.file());
    s.set_layout_applier(Some(Rc::new(|_| true)));
    assert_eq!(s.layout_switch_shortcut(), "Super+Space");
    assert!(!s.set_layout_switch_shortcut("numlock"));
    assert!(s.set_layouts(&names(&["us", "fr"])));
    assert!(s.set_layout("fr"));
    assert!(s.set_layout_switch_shortcut("Alt+Shift"));
    let s = empty_sys(d.file());
    assert_eq!(
        (s.layout(), s.layouts(), s.layout_switch_shortcut()),
        ("fr".into(), names(&["us", "fr"]), "Alt+Shift".into())
    );
    s.set_layouts_applier(Some(Rc::new(|v, a| v.len() == 1 && a == "fr")));
    assert_eq!(s.layouts(), names(&["fr"]));
    assert!(s.set_layout_switch_shortcut("Super+Space"));
    assert!(!Settings::new(d.file()).contains("Keyboard/layoutSwitchShortcut"));
}
#[test]
fn seat_applier_changes_actual_xkb_group() {
    let d = Directory::new();
    let s = empty_sys(d.file());
    let seat = Seat::new();
    s.attach_seat_layouts(&seat);
    assert!(s.set_layouts(&names(&["us", "de"])));
    assert!(s.cycle_layout());
    assert_eq!(seat.xkb_tracker().layout_name(), "de");
}
const KP: &str = "/ru/medusium/lawn/Keyboard";
const KI: &str = "ru.medusium.lawn.Keyboard1";
const HP: &str = "/org/cutefish/HotCorners1";
const HI: &str = "org.cutefish.HotCorners1";
#[test]
fn dbus_properties_methods_and_lawn_introspection() {
    let d = Directory::new();
    let s = empty_sys(d.file());
    s.set_layout_applier(Some(Rc::new(|n| n != "broken")));
    let bus = Bus::new();
    assert!(s.register_with_bus(bus.main.event_loop(), bus.server.clone()));
    assert_eq!(i32::try_from(bus.prop(KP, KI, "repeatDelay")).unwrap(), 500);
    bus.call(KP, KI, "setRepeatDelay", (309i32,)).unwrap();
    assert_eq!(s.repeat_delay(), 309);
    let c = bus.client.clone();
    let xml: String = bus.run(async move {
        c.proxy(":1.10", KP, "org.freedesktop.DBus.Introspectable")
            .call("Introspect", &())
            .await
            .unwrap()
    });
    for field in [
        "layoutSwitchShortcut",
        "setLayouts",
        "shortcutConventionChanged",
        "name=\"milliseconds\"",
        "name=\"result\"",
        "name=\"layouts\"",
    ] {
        assert!(xml.contains(field), "{field}: {xml}");
    }
    assert!(xml.contains(KI));
    assert!(!xml.contains("org.cutefish.Keyboard1"));
    let c = bus.client.clone();
    let ok: bool = bus.run(async move {
        c.proxy(":1.10", KP, KI)
            .call("setLayouts", &(vec!["us", "de"],))
            .await
            .unwrap()
    });
    assert!(ok);
    let c = bus.client.clone();
    let ok: bool = bus.run(async move {
        c.proxy(":1.10", KP, KI)
            .call("setLayout", &("broken",))
            .await
            .unwrap()
    });
    assert!(!ok);
    assert_eq!(s.layouts(), names(&["us", "de"]));
}
#[test]
fn dbus_hot_corner_settings_and_held_modifiers() {
    let d = Directory::new();
    let s = HotCornerSettings::new(Some(d.file()));
    let bus = Bus::new();
    assert!(s.register_with_bus(bus.main.event_loop(), bus.server.clone()));
    bus.call(HP, HI, "setCorner", ("bottom-right", "lock-screen", 18i32))
        .unwrap();
    assert_eq!(
        i32::try_from(bus.prop(HP, HI, "bottomRightModifiers")).unwrap(),
        2
    );
    s.set_modifier_source(|| 18);
    let c = bus.client.clone();
    let mods: i32 = bus.run(async move {
        c.proxy(":1.10", HP, HI)
            .call("heldModifiers", &())
            .await
            .unwrap()
    });
    assert_eq!(mods, 2);
}
