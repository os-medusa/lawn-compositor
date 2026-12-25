// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::control_center_services::*;
use lawn_toolkit::base::{event_loop::EventLoop, i18n::tr, signal::Signal, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
pub const SCAN_INTERVAL: Duration = Duration::from_secs(15);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
pub const PROFILES: [(&str, &str); 3] = [
    ("power-saver", "Power save"),
    ("balanced", "Balanced"),
    ("performance", "Performance"),
];
pub fn ethernet_status(state: Ethernet) -> String {
    tr(match state {
        Ethernet::Connected => "Connected",
        Ethernet::Connecting => "Connecting",
        Ethernet::Disconnecting => "Disconnecting",
        _ => "Disconnected",
    })
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detail {
    Network,
    Ethernet,
    Bluetooth,
    Volume,
    Battery,
}
impl Detail {
    pub fn labels(self) -> (String, String, &'static str) {
        let (a, b, c) = match self {
            Self::Network => ("Wi-Fi", "Wi-Fi Settings", "wlan"),
            Self::Ethernet => ("Ethernet", "Ethernet Settings", "ethernet"),
            Self::Bluetooth => ("Bluetooth", "Bluetooth Settings", "bluetooth"),
            Self::Volume => ("Sound", "Sound Settings", "sound"),
            Self::Battery => ("Battery", "Battery Settings", "battery"),
        };
        (tr(a), tr(b), c)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowAction {
    StopHotspot,
    Network(usize),
    Bluetooth(usize),
    AudioOutput(u32),
    PowerProfile(&'static str),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelRow {
    pub text: String,
    pub glyph: String,
    pub detail: String,
    pub active: bool,
    pub bold: bool,
    pub busy: bool,
    pub locked: bool,
    pub enabled: bool,
    pub trailing: String,
    pub action: RowAction,
}
impl PanelRow {
    fn new(action: RowAction, text: String, glyph: String) -> Self {
        Self {
            text,
            glyph,
            detail: String::new(),
            active: false,
            bold: false,
            busy: false,
            locked: false,
            enabled: true,
            trailing: String::new(),
            action,
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct PanelState {
    pub title: String,
    pub settings_text: String,
    pub settings_page: &'static str,
    pub title_detail: String,
    pub switch: Option<(bool, bool)>,
    pub body_visible: bool,
    pub labels: Vec<String>,
    pub rows: Vec<PanelRow>,
    pub heading: Option<String>,
    pub volume: Option<f64>,
    pub volume_icon: &'static str,
}
impl PanelState {
    fn new(detail: Detail) -> Self {
        let (title, settings_text, settings_page) = detail.labels();
        Self {
            title,
            settings_text,
            settings_page,
            title_detail: String::new(),
            switch: None,
            body_visible: true,
            labels: vec![],
            rows: vec![],
            heading: None,
            volume: None,
            volume_icon: volume_icon_name(false, 0.),
        }
    }
}
/// A panel's view model. The existing shell popup/embedded-window host is
/// responsible for painting, row widgets and animation; these timers/actions
/// preserve the source's behaviour independently of rendering.
pub struct StatusPanel {
    detail: Detail,
    services: Rc<dyn ControlCenterServices>,
    shown: Cell<bool>,
    requested: Cell<Option<bool>>,
    scan: Rc<Timer>,
    request: Rc<Timer>,
    state: RefCell<PanelState>,
    listed: RefCell<ServiceState>,
    pub changed: Signal<()>,
    pub close_requested: Signal<()>,
}
impl StatusPanel {
    pub fn new(
        ev: &Rc<EventLoop>,
        detail: Detail,
        services: Rc<dyn ControlCenterServices>,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            detail,
            services,
            shown: Cell::new(false),
            requested: Cell::new(None),
            scan: Timer::new(ev),
            request: Timer::new(ev),
            state: RefCell::new(PanelState::new(detail)),
            listed: Default::default(),
            changed: Default::default(),
            close_requested: Default::default(),
        });
        this.scan.set_interval(SCAN_INTERVAL);
        let weak = Rc::downgrade(&this);
        this.scan.on_timeout(move |_| {
            if let Some(s) = weak.upgrade() {
                s.services.action(ServiceAction::RequestScan);
            }
        });
        this.request.set_interval(REQUEST_TIMEOUT);
        this.request.set_single_shot(true);
        let weak = Rc::downgrade(&this);
        this.request.on_timeout(move |_| {
            if let Some(s) = weak.upgrade() {
                s.requested.set(None);
                s.refresh();
            }
        });
        this.refresh();
        this
    }
    pub fn detail(&self) -> Detail {
        self.detail
    }
    pub fn state(&self) -> PanelState {
        self.state.borrow().clone()
    }
    pub fn opened(&self) {
        self.set_shown(true);
        if self.detail == Detail::Network && self.services.state().network.wireless_enabled {
            self.services.action(ServiceAction::RequestScan);
        }
    }
    pub fn set_shown(&self, shown: bool) {
        self.shown.set(shown);
        self.update_scans(self.services.state().network.wireless_enabled);
    }
    pub fn scans_active(&self) -> bool {
        self.scan.is_active()
    }
    fn update_scans(&self, wireless: bool) {
        if self.detail == Detail::Network && self.shown.get() && wireless {
            let _ = self.scan.start();
        } else {
            self.scan.stop();
        }
    }
    pub fn refresh(&self) {
        let service = self.services.state();
        let mut view = PanelState::new(self.detail);
        match self.detail {
            Detail::Ethernet => {
                view.title_detail = ethernet_status(service.network_devices.ethernet);
                view.labels = [
                    service.network_devices.ipv4.clone(),
                    service.network_devices.ipv6.clone(),
                ]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect();
                view.body_visible = !view.labels.is_empty();
            }
            Detail::Network => {
                let n = &service.network;
                view.switch = Some((n.wireless_hw_enabled, n.wireless_enabled));
                self.update_scans(n.wireless_enabled);
                if n.hotspot_active {
                    let mut row = PanelRow::new(
                        RowAction::StopHotspot,
                        service.hotspot_name.clone(),
                        "network-wireless-hotspot".into(),
                    );
                    row.active = true;
                    row.bold = true;
                    row.detail = tr("Hotspot");
                    view.rows.push(row);
                }
                for (i, w) in service.networks.iter().enumerate() {
                    let mut row =
                        PanelRow::new(RowAction::Network(i), w.name.clone(), w.icon.clone());
                    row.active = w.state == WirelessState::Activated;
                    row.bold = row.active;
                    row.busy = w.state == WirelessState::Activating;
                    row.locked = !matches!(w.security, Security::None | Security::Unknown);
                    row.enabled = row.active || w.state == WirelessState::Deactivated;
                    view.rows.push(row);
                }
                view.body_visible = n.wireless_enabled && !view.rows.is_empty();
            }
            Detail::Bluetooth => {
                if self.requested.get() == Some(service.bluetooth.enabled) {
                    self.requested.set(None);
                    self.request.stop();
                }
                let enabled = self.requested.get().unwrap_or(service.bluetooth.enabled);
                view.switch = Some((true, enabled));
                for (i, d) in service.bluetooth_devices.iter().enumerate() {
                    let mut row = PanelRow::new(
                        RowAction::Bluetooth(i),
                        d.name.clone(),
                        if d.icon.is_empty() {
                            "bluetooth".into()
                        } else {
                            d.icon.clone()
                        },
                    );
                    row.active = d.connected;
                    row.bold = d.connected;
                    row.busy = d.busy;
                    row.enabled = !d.busy;
                    if d.battery_percentage >= 0 {
                        row.trailing = format!("{}%", d.battery_percentage);
                    }
                    view.rows.push(row);
                }
                view.body_visible = enabled && !view.rows.is_empty();
            }
            Detail::Volume => {
                if service.audio.has_sink {
                    view.volume = Some(service.audio.volume);
                } else {
                    view.labels.push(tr("No output device"));
                }
                view.volume_icon = volume_icon_name(service.audio.has_sink, service.audio.volume);
                if !service.outputs.is_empty() {
                    view.heading = Some(tr("Output"));
                }
                for o in &service.outputs {
                    let mut row = PanelRow::new(
                        RowAction::AudioOutput(o.id),
                        o.name.clone(),
                        "audio-volume-high".into(),
                    );
                    row.active = o.is_default;
                    view.rows.push(row);
                }
            }
            Detail::Battery => {
                view.title_detail = format!("{}%", service.charge_percent);
                view.labels.push(tr(if service.on_battery {
                    "Power Source: Battery"
                } else {
                    "Power Source: Power Adapter"
                }));
                if !service.battery_status.is_empty() {
                    view.labels.push(service.battery_status.clone());
                }
                if !service.power_profiles.is_empty() {
                    view.heading = Some(tr("Power Mode"));
                }
                for (id, label) in PROFILES {
                    if service.power_profiles.iter().any(|p| p == id) {
                        let mut row = PanelRow::new(
                            RowAction::PowerProfile(id),
                            tr(label),
                            format!("power-profile-{id}"),
                        );
                        row.active = service.power_profile == id;
                        view.rows.push(row);
                    }
                }
            }
        }
        self.listed.replace(service);
        let changed = *self.state.borrow() != view;
        self.state.replace(view);
        if changed {
            self.changed.emit(());
        }
    }
    pub fn toggle(&self, value: bool) {
        match self.detail {
            Detail::Network if self.services.state().network.wireless_hw_enabled => {
                self.services.action(ServiceAction::EnableWireless(value));
                if value {
                    self.services.action(ServiceAction::RequestScan);
                }
            }
            Detail::Bluetooth => {
                self.requested.set(Some(value));
                let _ = self.request.start();
                self.services
                    .action(ServiceAction::SetBluetoothEnabled(value));
                self.refresh();
            }
            _ => {}
        }
    }
    pub fn click(&self, index: usize) {
        let Some(row) = self.state.borrow().rows.get(index).cloned() else {
            return;
        };
        if !row.enabled {
            return;
        }
        let listed = self.listed.borrow().clone();
        match row.action {
            RowAction::StopHotspot => self.services.action(ServiceAction::StopHotspot),
            RowAction::Network(i) => {
                if let Some(net) = listed.networks.get(i)
                    && self.services.activate_network(net)
                {
                    self.close_requested.emit(());
                }
            }
            RowAction::Bluetooth(i) => {
                if let Some(d) = listed.bluetooth_devices.get(i) {
                    self.services
                        .action(ServiceAction::SetBluetoothDeviceConnected {
                            path: d.path.clone(),
                            connected: !d.connected,
                        });
                }
            }
            RowAction::AudioOutput(id) => {
                if listed.outputs.iter().any(|o| o.id == id && !o.is_default) {
                    self.services.action(ServiceAction::SetDefaultOutput(id));
                }
            }
            RowAction::PowerProfile(id) => self
                .services
                .action(ServiceAction::SetPowerProfile(id.into())),
        }
    }
    pub fn move_volume(&self, value: f64) {
        if self.detail == Detail::Volume && self.services.state().audio.has_sink {
            self.services.action(ServiceAction::SetVolume(value));
            self.services.action(ServiceAction::SetMuted(value == 0.));
        }
    }
    pub fn open_settings(&self) {
        let (_, _, page) = self.detail.labels();
        self.close_requested.emit(());
        self.services
            .action(ServiceAction::OpenSettings(vec!["-m".into(), page.into()]));
    }
}
