// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use lawn_compositor::shell::menubar::wireless_status::*;
use lawn_toolkit::base::signal::Signal;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};

#[derive(Default)]
struct Client {
    ready: Cell<bool>,
    manager: RefCell<ManagerProperties>,
    connections: RefCell<Vec<ActiveConnection>>,
    devices: RefCell<BTreeMap<String, WirelessDevice>>,
    points: RefCell<BTreeMap<String, AccessPoint>>,
    calls: RefCell<Vec<String>>,
    changed: Signal<()>,
    ready_changed: Signal<()>,
}
impl WirelessClient for Client {
    fn ready(&self) -> bool {
        self.ready.get()
    }
    fn manager(&self) -> ManagerProperties {
        self.manager.borrow().clone()
    }
    fn active_connections(&self) -> Vec<ActiveConnection> {
        self.connections.borrow().clone()
    }
    fn wireless_device(&self, path: &str) -> WirelessDevice {
        self.calls.borrow_mut().push(format!("device:{path}"));
        self.devices.borrow().get(path).cloned().unwrap_or_default()
    }
    fn access_point(&self, path: &str) -> AccessPoint {
        self.calls.borrow_mut().push(format!("ap:{path}"));
        self.points.borrow().get(path).cloned().unwrap_or_default()
    }
    fn ssid_hidden(&self, ssid: &[u8]) -> bool {
        self.calls.borrow_mut().push(format!("hidden:{ssid:?}"));
        ssid.is_empty()
    }
    fn ssid_label(&self, ssid: &[u8]) -> String {
        self.calls.borrow_mut().push(format!("label:{ssid:?}"));
        "framework SSID".into()
    }
    fn strength_icon(&self, strength: i32) -> String {
        self.calls.borrow_mut().push(format!("strength:{strength}"));
        format!("framework {strength}")
    }
    fn changed(&self) -> &Signal<()> {
        &self.changed
    }
    fn ready_changed(&self) -> &Signal<()> {
        &self.ready_changed
    }
}
#[derive(Default)]
struct Handler {
    active: Cell<bool>,
    changed: Signal<()>,
}
impl WirelessHandler for Handler {
    fn hotspot_active(&self) -> bool {
        self.active.get()
    }
    fn hotspot_active_changed(&self) -> &Signal<()> {
        &self.changed
    }
}
fn active(path: &str, kind: &str, state: u32, devices: &[&str], id: &str) -> ActiveConnection {
    ActiveConnection {
        path: path.into(),
        connection_type: kind.into(),
        state,
        devices: devices.iter().map(|d| d.to_string()).collect(),
        id: id.into(),
    }
}
#[test]
fn source_uses_primary_wifi_first_device_ignores_hotspot_and_retains_wired() {
    let client = Rc::new(Client::default());
    client.manager.replace(ManagerProperties {
        wireless_hardware_enabled: true,
        wireless_enabled: true,
        primary_connection: Some("/wifi2".into()),
    });
    client.connections.replace(vec![
        active(
            "/hotspot",
            "802-11-wireless",
            ACTIVE_ACTIVATED,
            &["/hot"],
            "host",
        ),
        active(
            "/wifi1",
            "802-11-wireless",
            ACTIVE_ACTIVATED,
            &["/a"],
            "profile1",
        ),
        active(
            "/wifi2",
            "802-11-wireless",
            ACTIVE_ACTIVATED,
            &["/b", "/ignored"],
            "profile2",
        ),
        active("/wifi3", "802-11-wireless", 1, &["/not_active"], "profile3"),
        active("/cable", "802-3-ethernet", ACTIVE_ACTIVATED, &[], "Wired"),
        active("/empty", "802-11-wireless", ACTIVE_ACTIVATED, &[], "Empty"),
    ]);
    client.devices.replace(BTreeMap::from([
        (
            "/hot".into(),
            WirelessDevice {
                mode: MODE_AP,
                active_access_point: Some("/never".into()),
            },
        ),
        (
            "/a".into(),
            WirelessDevice {
                mode: 2,
                active_access_point: Some("/ap1".into()),
            },
        ),
        (
            "/b".into(),
            WirelessDevice {
                mode: 2,
                active_access_point: Some("/ap2".into()),
            },
        ),
    ]));
    client.points.replace(BTreeMap::from([
        (
            "/ap1".into(),
            AccessPoint {
                ssid: vec![255, 0, 99],
                strength: 77,
            },
        ),
        (
            "/ap2".into(),
            AccessPoint {
                ssid: vec![],
                strength: 12,
            },
        ),
    ]));
    let handler = Rc::new(Handler::default());
    let status = WirelessStatus::new(client.clone(), handler.clone());
    assert_eq!(status.network(), Network::default());
    assert!(client.calls.borrow().is_empty());
    assert!(Rc::ptr_eq(status.handler(), &handler));
    let events = Rc::new(Cell::new(0));
    let counter = events.clone();
    let _change = status
        .changed
        .connect(move |_| counter.set(counter.get() + 1));
    client.ready.set(true);
    client.ready_changed.emit(());
    assert_eq!(
        status.network(),
        Network {
            wireless_hw_enabled: true,
            wireless_enabled: true,
            wireless_name: "profile2".into(),
            wireless_icon: "framework 12".into(),
            ..Default::default()
        }
    );
    assert_eq!(
        client.calls.borrow().as_slice(),
        &[
            "device:/hot",
            "device:/a",
            "device:/b",
            "ap:/ap2",
            "hidden:[]",
            "strength:12"
        ]
    );
    assert_eq!(events.get(), 1);
    client.calls.borrow_mut().clear();
    client.manager.borrow_mut().primary_connection = Some("/vpn".into());
    client.changed.emit(());
    assert_eq!(
        status.network(),
        Network {
            wireless_hw_enabled: true,
            wireless_enabled: true,
            wireless_name: "framework SSID".into(),
            wireless_icon: "framework 77".into(),
            wired: true,
            ..Default::default()
        }
    );
    assert_eq!(
        client.calls.borrow().as_slice(),
        &[
            "device:/hot",
            "device:/a",
            "device:/b",
            "ap:/ap1",
            "hidden:[255, 0, 99]",
            "label:[255, 0, 99]",
            "strength:77"
        ]
    );
    client.calls.borrow_mut().clear();
    handler.active.set(true);
    handler.changed.emit(());
    assert!(status.network().hotspot_active);
    assert!(client.calls.borrow().is_empty()); // source hotspot event does not refresh graph
    client.ready.set(false);
    client.ready_changed.emit(());
    assert_eq!(
        status.network(),
        Network {
            hotspot_active: true,
            ..Default::default()
        }
    );
    assert_eq!(events.get(), 4);
}
#[test]
fn source_hotspot_not_a_network_and_missing_access_point_uses_profile() {
    let c = Rc::new(Client::default());
    c.ready.set(true);
    c.connections.replace(vec![active(
        "/hot",
        "802-11-wireless",
        ACTIVE_ACTIVATED,
        &["/device"],
        "hotspot",
    )]);
    c.devices.borrow_mut().insert(
        "/device".into(),
        WirelessDevice {
            mode: MODE_AP,
            ..Default::default()
        },
    );
    let h = Rc::new(Handler::default());
    h.active.set(true);
    let s = WirelessStatus::new(c.clone(), h);
    assert_eq!(
        s.network(),
        Network {
            hotspot_active: true,
            ..Default::default()
        }
    );
    c.connections.replace(vec![active(
        "/wifi",
        "802-11-wireless",
        ACTIVE_ACTIVATED,
        &["/missing"],
        "hidden profile",
    )]);
    c.changed.emit(());
    assert_eq!(
        s.network(),
        Network {
            hotspot_active: true,
            wireless_name: "hidden profile".into(),
            wireless_icon: "framework 0".into(),
            ..Default::default()
        }
    );
    assert!(c.calls.borrow().contains(&"ap:".into()));
}
