// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
// Original MenuBarTest appearance and exact D-Bus signatures. Private peer
// and isolated settings only; no user or system bus.
use lawn_compositor::shell::{
    common::file_thread::wait_for_file_thread,
    menubar::{
        battery::Battery,
        clock_format,
        menu_bar::{Control, MenuBar},
        power_actions::Action,
    },
};
use lawn_toolkit::base::{
    dbus::{Connection, Proxy},
    event_loop::EventLoop,
    settings::Settings,
};
use std::{
    fs,
    path::PathBuf,
    rc::Rc,
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
struct F {
    ev: Rc<EventLoop>,
    dir: PathBuf,
}
impl F {
    fn new(config: &str) -> Self {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "lawn-menubar-source-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("shell.conf"), config).unwrap();
        fs::write(
            dir.join("services.conf"),
            "[Language]\nlanguage=en_US\n\n[Region]\nregion=US\ntwentyFourHour=true\n",
        )
        .unwrap();
        Self {
            ev: EventLoop::new().unwrap(),
            dir,
        }
    }
    fn path(&self) -> PathBuf {
        self.dir.join("shell.conf")
    }
    fn bar(&self, bus: Option<Connection>) -> Rc<MenuBar> {
        MenuBar::new(&self.ev, bus, self.path(), None)
    }
    fn wait(&self, mut f: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !f() {
            self.ev.dispatch().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn settings(&self) -> Settings {
        wait_for_file_thread();
        Settings::new(self.path())
    }
    fn call<B, R>(&self, p: Proxy, m: &'static str, b: B) -> R
    where
        B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
        R: for<'a> zbus::zvariant::DynamicDeserialize<'a> + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let w = thread::spawn(move || tx.send(async_io::block_on(p.call::<_, R>(m, &b))).unwrap());
        let mut r = None;
        self.wait(|| {
            if let Ok(v) = rx.try_recv() {
                r = Some(v.unwrap());
                true
            } else {
                false
            }
        });
        w.join().unwrap();
        r.unwrap()
    }
}
impl Drop for F {
    fn drop(&mut self) {
        wait_for_file_thread();
        let _ = fs::remove_dir_all(&self.dir);
    }
}
#[test]
fn source_appearance_roundtrip_and_preferences_wire() {
    let f = F::new("");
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
            .build()
            .await
            .unwrap();
        let c = Builder::authenticated_socket(b, guid)
            .unwrap()
            .p2p()
            .unique_name(":1.11")
            .unwrap()
            .build()
            .await
            .unwrap();
        (Connection::from_native(s), Connection::from_native(c))
    });
    let bar = f.bar(Some(s));
    assert!(bar.register_services());
    f.wait(|| bar.twenty_four_time());
    assert_eq!(bar.background_opacity(), 60);
    assert!(bar.clock_date_shown());
    assert!(!bar.clock_seconds_shown());
    let p = c.proxy("org.cutefish.MenuBar", "/MenuBar", "org.cutefish.MenuBar");
    for (k, v) in [
        ("setBatteryPercentage", true),
        ("setBackgroundShown", true),
        ("setBackgroundGradient", true),
        ("setClockDateShown", false),
        ("setClockSecondsShown", true),
    ] {
        let _: () = f.call(p.clone(), k, (v,));
    }
    let _: () = f.call(p.clone(), "setControlShown", ("battery", false));
    let _: () = f.call(p.clone(), "setControlShown", ("bluetooth", true));
    let _: () = f.call(p.clone(), "setBackgroundTone", ("dark",));
    let _: () = f.call(p.clone(), "setBackgroundOpacity", (80i32,));
    let _: () = f.call(p.clone(), "requestReboot", ());
    assert_eq!(bar.power_actions().pending(), Action::Reboot);
    bar.power_actions().cancel();
    f.wait(|| bar.power_actions().pending() == Action::None);
    assert!(
        bar.battery().show_percentage() && bar.is_background_shown() && bar.background_gradient()
    );
    assert!(
        bar.is_control_shown(Control::WiFi)
            && !bar.is_control_shown(Control::Battery)
            && bar.is_control_shown(Control::Bluetooth)
    );
    assert_eq!(bar.time_format().replace('\'', ""), "HH:mm:ss");
    assert_eq!(bar.background_tone(), "dark");
    assert_eq!(bar.background_opacity(), 80);
    let saved = f.settings();
    assert!(!saved.contains("MenuBar/ShowWiFi"));
    assert!(saved.bool_value("MenuBar/BatteryPercentage", false));
    assert_eq!(saved.int_value("MenuBar/BackgroundOpacity", 0), 80);
    assert_eq!(saved.string_value("MenuBar/BackgroundTone", ""), "dark");
    assert!(saved.bool_value("MenuBar/BackgroundGradient", false));
    assert!(!saved.bool_value("MenuBar/ShowClockDate", true));
    assert!(saved.bool_value("MenuBar/ShowClockSeconds", false));
    drop(bar);
    let restored = f.bar(None);
    f.wait(|| {
        restored.twenty_four_time()
            && restored.background_opacity() == 80
            && restored.background_tone() == "dark"
            && restored.background_gradient()
            && !restored.clock_date_shown()
            && restored.clock_seconds_shown()
    });
    assert_eq!(restored.time_format().replace('\'', ""), "HH:mm:ss");
    restored.set_clock_date_shown(true);
    assert!(
        restored
            .time_format()
            .replace('\'', "")
            .contains("  HH:mm:ss")
    );
}
#[test]
fn source_legacy_tint_migration_only_known_values_and_clamped_opacity() {
    for legacy in ["wallpaper", "auto"] {
        let f = F::new(&format!(
            "[MenuBar]\nBackgroundTone={legacy}\nBackgroundOpacity=47\nBackgroundGradient=true\n"
        ));
        let bar = f.bar(None);
        f.wait(|| bar.background_opacity() == 47);
        assert_eq!(bar.background_tone(), "system");
        assert!(bar.background_gradient());
        let s = f.settings();
        assert_eq!(s.string_value("MenuBar/BackgroundTone", ""), "system");
        assert_eq!(s.int_value("MenuBar/BackgroundOpacity", 0), 47);
        assert!(s.bool_value("MenuBar/BackgroundGradient", false));
    }
    for missing in [true, false] {
        let f = F::new(if missing {
            "[MenuBar]\nBackgroundOpacity=500\n"
        } else {
            "[MenuBar]\nBackgroundOpacity=500\nBackgroundTone=future-style\n"
        });
        let bar = f.bar(None);
        f.wait(|| bar.background_opacity() == 100);
        assert_eq!(bar.background_tone(), "system");
        let s = f.settings();
        assert_eq!(s.contains("MenuBar/BackgroundTone"), !missing);
        if !missing {
            assert_eq!(s.string_value("MenuBar/BackgroundTone", ""), "future-style");
        }
        bar.set_background_opacity(-7);
        assert_eq!(bar.background_opacity(), 20);
        for old in ["auto", "wallpaper", "system"] {
            bar.set_background_tone("dark");
            bar.set_background_tone("bad");
            assert_eq!(bar.background_tone(), "dark");
            bar.set_background_tone(old);
            assert_eq!(bar.background_tone(), "system");
        }
    }
}
#[test]
fn source_early_choices_win_pending_load_and_battery_rounding() {
    let f = F::new(
        "[MenuBar]\nBackgroundTone=dark\nBackgroundGradient=true\nBackgroundOpacity=99\nShowClockDate=false\nShowClockSeconds=true\nShowBackground=true\nShowBluetooth=true\nBatteryPercentage=true\n",
    );
    let bar = f.bar(None);
    bar.set_background_tone("light");
    bar.set_background_gradient(false);
    bar.set_background_opacity(60);
    bar.set_clock_date_shown(true);
    bar.set_clock_seconds_shown(false);
    bar.set_background_shown(false);
    bar.set_control_shown(Control::Bluetooth, false);
    bar.battery().set_show_percentage(false);
    f.wait(|| bar.twenty_four_time());
    wait_for_file_thread();
    for _ in 0..4 {
        f.ev.dispatch().unwrap();
    }
    assert_eq!(bar.background_tone(), "light");
    assert_eq!(bar.background_opacity(), 60);
    assert!(!bar.background_gradient() && !bar.is_background_shown());
    assert!(bar.clock_date_shown() && !bar.clock_seconds_shown());
    assert!(!bar.is_control_shown(Control::Bluetooth) && !bar.battery().show_percentage());
    assert_eq!(
        Battery::icon_source_for(50, true, true),
        "battery-level-50-saver-symbolic.svg"
    );
    assert_eq!(
        Battery::icon_source_for(94, false, true),
        "battery-level-90-charging-saver-symbolic.svg"
    );
    assert_eq!(
        Battery::icon_source_for(4, false, true),
        "battery-level-0-charging-symbolic.svg"
    );
    assert_eq!(
        Battery::icon_source_for(96, true, false),
        "battery-level-100-symbolic.svg"
    );
    assert!(clock_format::uses_twenty_four_hour_time("en_GB"));
    assert!(!clock_format::uses_twenty_four_hour_time("en_US"));
}
