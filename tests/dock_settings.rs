// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::main_loop::MainLoop,
    scene::animation_types::MinimizeEffect,
    shell::{
        common::file_thread::{wait_for_file_thread, write_settings},
        dock::dock_settings::{Direction, DockSettings, Style, Visibility},
    },
};
use lawn_toolkit::base::settings::Settings;
use std::{
    cell::RefCell,
    fs,
    path::PathBuf,
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "lawn-dock-settings-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
    fn path(&self) -> PathBuf {
        self.0.join("shell.conf")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        wait_for_file_thread();
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn until(main: &MainLoop, condition: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !condition() {
        main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(2));
    }
}
fn run_for(main: &MainLoop, duration: Duration) {
    let end = Instant::now() + duration;
    while Instant::now() < end {
        main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(2));
    }
}
#[test]
fn source_defaults_until_ready_then_persist_missing_keys() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    let settings = DockSettings::new(f.path()).unwrap();
    assert!(!settings.is_ready());
    assert_eq!(settings.icon_size(), 54);
    assert_eq!(settings.direction(), Direction::Bottom);
    assert_eq!(settings.visibility(), Visibility::AlwaysShow);
    assert_eq!(settings.style(), Style::Floating);
    assert_eq!(settings.edge_margins(), 10);
    assert_eq!(settings.glass_tint(), 0.5);
    assert!(settings.minimized_area());
    assert_eq!(settings.minimize_effect(), MinimizeEffect::Scale);
    assert!(!settings.magnification());
    until(&main, || settings.is_ready());
    wait_for_file_thread();
    let saved = Settings::new(f.path());
    assert_eq!(saved.int_value("Dock/IconSize", -1), 54);
    assert_eq!(saved.int_value("Dock/MagnifiedIconSize", -1), 0);
    assert_eq!(saved.double_value("Dock/GlassTint", -1.), 0.5);
    assert!(saved.bool_value("Dock/MinimizedArea", false));
}
#[test]
fn source_load_signal_order_and_live_writes_preserve_shared_keys() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    fs::write(f.path(),"[Dock]\nIconSize=72\nDirection=0\nVisibility=2\nStyle=1\nGlassTint=2\nMagnifiedIconSize=500\n[Other]\nValue=untouched\n").unwrap();
    let settings = DockSettings::new(f.path()).unwrap();
    let order = Rc::new(RefCell::new(vec![]));
    let mut subscriptions = vec![];
    for (name, signal) in [
        ("ready", &settings.ready_signal),
        ("icon", &settings.icon_size_changed),
        ("direction", &settings.direction_changed),
        ("visibility", &settings.visibility_changed),
        ("style", &settings.style_changed),
        ("tint", &settings.glass_tint_changed),
        ("magnified", &settings.magnified_icon_size_changed),
    ] {
        let order = order.clone();
        subscriptions.push(signal.connect(move |_| order.borrow_mut().push(name)));
    }
    until(&main, || settings.is_ready());
    assert_eq!(
        *order.borrow(),
        [
            "ready",
            "icon",
            "direction",
            "visibility",
            "style",
            "tint",
            "magnified"
        ]
    );
    assert_eq!(settings.icon_size(), 72);
    assert_eq!(settings.direction(), Direction::Left);
    assert_eq!(settings.visibility(), Visibility::IntellHide);
    assert_eq!(settings.style(), Style::Docked);
    assert_eq!(settings.glass_tint(), 1.);
    assert_eq!(settings.magnified_icon_size(), 128);
    settings.set_direction(Direction::Right);
    settings.set_glass_tint(f64::NAN);
    settings.set_minimized_area(false);
    settings.set_minimize_effect(MinimizeEffect::Genie);
    write_settings(f.path(), |s| s.set_value("Other/New", "written"));
    wait_for_file_thread();
    let saved = Settings::new(f.path());
    assert_eq!(saved.int_value("Dock/Direction", -1), 2);
    assert_eq!(saved.double_value("Dock/GlassTint", -1.), 0.5);
    assert!(!saved.bool_value("Dock/MinimizedArea", true));
    assert_eq!(saved.int_value("Dock/MinimizeEffect", -1), 1);
    assert_eq!(saved.string_value("Other/Value", ""), "untouched");
    assert_eq!(saved.string_value("Other/New", ""), "written");
}
#[test]
fn source_magnification_size_has_independent_debounced_save() {
    let f = Fixture::new();
    let main = MainLoop::new().unwrap();
    let settings = DockSettings::new(f.path()).unwrap();
    until(&main, || settings.is_ready());
    settings.set_magnified_icon_size(110);
    assert!(settings.magnification());
    settings.set_icon_size(110);
    assert!(settings.magnification());
    settings.set_icon_size(54);
    wait_for_file_thread();
    assert_eq!(
        Settings::new(f.path()).int_value("Dock/MagnifiedIconSize", -1),
        0
    );
    run_for(&main, Duration::from_millis(400));
    wait_for_file_thread();
    let saved = Settings::new(f.path());
    assert_eq!(saved.int_value("Dock/MagnifiedIconSize", -1), 110);
    assert_eq!(saved.int_value("Dock/IconSize", -1), 54);
    settings.set_magnified_icon_size(-9);
    assert_eq!(settings.magnified_icon_size(), 0);
    assert!(!settings.magnification());
}
