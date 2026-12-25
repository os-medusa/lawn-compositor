// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use lawn_toolkit::base::signal::{Signal, Subscription};
use std::{cell::RefCell, rc::Rc};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Network {
    pub wireless_hw_enabled: bool,
    pub wireless_enabled: bool,
    pub hotspot_active: bool,
    pub wireless_name: String,
    pub wireless_icon: String,
    pub wired: bool,
}

// The source reads these from the Framework NetworkManager Client. Adapters
// preserve active-connection order, the first device, optional ObjectPaths,
// and byte SSIDs, and implement wifi utilities by delegating to Framework.
pub const ACTIVE_ACTIVATED: u32 = 2;
pub const MODE_AP: u32 = 3;
#[derive(Clone, Debug, Default)]
pub struct ManagerProperties {
    pub wireless_hardware_enabled: bool,
    pub wireless_enabled: bool,
    pub primary_connection: Option<String>,
}
#[derive(Clone, Debug, Default)]
pub struct ActiveConnection {
    pub path: String,
    pub connection_type: String,
    pub state: u32,
    pub devices: Vec<String>,
    pub id: String,
}
#[derive(Clone, Debug, Default)]
pub struct WirelessDevice {
    pub mode: u32,
    pub active_access_point: Option<String>,
}
#[derive(Clone, Debug, Default)]
pub struct AccessPoint {
    pub ssid: Vec<u8>,
    pub strength: u8,
}
/// No direct NetworkManager bus, no duplicated SSID/strength policy.
pub trait WirelessClient {
    fn ready(&self) -> bool;
    fn manager(&self) -> ManagerProperties;
    fn active_connections(&self) -> Vec<ActiveConnection>;
    fn wireless_device(&self, path: &str) -> WirelessDevice;
    fn access_point(&self, path: &str) -> AccessPoint;
    fn ssid_hidden(&self, ssid: &[u8]) -> bool;
    fn ssid_label(&self, ssid: &[u8]) -> String;
    fn strength_icon(&self, strength: i32) -> String;
    fn changed(&self) -> &Signal<()>;
    fn ready_changed(&self) -> &Signal<()>;
}
pub trait WirelessHandler {
    fn hotspot_active(&self) -> bool;
    fn hotspot_active_changed(&self) -> &Signal<()>;
}
#[derive(Default)]
struct Active {
    name: String,
    icon: String,
    wired: bool,
}
pub struct WirelessStatus<C: WirelessClient + ?Sized, H: WirelessHandler + ?Sized> {
    client: Rc<C>,
    handler: Rc<H>,
    active: RefCell<Active>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub changed: Signal<()>,
}
impl<C: WirelessClient + ?Sized + 'static, H: WirelessHandler + ?Sized + 'static>
    WirelessStatus<C, H>
{
    pub fn new(client: Rc<C>, handler: Rc<H>) -> Rc<Self> {
        let status = Rc::new(Self {
            client,
            handler,
            active: Default::default(),
            subscriptions: Default::default(),
            changed: Default::default(),
        });
        for signal in [status.client.changed(), status.client.ready_changed()] {
            let weak = Rc::downgrade(&status);
            status
                .subscriptions
                .borrow_mut()
                .push(signal.connect(move |_| {
                    if let Some(status) = weak.upgrade() {
                        status.update_active_connection();
                        status.changed.emit(());
                    }
                }));
        }
        let weak = Rc::downgrade(&status);
        status
            .subscriptions
            .borrow_mut()
            .push(status.handler.hotspot_active_changed().connect(move |_| {
                if let Some(status) = weak.upgrade() {
                    status.changed.emit(());
                }
            }));
        status.update_active_connection();
        status
    }
    pub fn handler(&self) -> &Rc<H> {
        &self.handler
    }
    pub fn network(&self) -> Network {
        let manager = if self.client.ready() {
            self.client.manager()
        } else {
            Default::default()
        };
        let active = self.active.borrow();
        Network {
            wireless_hw_enabled: manager.wireless_hardware_enabled,
            wireless_enabled: manager.wireless_enabled,
            hotspot_active: self.handler.hotspot_active(),
            wireless_name: active.name.clone(),
            wireless_icon: active.icon.clone(),
            wired: active.wired,
        }
    }
    fn update_active_connection(&self) {
        let mut result = Active::default();
        if self.client.ready() {
            let manager = self.client.manager();
            let mut chosen: Option<(ActiveConnection, WirelessDevice)> = None;
            let mut wired_active = false;
            for active in self.client.active_connections() {
                if active.connection_type == "802-3-ethernet" && active.state == ACTIVE_ACTIVATED {
                    wired_active = true;
                }
                if active.connection_type != "802-11-wireless" || active.state != ACTIVE_ACTIVATED {
                    continue;
                }
                let Some(device) = active.devices.first() else {
                    continue;
                };
                let device = self.client.wireless_device(device);
                // A hotspot is not a network this machine is on.
                if device.mode == MODE_AP {
                    continue;
                }
                if chosen.is_none() || manager.primary_connection.as_ref() == Some(&active.path) {
                    chosen = Some((active, device));
                }
            }
            // VPN hides the underlying route; the cable normally outranks
            // Wi-Fi unless Wi-Fi is itself the primary connection.
            result.wired = wired_active
                && !chosen.as_ref().is_some_and(|(active, _)| {
                    manager.primary_connection.as_ref() == Some(&active.path)
                });
            if let Some((chosen, device)) = chosen {
                let ap = self
                    .client
                    .access_point(device.active_access_point.as_deref().unwrap_or(""));
                result.name = if self.client.ssid_hidden(&ap.ssid) {
                    chosen.id
                } else {
                    self.client.ssid_label(&ap.ssid)
                };
                result.icon = self.client.strength_icon(i32::from(ap.strength));
            }
        }
        self.active.replace(result);
    }
}
