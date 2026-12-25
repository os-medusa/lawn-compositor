// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Exact source org.cutefish.Dock service, registered only on an explicitly
//! supplied host connection. All mutations are on Toolkit's local event loop.
#![allow(non_snake_case)] // D-Bus argument name iconSize must match the source ABI.
use super::{SERVICE_NAME, SERVICE_PATH};
use crate::{
    ipc::local_dispatch::{LocalEndpoint, LocalProxy},
    scene::animation_types::MinimizeEffect,
    shell::dock::dock_settings::{Direction, DockSettings, Style, Visibility},
};
use lawn_toolkit::base::{
    dbus::{Connection, Object},
    event_loop::EventLoop,
};
use std::rc::Rc;
struct Wire {
    local: LocalProxy<DockSettings>,
}
impl Wire {
    async fn dispatch(
        &self,
        f: impl FnOnce(Rc<DockSettings>) + Send + 'static,
    ) -> zbus::fdo::Result<()> {
        self.local
            .call(f)
            .await
            .ok_or_else(|| zbus::fdo::Error::Failed("Dock unavailable".into()))
    }
}
#[allow(non_snake_case)]
#[zbus::interface(name = "org.cutefish.Dock")]
impl Wire {
    #[zbus(name = "setDirection")]
    async fn set_direction(&self, direction: i32) -> zbus::fdo::Result<()> {
        self.dispatch(move |s| s.set_direction(Direction::from_int(direction)))
            .await
    }
    #[zbus(name = "setIconSize")]
    async fn set_icon_size(&self, iconSize: i32) -> zbus::fdo::Result<()> {
        self.dispatch(move |s| s.set_icon_size(iconSize)).await
    }
    #[zbus(name = "setVisibility")]
    async fn set_visibility(&self, visibility: i32) -> zbus::fdo::Result<()> {
        self.dispatch(move |s| s.set_visibility(Visibility::from_int(visibility)))
            .await
    }
    #[zbus(name = "setStyle")]
    async fn set_style(&self, style: i32) -> zbus::fdo::Result<()> {
        self.dispatch(move |s| {
            s.set_style(if style == 1 {
                Style::Docked
            } else {
                Style::Floating
            })
        })
        .await
    }
    #[zbus(name = "setGlassTint")]
    async fn set_glass_tint(&self, tint: f64) -> zbus::fdo::Result<()> {
        self.dispatch(move |s| s.set_glass_tint(tint)).await
    }
    #[zbus(name = "setMinimizedArea")]
    async fn set_minimized_area(&self, enabled: bool) -> zbus::fdo::Result<()> {
        self.dispatch(move |s| s.set_minimized_area(enabled)).await
    }
    #[zbus(name = "setMinimizeEffect")]
    async fn set_minimize_effect(&self, effect: i32) -> zbus::fdo::Result<()> {
        self.dispatch(move |s| s.set_minimize_effect(MinimizeEffect::from_int(effect)))
            .await
    }
    #[zbus(name = "setMagnifiedIconSize")]
    async fn set_magnified_icon_size(&self, size: i32) -> zbus::fdo::Result<()> {
        self.dispatch(move |s| s.set_magnified_icon_size(size))
            .await
    }
}
pub(super) struct Service {
    connection: Connection,
    object: Option<Object<Wire>>,
    _endpoint: LocalEndpoint<DockSettings>,
}
impl Service {
    pub(super) fn register(
        ev: &Rc<EventLoop>,
        settings: &Rc<DockSettings>,
        connection: &Connection,
    ) -> Option<Self> {
        let endpoint = LocalEndpoint::register(settings, ev);
        let object = async_io::block_on(Object::publish(
            connection,
            SERVICE_PATH,
            Wire {
                local: endpoint.proxy(),
            },
        ))
        .ok()?;
        if !async_io::block_on(connection.request_name(SERVICE_NAME)).unwrap_or(false) {
            let _ = async_io::block_on(object.unpublish());
            return None;
        }
        Some(Self {
            connection: connection.clone(),
            object: Some(object),
            _endpoint: endpoint,
        })
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        if let Some(object) = self.object.take() {
            let _ = async_io::block_on(object.unpublish());
        }
        let _ = async_io::block_on(self.connection.release_name(SERVICE_NAME));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::main_loop::MainLoop;
    use std::{
        fs,
        path::PathBuf,
        sync::{
            atomic::{AtomicU32, Ordering},
            mpsc,
        },
        thread,
        time::{Duration, Instant},
    };
    #[test]
    fn exact_dock_service_updates_source_owned_prefs_on_isolated_peer() {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        struct Dir(PathBuf);
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = Dir(std::env::temp_dir().join(format!(
            "lawn-dock-service-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir(&root.0).unwrap();
        let main = MainLoop::new().unwrap();
        let ev = main.event_loop();
        let settings = DockSettings::new(root.0.join("shell.conf")).unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        while !settings.is_ready() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(1));
        }
        struct Ready;
        #[zbus::interface(name = "org.lawn.Ready")]
        impl Ready {
            fn ping(&self) -> bool {
                true
            }
        }
        let (server, client) = async_io::block_on(async {
            use zbus::{
                Guid,
                connection::{Builder, socket::Channel},
            };
            let (a, b) = Channel::pair();
            let g = Guid::generate();
            let server = Builder::authenticated_socket(a, g.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.41")
                .unwrap()
                .serve_at("/org/lawn/Ready", Ready)
                .unwrap()
                .build()
                .await
                .unwrap();
            let client = Builder::authenticated_socket(b, g)
                .unwrap()
                .p2p()
                .unique_name(":1.42")
                .unwrap()
                .build()
                .await
                .unwrap();
            (
                Connection::from_native(server),
                Connection::from_native(client),
            )
        });
        let service = Service::register(ev, &settings, &server).unwrap();
        assert!(Service::register(ev, &settings, &server).is_none());
        fn call<B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static>(
            ev: &EventLoop,
            client: &Connection,
            method: &'static str,
            body: B,
        ) -> lawn_toolkit::base::dbus::Reply<()> {
            let client = client.clone();
            let (tx, rx) = mpsc::sync_channel(1);
            let h = thread::spawn(move || {
                let v = async_io::block_on(
                    client
                        .proxy(":1.41", "/Dock", "org.cutefish.Dock")
                        .call(method, &body),
                );
                let _ = tx.send(v);
            });
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                match rx.try_recv() {
                    Ok(v) => {
                        h.join().unwrap();
                        return v;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => panic!("peer worker"),
                    _ => (),
                };
                ev.dispatch().unwrap();
                assert!(Instant::now() < until);
                thread::sleep(Duration::from_millis(1));
            }
        }
        call(ev, &client, "setDirection", 0i32).unwrap();
        assert_eq!(settings.direction(), Direction::Left);
        call(ev, &client, "setIconSize", 68i32).unwrap();
        assert_eq!(settings.icon_size(), 68);
        call(ev, &client, "setVisibility", 2i32).unwrap();
        assert_eq!(settings.visibility(), Visibility::IntellHide);
        call(ev, &client, "setStyle", 1i32).unwrap();
        assert_eq!(settings.style(), Style::Docked);
        call(ev, &client, "setGlassTint", 0.7f64).unwrap();
        assert_eq!(settings.glass_tint(), 0.7);
        call(ev, &client, "setMinimizedArea", false).unwrap();
        assert!(!settings.minimized_area());
        call(ev, &client, "setMinimizeEffect", 1i32).unwrap();
        assert_eq!(settings.minimize_effect(), MinimizeEffect::from_int(1));
        call(ev, &client, "setMagnifiedIconSize", 99i32).unwrap();
        assert_eq!(settings.magnified_icon_size(), 99);
        assert!(call(ev, &client, "SetDirection", 1i32).is_err());
        drop(service);
        assert!(call(ev, &client, "setDirection", 1i32).is_err());
        assert!(Service::register(ev, &settings, &server).is_some());
        drop(settings);
        crate::shell::common::file_thread::wait_for_file_thread();
        assert!(root.0.join("shell.conf").is_file());
    }
}
