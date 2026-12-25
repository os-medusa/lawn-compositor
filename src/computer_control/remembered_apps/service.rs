// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Settings-only interface from remembered_apps.cpp. No grant or input method
//! is exposed, only listing and revocation of already remembered entries.
use super::RememberedApps;
use crate::ipc::local_dispatch::{LocalEndpoint, LocalProxy};
use lawn_toolkit::base::{
    dbus::{Connection, Object},
    dbus_types::{Value, Variant, VariantMap},
    event_loop::EventLoop,
    signal::Subscription,
};
use std::rc::Rc;
pub const SERVICE: &str = "org.cutefish.ComputerControl1";
pub const PATH: &str = "/org/cutefish/ComputerControl1";
struct Wire {
    local: LocalProxy<RememberedApps>,
}
#[zbus::interface(name = "org.cutefish.ComputerControl1")]
impl Wire {
    #[zbus(name = "allowedApps")]
    async fn allowed_apps(&self) -> zbus::fdo::Result<Vec<VariantMap>> {
        self.local
            .call(|apps| {
                apps.allowed_apps()
                    .into_iter()
                    .map(|a| {
                        [("path", a.path), ("name", a.name), ("app_id", a.app_id)]
                            .into_iter()
                            .filter_map(|(k, v)| {
                                Variant::try_from(Value::from(v))
                                    .ok()
                                    .map(|v| (k.into(), v))
                            })
                            .collect::<VariantMap>()
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .ok_or_else(|| zbus::fdo::Error::Failed("Computer control settings unavailable".into()))
    }
    #[zbus(name = "forget")]
    async fn forget(&self, path: String) -> zbus::fdo::Result<()> {
        self.local
            .call(move |a| a.forget(&path))
            .await
            .ok_or_else(|| zbus::fdo::Error::Failed("Computer control settings unavailable".into()))
    }
    #[zbus(signal, name = "changed")]
    async fn changed(emitter: &zbus::object_server::SignalEmitter<'_>) -> zbus::Result<()>;
}
pub(super) struct Service {
    connection: Connection,
    object: Option<Object<Wire>>,
    _endpoint: LocalEndpoint<RememberedApps>,
    _subscription: Subscription,
}
impl Service {
    pub(super) fn register(
        apps: &Rc<RememberedApps>,
        ev: &Rc<EventLoop>,
        connection: &Connection,
    ) -> Option<Self> {
        let endpoint = LocalEndpoint::register(apps, ev);
        let o = async_io::block_on(Object::publish(
            connection,
            PATH,
            Wire {
                local: endpoint.proxy(),
            },
        ))
        .ok()?;
        if !async_io::block_on(connection.request_name(SERVICE)).unwrap_or(false) {
            let _ = async_io::block_on(o.unpublish());
            return None;
        }
        let bus = connection.clone();
        let sub = apps.changed.connect(move |_| {
            let c = bus.clone();
            bus.native()
                .executor()
                .spawn(
                    async move {
                        let _ = c.emit_signal(PATH, SERVICE, "changed", &()).await;
                    },
                    "lawn-remembered-changed",
                )
                .detach();
        });
        Some(Self {
            connection: connection.clone(),
            object: Some(o),
            _endpoint: endpoint,
            _subscription: sub,
        })
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        if let Some(object) = self.object.take() {
            let _ = async_io::block_on(object.unpublish());
        }
        let _ = async_io::block_on(self.connection.release_name(SERVICE));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_control::remembered_apps::AgentApplication;
    use futures_lite::StreamExt;
    use lawn_toolkit::base::dbus::MatchRule;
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
    fn call<
        B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
        R: for<'a> zbus::zvariant::DynamicDeserialize<'a> + Send + 'static,
    >(
        ev: &EventLoop,
        c: &Connection,
        method: &'static str,
        body: B,
    ) -> lawn_toolkit::base::dbus::Reply<R> {
        let c = c.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let reply = async_io::block_on(c.proxy(":1.93", PATH, SERVICE).call(method, &body));
            let _ = tx.send(reply);
        });
        let limit = Instant::now() + Duration::from_secs(4);
        loop {
            match rx.try_recv() {
                Ok(v) => {
                    worker.join().unwrap();
                    return v;
                }
                Err(mpsc::TryRecvError::Disconnected) => panic!("peer failure"),
                _ => {}
            }
            ev.dispatch().unwrap();
            assert!(Instant::now() < limit);
            thread::sleep(Duration::from_millis(1));
        }
    }
    #[test]
    fn settings_bus_only_lists_and_revokes_no_permission_grant_method() {
        use zbus::{
            Guid,
            connection::{Builder, socket::Channel},
        };
        static SEQ: AtomicU32 = AtomicU32::new(0);
        struct Dir(PathBuf);
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = Dir(std::env::temp_dir().join(format!(
            "lawn-permission-settings-fixture-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir(&root.0).unwrap();
        let ev = EventLoop::new().unwrap();
        let apps = Rc::new(RememberedApps::new(root.0.join("compositor.conf")));
        let app = AgentApplication {
            path: "/fixture/executable".into(),
            file: "1:2:3.4".into(),
        };
        apps.remember(&app, "Synthetic", "fixture");
        struct Ready;
        #[zbus::interface(name = "org.lawn.Ready")]
        impl Ready {
            fn ping(&self) -> bool {
                true
            }
        }
        let (server, client) = async_io::block_on(async {
            let (a, b) = Channel::pair();
            let g = Guid::generate();
            let server = Builder::authenticated_socket(a, g.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.93")
                .unwrap()
                .serve_at("/org/lawn/Ready", Ready)
                .unwrap()
                .build()
                .await
                .unwrap();
            let client = Builder::authenticated_socket(b, g)
                .unwrap()
                .p2p()
                .unique_name(":1.94")
                .unwrap()
                .build()
                .await
                .unwrap();
            (
                Connection::from_native(server),
                Connection::from_native(client),
            )
        });
        assert!(!apps.register_service(&ev, None));
        assert!(apps.register_service(&ev, Some(&server)));
        assert!(apps.register_service(&ev, Some(&server)));
        let rule = MatchRule {
            sender: ":1.93".into(),
            path: PATH.into(),
            interface: SERVICE.into(),
            member: "changed".into(),
            ..Default::default()
        };
        let mut stream = async_io::block_on(client.subscribe(&rule)).unwrap();
        let v: Vec<VariantMap> = call(&ev, &client, "allowedApps", ()).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(<&str>::try_from(&v[0]["path"]).unwrap(), app.path);
        assert!(!v[0].contains_key("file"));
        let refused: lawn_toolkit::base::dbus::Reply<()> = call(
            &ev,
            &client,
            "remember",
            (app.path.clone(), app.file.clone(), "agent", "fixture"),
        );
        assert!(refused.is_err());
        call::<_, ()>(&ev, &client, "forget", (app.path.clone(),)).unwrap();
        let changed = async_io::block_on(futures_lite::future::or(
            async { stream.next().await.is_some() },
            async {
                async_io::Timer::after(Duration::from_secs(2)).await;
                false
            },
        ));
        assert!(changed);
        let v: Vec<VariantMap> = call(&ev, &client, "allowedApps", ()).unwrap();
        assert!(v.is_empty());
        assert!(!apps.allows(&app));
    }
}
