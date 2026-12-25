// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source Unity LauncherEntry state and optional explicit session-bus adapter.
use crate::ipc::local_dispatch::LocalEndpoint;
use futures_lite::StreamExt;
use lawn_toolkit::base::{
    dbus::{Connection, MatchRule, Slot},
    dbus_types::{Variant, VariantMap},
    event_loop::EventLoop,
    signal::Signal,
};
use std::rc::Rc;
use std::{cell::RefCell, collections::BTreeMap};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeInteger {
    I64(i64),
    I32(i32),
    U32(u32),
    U64(u64),
}
impl BadgeInteger {
    pub fn value(self) -> i64 {
        match self {
            Self::I64(v) => v,
            Self::I32(v) => i64::from(v),
            Self::U32(v) => i64::from(v),
            Self::U64(v) => v.min(i64::MAX as u64) as i64,
        }
    }
}
#[derive(Default)]
struct Entry {
    count: i64,
    visible: bool,
    sender: String,
}
impl Entry {
    fn shown(&self) -> i64 {
        if self.visible && self.count > 0 {
            self.count
        } else {
            0
        }
    }
}
#[derive(Default)]
pub struct ApplicationBadges {
    entries: RefCell<BTreeMap<String, Entry>>,
    transport: RefCell<Option<Transport>>,
    pub changed: Signal<()>,
}
struct Transport {
    _endpoint: LocalEndpoint<ApplicationBadges>,
    _update: Slot,
    _owner: Slot,
}
fn integer(v: &Variant) -> Option<BadgeInteger> {
    i64::try_from(v)
        .ok()
        .map(BadgeInteger::I64)
        .or_else(|| i32::try_from(v).ok().map(BadgeInteger::I32))
        .or_else(|| u32::try_from(v).ok().map(BadgeInteger::U32))
        .or_else(|| u64::try_from(v).ok().map(BadgeInteger::U64))
}
impl ApplicationBadges {
    pub fn attach(self: &Rc<Self>, ev: &Rc<EventLoop>, bus: &Connection) -> bool {
        self.attach_inner(ev, bus, "org.freedesktop.DBus")
    }
    fn attach_inner(
        self: &Rc<Self>,
        ev: &Rc<EventLoop>,
        bus: &Connection,
        authority: &str,
    ) -> bool {
        if self.transport.borrow().is_some() {
            return true;
        }
        let update_rule = MatchRule {
            interface: "com.canonical.Unity.LauncherEntry".into(),
            member: "Update".into(),
            ..Default::default()
        };
        let owner_rule = MatchRule {
            sender: authority.into(),
            path: "/org/freedesktop/DBus".into(),
            interface: "org.freedesktop.DBus".into(),
            member: "NameOwnerChanged".into(),
            ..Default::default()
        };
        let (mut update, mut owner) = match async_io::block_on(async {
            Ok::<_, lawn_toolkit::base::dbus::Error>((
                bus.subscribe(&update_rule).await?,
                bus.subscribe(&owner_rule).await?,
            ))
        }) {
            Ok(v) => v,
            Err(_) => return false,
        };
        let endpoint = LocalEndpoint::register(self, ev);
        let local = endpoint.proxy();
        let update = bus.spawn(async move {
            while let Some(Ok(message)) = update.next().await {
                let Some(sender) = message.header().sender().map(|n| n.to_string()) else {
                    continue;
                };
                if let Ok((uri, props)) = message.body().deserialize::<(String, VariantMap)>() {
                    let count = props.get("count").and_then(integer);
                    let visible = props
                        .get("count-visible")
                        .and_then(|v| bool::try_from(v).ok());
                    local.post(move |a| a.update(&sender, &uri, count, visible));
                }
            }
        });
        let local = endpoint.proxy();
        let owner = bus.spawn(async move {
            while let Some(Ok(message)) = owner.next().await {
                if let Ok((name, _, new)) = message.body().deserialize::<(String, String, String)>()
                    && name.starts_with(':')
                    && new.is_empty()
                {
                    local.post(move |a| a.sender_vanished(&name));
                }
            }
        });
        self.transport.replace(Some(Transport {
            _endpoint: endpoint,
            _update: update,
            _owner: owner,
        }));
        true
    }
    pub fn desktop_id(uri: &str) -> &str {
        uri.strip_prefix("application://")
            .map_or("", |id| id.strip_suffix(".desktop").unwrap_or(id))
    }
    pub fn count(&self, desktop_id: &str) -> i64 {
        self.entries
            .borrow()
            .get(&desktop_id.to_ascii_lowercase())
            .map_or(0, Entry::shown)
    }
    /// A valid decoded LauncherEntry Update: absent or wrong-type properties
    /// are None, just as in the original VariantMap conversion.
    pub fn update(
        &self,
        sender: &str,
        uri: &str,
        count: Option<BadgeInteger>,
        visible: Option<bool>,
    ) {
        let id = Self::desktop_id(uri);
        if id.is_empty() {
            return;
        }
        let changed = {
            let mut entries = self.entries.borrow_mut();
            let entry = entries.entry(id.to_ascii_lowercase()).or_default();
            let before = entry.shown();
            entry.sender = sender.to_owned();
            if let Some(count) = count {
                entry.count = count.value();
            }
            if let Some(visible) = visible {
                entry.visible = visible;
            }
            before != entry.shown()
        };
        if changed {
            self.changed.emit(());
        }
    }
    /// Called for NameOwnerChanged on a disappearing unique name.
    pub fn sender_vanished(&self, sender: &str) {
        let mut changed = false;
        self.entries.borrow_mut().retain(|_, entry| {
            if entry.sender != sender {
                true
            } else {
                changed |= entry.shown() > 0;
                false
            }
        });
        if changed {
            self.changed.emit(());
        }
    }
}
#[cfg(test)]
mod transport_tests {
    use super::*;
    use std::{
        cell::Cell,
        time::{Duration, Instant},
    };
    #[test]
    fn real_launcher_entry_update_and_authenticated_owner_vanish_on_peer() {
        use zbus::{
            Guid,
            connection::{Builder, socket::Channel},
        };
        let ev = EventLoop::new().unwrap();
        let a = Rc::new(ApplicationBadges::default());
        let (server, client) = async_io::block_on(async {
            let (a, b) = Channel::pair();
            let g = Guid::generate();
            let s = Builder::authenticated_socket(a, g.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.71")
                .unwrap()
                .build()
                .await
                .unwrap();
            let c = Builder::authenticated_socket(b, g)
                .unwrap()
                .p2p()
                .unique_name(":1.72")
                .unwrap()
                .build()
                .await
                .unwrap();
            (Connection::from_native(s), Connection::from_native(c))
        });
        assert!(a.attach_inner(&ev, &client, ":1.71"));
        let changes = Rc::new(Cell::new(0));
        let c = changes.clone();
        let _s = a.changed.connect(move |_| c.set(c.get() + 1));
        let wait = |count: i64| {
            let until = Instant::now() + Duration::from_secs(3);
            while a.count("demo.app") != count {
                ev.dispatch().unwrap();
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let send = |props: VariantMap| {
            async_io::block_on(server.emit_signal(
                "/fixture",
                "com.canonical.Unity.LauncherEntry",
                "Update",
                &("application://Demo.App.desktop", props),
            ))
            .unwrap();
        };
        let mut p = VariantMap::new();
        p.insert("count".into(), Variant::from(17u32));
        p.insert("count-visible".into(), Variant::from(true));
        send(p);
        wait(17);
        assert_eq!(changes.get(), 1);
        let mut p = VariantMap::new();
        p.insert("count".into(), Variant::from(u64::MAX));
        send(p);
        wait(i64::MAX);
        async_io::block_on(server.emit_signal(
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameOwnerChanged",
            &(":1.71", ":1.71", ""),
        ))
        .unwrap();
        wait(0);
        assert_eq!(changes.get(), 3);
    }
}
