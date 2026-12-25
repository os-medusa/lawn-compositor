// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::control_center_services::*;
use crate::{ipc::local_dispatch::LocalEndpoint, shell::common::file_thread::run_on_file_thread};
use lawn_toolkit::base::dbus_types::VariantMap;
use lawn_toolkit::base::{
    dbus::{Connection, Match, PendingCall, Proxy},
    event_loop::EventLoop,
    signal::{Signal, Subscription},
    thread_pool::Job,
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::PathBuf,
    rc::{Rc, Weak},
};
pub const APPEARANCE_SERVICE: &str = "org.cutefish.Services";
pub const APPEARANCE_PATH: &str = "/org/cutefish/Services/Appearance";
pub const APPEARANCE_INTERFACE: &str = "org.cutefish.Services.Appearance";
pub const PRIVACY_SERVICE: &str = "org.cutefish.Privacy";
pub const PRIVACY_PATH: &str = "/org/cutefish/Privacy";
pub const PRIVACY_INTERFACE: &str = "org.cutefish.Privacy";
pub const PRIVACY_STATE: &str = "/var/lib/cutefish-privacy/";
pub const DND_SETTING: &str = "Notifications/DoNotDisturb";
/// Shared contract for the existing NotificationSettings owner. The SessionServices
/// adapter never opens a second settings writer; native owner supplies its state
/// and delegates to these exact-key helpers when reading/writing its own file.
pub fn read_do_not_disturb(settings: &lawn_toolkit::base::settings::Settings) -> bool {
    settings.bool_value(DND_SETTING, false)
}
pub fn write_do_not_disturb(settings: &mut lawn_toolkit::base::settings::Settings, value: bool) {
    settings.set_bool(DND_SETTING, value)
}

/// Mapping of the framework NetworkManager device states; the first native
/// address of the highest-priority carrier-backed wired device wins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkDevice {
    pub is_wifi: bool,
    pub is_ethernet: bool,
    pub carrier: bool,
    pub state: u32,
    pub ipv4: Vec<String>,
    pub ipv6: Vec<String>,
}
pub fn network_devices(ready: bool, devices: &[NetworkDevice]) -> NetworkDevices {
    let mut out = NetworkDevices::default();
    if !ready {
        return out;
    }
    for d in devices {
        if d.is_wifi {
            out.wifi = true
        }
        if !d.is_ethernet || !d.carrier {
            continue;
        }
        let status = match d.state {
            100 => Ethernet::Connected,
            40..=99 => Ethernet::Connecting,
            110 => Ethernet::Disconnecting,
            _ => Ethernet::Disconnected,
        };
        if status > out.ethernet {
            out.ethernet = status;
            out.ipv4 = d.ipv4.first().cloned().unwrap_or_default();
            out.ipv6 = d.ipv6.first().cloned().unwrap_or_default();
        }
    }
    out
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NetworkCommand {
    Deactivate {
        connection: String,
        device: String,
    },
    Activate {
        connection: String,
        device: String,
        specific: String,
    },
    AddAndActivate {
        device: String,
        specific: String,
    },
    ScanInterface(String),
}
/// Adapter boundary for the original client libraries (NetworkManager,
/// BlueZ, PipeWire, menu bar MPRIS, brightness, UPower/powerprofiles and
/// NotificationSettings). Owner changes must emit the real client signal.
pub trait SessionClients {
    fn state(&self) -> ServiceState;
    fn changed(&self) -> &Signal<()>;
    fn vpn_failed(&self) -> &Signal<(String, String)>;
    fn action(&self, action: ServiceAction);
    fn enable_wireless(&self, enabled: bool, done: Box<dyn FnOnce(bool)>);
    fn network_command(&self, command: NetworkCommand);
    fn scanned_access_point(&self, access_point: &str) -> String;
    fn remembers_access_point(&self, access_point: &str) -> bool;
    fn access_point_identity(&self, access_point: &str) -> Option<(String, String, VariantMap)>;
    fn listed_access_point(&self, device: &str, properties: &VariantMap) -> String;
}
struct PendingJoin {
    access_point: String,
    device: String,
    properties: VariantMap,
}
pub struct SessionServices {
    clients: Rc<dyn SessionClients>,
    appearance: Proxy,
    privacy: Proxy,
    requested_wireless: Cell<Option<bool>>,
    wireless_requests: Cell<usize>,
    pending_joins: RefCell<Vec<PendingJoin>>,
    camera_enabled: Cell<bool>,
    microphone_enabled: Cell<bool>,
    device_users_source: RefCell<Option<Rc<dyn Fn() -> Vec<DeviceUser>>>>,
    changed: Signal<()>,
    vpn_failed: Signal<(String, String)>,
    change_timer: Rc<Timer>,
    subscriptions: RefCell<Vec<Subscription>>,
    matches: RefCell<Vec<Match>>,
    calls: RefCell<BTreeMap<u64, PendingCall>>,
    next_call: Cell<u64>,
    privacy_state: RefCell<Option<Job>>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    this: Weak<Self>,
}
impl SessionServices {
    pub fn new(
        ev: &Rc<EventLoop>,
        clients: Rc<dyn SessionClients>,
        session_bus: Option<Connection>,
        system_bus: Option<Connection>,
        privacy_state_dir: PathBuf,
    ) -> Rc<Self> {
        let this = Rc::new_cyclic(|weak| Self {
            clients: clients.clone(),
            appearance: Proxy::new(
                session_bus,
                APPEARANCE_SERVICE,
                APPEARANCE_PATH,
                APPEARANCE_INTERFACE,
            ),
            privacy: Proxy::new(system_bus, PRIVACY_SERVICE, PRIVACY_PATH, PRIVACY_INTERFACE),
            requested_wireless: Cell::new(None),
            wireless_requests: Cell::new(0),
            pending_joins: Default::default(),
            camera_enabled: Cell::new(true),
            microphone_enabled: Cell::new(true),
            device_users_source: Default::default(),
            changed: Default::default(),
            vpn_failed: Default::default(),
            change_timer: Timer::new(ev),
            subscriptions: Default::default(),
            matches: Default::default(),
            calls: Default::default(),
            next_call: Cell::new(1),
            privacy_state: Default::default(),
            endpoint: Default::default(),
            this: weak.clone(),
        });
        this.endpoint
            .replace(Some(LocalEndpoint::register(&this, ev)));
        this.change_timer.set_single_shot(true);
        let weak = Rc::downgrade(&this);
        this.change_timer.on_timeout(move |_| {
            if let Some(s) = weak.upgrade() {
                s.changed.emit(())
            }
        });
        let weak = Rc::downgrade(&this);
        let changed = clients.changed().connect(move |_| {
            if let Some(s) = weak.upgrade() {
                s.join_scanned();
                s.settle_wireless();
                s.schedule_changed();
            }
        });
        let weak = Rc::downgrade(&this);
        let vpn = clients.vpn_failed().connect(move |error| {
            if let Some(s) = weak.upgrade() {
                s.vpn_failed.emit(error);
            }
        });
        this.subscriptions.borrow_mut().extend([changed, vpn]);
        for (member, camera) in [
            ("cameraEnabledChanged", true),
            ("microphoneEnabledChanged", false),
        ] {
            let local = this.endpoint.borrow().as_ref().unwrap().proxy();
            if let Ok(slot) = async_io::block_on(this.privacy.on_signal(member, move |m| {
                if let Ok(enabled) = m.body().deserialize::<bool>() {
                    local.post(move |s| {
                        let field = if camera {
                            &s.camera_enabled
                        } else {
                            &s.microphone_enabled
                        };
                        if field.replace(enabled) != enabled {
                            s.schedule_changed();
                        }
                    });
                }
            })) {
                this.matches.borrow_mut().push(slot);
            }
        }
        let weak = Rc::downgrade(&this);
        this.privacy_state.replace(Some(run_on_file_thread(
            ev,
            move || {
                (
                    !privacy_state_dir.join("camera-off").exists(),
                    !privacy_state_dir.join("microphone-off").exists(),
                )
            },
            move |(camera, mic)| {
                if let Some(s) = weak.upgrade() {
                    s.camera_enabled.set(camera);
                    s.microphone_enabled.set(mic);
                    s.schedule_changed();
                }
            },
        )));
        this
    }
    pub fn set_device_users_source(&self, source: Option<Rc<dyn Fn() -> Vec<DeviceUser>>>) {
        self.device_users_source.replace(source);
        self.schedule_changed();
    }
    pub fn device_users_changed(&self) {
        self.schedule_changed();
    }
    fn schedule_changed(&self) {
        if !self.change_timer.is_active() {
            let _ = self.change_timer.start();
        }
    }
    fn settle_wireless(&self) {
        if self.wireless_requests.get() == 0
            && self.requested_wireless.get() == Some(self.clients.state().network.wireless_enabled)
        {
            self.requested_wireless.set(None);
        }
    }
    fn enable_wireless(&self, value: bool) {
        self.requested_wireless.set(Some(value));
        self.wireless_requests.set(self.wireless_requests.get() + 1);
        self.schedule_changed();
        let weak = self.this.clone();
        self.clients.enable_wireless(
            value,
            Box::new(move |success| {
                if let Some(s) = weak.upgrade() {
                    s.wireless_requests.set(s.wireless_requests.get() - 1);
                    if !success {
                        s.requested_wireless.set(None);
                    }
                    s.settle_wireless();
                    s.schedule_changed();
                }
            }),
        );
    }
    fn call_privacy(&self, method: &str, enabled: bool) {
        let id = self.next_call.get();
        self.next_call.set(id.wrapping_add(1));
        let local = self.endpoint.borrow().as_ref().unwrap().proxy();
        let call = self
            .privacy
            .call_async::<_, ()>(method, (enabled,), move |_| {
                local.post(move |s| {
                    s.calls.borrow_mut().remove(&id);
                });
            });
        if !call.is_null() {
            self.calls.borrow_mut().insert(id, call);
        }
    }
    fn open_settings_for_join(&self, path: String) {
        self.clients.action(ServiceAction::OpenSettings(vec![
            "--join-wifi".into(),
            path,
        ]));
    }
    fn when_scanned(&self, access_point: &str) {
        let scanned = self.clients.scanned_access_point(access_point);
        if !scanned.is_empty() {
            self.open_settings_for_join(scanned);
            return;
        }
        if !self.clients.remembers_access_point(access_point) {
            return;
        }
        if let Some((device, interface, properties)) =
            self.clients.access_point_identity(access_point)
        {
            self.clients
                .network_command(NetworkCommand::ScanInterface(interface));
            self.pending_joins.borrow_mut().push(PendingJoin {
                access_point: access_point.into(),
                device,
                properties,
            });
        }
    }
    fn join_scanned(&self) {
        // The callbacks that open Settings may emit more signals; release the
        // mutable pending-join borrow before invoking them.
        let pending = self.pending_joins.take();
        let mut keep = Vec::new();
        let mut ready = Vec::new();
        for join in pending {
            let scanned = self
                .clients
                .listed_access_point(&join.device, &join.properties);
            if scanned.is_empty() && self.clients.remembers_access_point(&join.access_point) {
                keep.push(join);
            } else if !scanned.is_empty() {
                ready.push(scanned);
            }
        }
        self.pending_joins.borrow_mut().extend(keep);
        for scanned in ready {
            self.open_settings_for_join(scanned);
        }
    }
}
impl ControlCenterServices for SessionServices {
    fn state(&self) -> ServiceState {
        let mut s = self.clients.state();
        s.network.wireless_enabled = self
            .requested_wireless
            .get()
            .unwrap_or(s.network.wireless_enabled);
        s.camera_enabled = self.camera_enabled.get();
        s.microphone_enabled = self.microphone_enabled.get();
        s.device_users = self
            .device_users_source
            .borrow()
            .clone()
            .map_or_else(Vec::new, |source| source());
        s
    }
    fn changed(&self) -> &Signal<()> {
        &self.changed
    }
    fn vpn_failed(&self) -> &Signal<(String, String)> {
        &self.vpn_failed
    }
    fn action(&self, action: ServiceAction) {
        match &action {
            ServiceAction::EnableWireless(value) => self.enable_wireless(*value),
            ServiceAction::SetDarkMode(value) => {
                let _ = async_io::block_on(self.appearance.send("setDarkMode", &(*value,)));
            }
            ServiceAction::SetCameraEnabled(value) => self.call_privacy("setCameraEnabled", *value),
            ServiceAction::SetMicrophoneEnabled(value) => {
                self.call_privacy("setMicrophoneEnabled", *value)
            }

            ServiceAction::SetBluetoothDeviceConnected { path, .. }
                if !self
                    .clients
                    .state()
                    .bluetooth_devices
                    .iter()
                    .any(|d| &d.path == path && !d.busy) => {}
            ServiceAction::SetVolume(_) | ServiceAction::SetMuted(_)
                if !self.clients.state().audio.has_sink => {}
            ServiceAction::SetDefaultOutput(id)
                if !self.clients.state().outputs.iter().any(|o| o.id == *id) => {}
            _ => self.clients.action(action),
        }
    }
    fn activate_network(&self, n: &WirelessNetwork) -> bool {
        if n.state == WirelessState::Activated {
            self.clients.network_command(NetworkCommand::Deactivate {
                connection: n.connection_path.clone(),
                device: n.device_path.clone(),
            });
            return false;
        }
        if !n.connection_path.is_empty() {
            self.clients.network_command(NetworkCommand::Activate {
                connection: n.connection_path.clone(),
                device: n.device_path.clone(),
                specific: n.specific_path.clone(),
            });
            return false;
        }
        if n.security == Security::Enterprise {
            self.when_scanned(&n.specific_path);
            return true;
        }
        self.clients
            .network_command(NetworkCommand::AddAndActivate {
                device: n.device_path.clone(),
                specific: n.specific_path.clone(),
            });
        n.security == Security::Password
    }
}
