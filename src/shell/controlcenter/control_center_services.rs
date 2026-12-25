// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::base::signal::Signal;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Ethernet {
    #[default]
    NoCarrier,
    Disconnected,
    Disconnecting,
    Connecting,
    Connected,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkDevices {
    pub wifi: bool,
    pub ethernet: Ethernet,
    pub ipv4: String,
    pub ipv6: String,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WirelessState {
    Activating,
    Activated,
    Deactivating,
    #[default]
    Deactivated,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Security {
    #[default]
    None,
    Unknown,
    Password,
    Enterprise,
    Other,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WirelessNetwork {
    pub key: String,
    pub name: String,
    pub icon: String,
    pub state: WirelessState,
    pub security: Security,
    pub connection_path: String,
    pub device_path: String,
    pub specific_path: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BluetoothDevice {
    pub path: String,
    pub name: String,
    pub icon: String,
    pub connected: bool,
    pub busy: bool,
    pub battery_percentage: i32,
}
impl Default for BluetoothDevice {
    fn default() -> Self {
        Self {
            path: String::new(),
            name: String::new(),
            icon: String::new(),
            connected: false,
            busy: false,
            battery_percentage: -1,
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioOutput {
    pub id: u32,
    pub name: String,
    pub is_default: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaState {
    pub has_player: bool,
    pub playing: bool,
    pub title: String,
    pub identity: String,
    pub artist: String,
    pub art_url: String,
    pub can_control: bool,
    pub can_go_previous: bool,
    pub can_go_next: bool,
    pub can_play: bool,
    pub can_pause: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceUser {
    pub name: String,
    pub icon: String,
    pub camera: bool,
    pub microphone: bool,
    pub system_audio: bool,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Audio {
    pub has_sink: bool,
    pub volume: f64,
    pub muted: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Network {
    pub wireless_hw_enabled: bool,
    pub wireless_enabled: bool,
    pub hotspot_active: bool,
    pub wireless_name: String,
    pub wireless_icon: String,
    pub wired: bool,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Bluetooth {
    pub available: bool,
    pub enabled: bool,
}
/// A coherent read of the source's individual client getters. The existing
/// framework/status owners supply this data, not a second network/audio stack.
#[derive(Clone, Debug, PartialEq)]
pub struct ServiceState {
    pub network_devices: NetworkDevices,
    pub network: Network,
    pub hotspot_name: String,
    pub networks: Vec<WirelessNetwork>,
    pub bluetooth: Bluetooth,
    pub bluetooth_devices: Vec<BluetoothDevice>,
    pub do_not_disturb: bool,
    pub camera_enabled: bool,
    pub microphone_enabled: bool,
    pub device_users: Vec<DeviceUser>,
    pub media: MediaState,
    pub brightness_enabled: bool,
    pub brightness: i32,
    pub audio: Audio,
    pub outputs: Vec<AudioOutput>,
    pub charge_percent: i32,
    pub on_battery: bool,
    pub battery_status: String,
    pub power_profiles: Vec<String>,
    pub power_profile: String,
}
impl Default for ServiceState {
    fn default() -> Self {
        Self {
            network_devices: Default::default(),
            network: Default::default(),
            hotspot_name: String::new(),
            networks: vec![],
            bluetooth: Default::default(),
            bluetooth_devices: vec![],
            do_not_disturb: false,
            camera_enabled: true,
            microphone_enabled: true,
            device_users: vec![],
            media: Default::default(),
            brightness_enabled: false,
            brightness: 0,
            audio: Default::default(),
            outputs: vec![],
            charge_percent: 0,
            on_battery: false,
            battery_status: String::new(),
            power_profiles: vec![],
            power_profile: String::new(),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaAction {
    Previous,
    Play,
    Pause,
    Next,
}
#[derive(Clone, Debug, PartialEq)]
pub enum ServiceAction {
    EnableWireless(bool),
    RequestScan,
    StopHotspot,
    SetBluetoothEnabled(bool),
    SetBluetoothDeviceConnected { path: String, connected: bool },
    SetDarkMode(bool),
    SetDoNotDisturb(bool),
    SetCameraEnabled(bool),
    SetMicrophoneEnabled(bool),
    Media(MediaAction),
    SetBrightness(i32),
    SetVolume(f64),
    SetMuted(bool),
    SetDefaultOutput(u32),
    SetPowerProfile(String),
    OpenSettings(Vec<String>),
}
pub trait ControlCenterServices {
    fn state(&self) -> ServiceState;
    fn changed(&self) -> &Signal<()>;
    fn vpn_failed(&self) -> &Signal<(String, String)>;
    fn action(&self, action: ServiceAction);
    /// True when the panel must close for an external credentials/settings window.
    fn activate_network(&self, network: &WirelessNetwork) -> bool;
}
pub fn volume_icon_name(has_sink: bool, volume: f64) -> &'static str {
    let level = if has_sink { volume * 100. } else { -1. };
    if level <= 0. {
        "audio-volume-muted-symbolic"
    } else if level <= 25. {
        "audio-volume-low-symbolic"
    } else if level <= 75. {
        "audio-volume-medium-symbolic"
    } else {
        "audio-volume-high-symbolic"
    }
}
