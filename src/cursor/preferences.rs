// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use super::{cursor::Cursor, theme};
use crate::{core::preferences::preferences_file, ipc::local_dispatch::LocalEndpoint};
use futures_lite::StreamExt;
use lawn_toolkit::base::{
    dbus::{Connection, Match, MatchRule},
    event_loop::EventLoop,
    file_watcher::FileWatch,
    settings::Settings,
};
use std::{
    cell::RefCell,
    path::PathBuf,
    rc::{Rc, Weak},
};
const SERVICE: &str = "org.cutefish.Services";
const PATH: &str = "/org/cutefish/Services/Appearance";
const INTERFACE: &str = "org.cutefish.Services.Appearance";
pub struct Preferences {
    cursor: Weak<Cursor>,
    settings: RefCell<Settings>,
    watch: RefCell<Option<FileWatch>>,
    appearance_signals: RefCell<Vec<Match>>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
}
impl Preferences {
    pub fn new(cursor: &Rc<Cursor>, ev: &Rc<EventLoop>) -> Rc<Self> {
        Self::with_settings(
            cursor,
            ev,
            preferences_file("services"),
            Connection::session().ok(),
        )
    }
    pub fn with_settings(
        cursor: &Rc<Cursor>,
        ev: &Rc<EventLoop>,
        path: PathBuf,
        bus: Option<Connection>,
    ) -> Rc<Self> {
        Self::with_authority(cursor, ev, path, bus, SERVICE)
    }
    fn with_authority(
        cursor: &Rc<Cursor>,
        ev: &Rc<EventLoop>,
        path: PathBuf,
        bus: Option<Connection>,
        sender: &str,
    ) -> Rc<Self> {
        let preferences = Rc::new(Self {
            cursor: Rc::downgrade(cursor),
            settings: RefCell::new(Settings::new(path.clone())),
            watch: RefCell::default(),
            appearance_signals: RefCell::default(),
            endpoint: RefCell::default(),
        });
        if let Some(directory) = path.parent() {
            let _ = std::fs::create_dir_all(directory);
            let weak = Rc::downgrade(&preferences);
            let overflow = weak.clone();
            let watch = FileWatch::directory(
                ev,
                directory,
                move |_| {
                    if let Some(prefs) = weak.upgrade() {
                        prefs.reload();
                    }
                },
                Some(Rc::new(move || {
                    if let Some(prefs) = overflow.upgrade() {
                        prefs.reload();
                    }
                })),
            )
            .ok();
            preferences.watch.replace(watch);
        }
        if let Some(bus) = bus {
            let endpoint = LocalEndpoint::register(&preferences, ev);
            let local = endpoint.proxy();
            preferences.endpoint.replace(Some(endpoint));
            for member in ["cursorThemeChanged", "cursorSizeChanged"] {
                let rule = MatchRule {
                    sender: sender.into(),
                    path: PATH.into(),
                    interface: INTERFACE.into(),
                    member: member.into(),
                    ..Default::default()
                };
                if let Ok(mut stream) = async_io::block_on(bus.subscribe(&rule)) {
                    let local = local.clone();
                    let slot = bus.spawn(async move {
                        while let Some(Ok(_)) = stream.next().await {
                            local.post(|prefs| prefs.reload());
                        }
                    });
                    preferences.appearance_signals.borrow_mut().push(slot);
                }
            }
        }
        preferences.reload();
        preferences
    }
    pub fn reload(&self) {
        let (theme, size) = {
            let mut settings = self.settings.borrow_mut();
            settings.reload();
            let theme = settings.string_value("Appearance/CursorTheme", "default");
            let size = if settings.contains("Appearance/CursorSize") {
                settings.int_value("Appearance/CursorSize", 0)
            } else {
                i64::from(theme::default_size())
            };
            (theme, i32::try_from(size).unwrap_or(0))
        };
        if let Some(cursor) = self.cursor.upgrade() {
            cursor.set_theme(&theme, size);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{core::main_loop::MainLoop, input::seat::Seat, scene::scene::Scene};
    use lawn_toolkit::base::uuid::Uuid;
    use std::{
        thread,
        time::{Duration, Instant},
    };
    struct Fixture {
        cursor: Rc<Cursor>,
        _scene: Scene,
        main: MainLoop,
        path: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let main = MainLoop::new().unwrap();
            let scene = Scene::default();
            let seat = Seat::new();
            let cursor = Cursor::new(&seat, scene.root(), main.event_loop(), 24);
            let directory =
                std::env::temp_dir().join(format!("lawn-cursor-prefs-{}", Uuid::generate()));
            std::fs::create_dir_all(&directory).unwrap();
            Self {
                cursor,
                _scene: scene,
                main,
                path: directory.join("services.conf"),
            }
        }
        fn wait(&self, condition: impl Fn() -> bool) {
            let end = Instant::now() + Duration::from_secs(2);
            while !condition() {
                self.main.event_loop().dispatch().unwrap();
                assert!(Instant::now() < end);
                thread::sleep(Duration::from_millis(1));
            }
        }
        fn replace(&self, text: &str) {
            let temp = self.path.with_extension("tmp");
            std::fs::write(&temp, text).unwrap();
            std::fs::rename(temp, &self.path).unwrap();
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.path.parent().unwrap());
        }
    }
    #[test]
    fn source_directory_watch_follows_replacement_and_size_defaults() {
        let f = Fixture::new();
        let prefs =
            Preferences::with_settings(&f.cursor, f.main.event_loop(), f.path.clone(), None);
        assert_eq!(f.cursor.size(), 24);
        assert_eq!(f.cursor.theme(), "default");
        f.replace("[Appearance]\nCursorTheme=One\nCursorSize=48\n");
        f.wait(|| f.cursor.theme() == "One" && f.cursor.size() == 48);
        f.replace("[Appearance]\nCursorTheme=Two\nCursorSize=9223372036854775807\n");
        f.wait(|| f.cursor.theme() == "Two" && f.cursor.size() == 16);
        f.replace("[Appearance]\nCursorTheme=../escape\n");
        f.wait(|| f.cursor.theme() == "default" && f.cursor.size() == 24);
        assert!(prefs.watch.borrow().as_ref().unwrap().is_active());
        drop(prefs);
        f.replace("[Appearance]\nCursorTheme=AfterDrop\nCursorSize=64\n");
        for _ in 0..5 {
            f.main.event_loop().dispatch().unwrap();
        }
        assert_eq!(f.cursor.theme(), "default");
    }
    #[test]
    fn source_actual_dbus_appearance_signals_reload_isolated_file() {
        let f = Fixture::new();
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
        let prefs = Preferences::with_authority(
            &f.cursor,
            f.main.event_loop(),
            f.path.clone(),
            Some(server),
            ":1.11",
        );
        assert_eq!(prefs.appearance_signals.borrow().len(), 2);
        // Isolate signal delivery: directory replacement has its own native test.
        prefs.watch.borrow_mut().take();
        f.replace("[Appearance]\nCursorTheme=SignalTheme\nCursorSize=32\n");
        async_io::block_on(client.emit_signal(PATH, INTERFACE, "cursorThemeChanged", &())).unwrap();
        f.wait(|| f.cursor.theme() == "SignalTheme" && f.cursor.size() == 32);
        f.replace("[Appearance]\nCursorTheme=SignalTheme\nCursorSize=64\n");
        async_io::block_on(client.emit_signal(PATH, INTERFACE, "cursorSizeChanged", &())).unwrap();
        f.wait(|| f.cursor.size() == 64);
    }
}
