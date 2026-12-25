// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::{
        look::{ModulesStyle, ShellStyle},
        main_loop::MainLoop,
    },
    shell::controlcenter::{
        control_center::{ControlCenter, Panel, center_frame, status_panel_geometry, whole_at},
        control_center_services::*,
        control_center_view::Tile,
        level_slider::LevelSlider,
        power_dialog::{Action, PowerDialog},
        session_services::*,
        status_panels::{Detail, StatusPanel},
        tiles::*,
    },
};
use lawn_toolkit::base::{
    dbus::Connection,
    dbus_types::VariantMap,
    geometry::{Rect, Size},
    signal::Signal,
    uuid::Uuid,
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use zbus::{
    Guid,
    connection::{Builder, socket::Channel},
};
#[derive(Default)]
struct Clients {
    state: RefCell<ServiceState>,
    changed: Signal<()>,
    vpn: Signal<(String, String)>,
    actions: RefCell<Vec<ServiceAction>>,
    net: RefCell<Vec<NetworkCommand>>,
    wireless_replies: RefCell<Vec<Box<dyn FnOnce(bool)>>>,
    scanned: RefCell<String>,
    remembered: Cell<bool>,
    listed: RefCell<String>,
}
impl Clients {
    fn modify(&self, f: impl FnOnce(&mut ServiceState)) {
        f(&mut self.state.borrow_mut());
        self.changed.emit(());
    }
    fn complete(&self, ok: bool) {
        let cb = self.wireless_replies.borrow_mut().remove(0);
        cb(ok);
    }
}
impl SessionClients for Clients {
    fn state(&self) -> ServiceState {
        self.state.borrow().clone()
    }
    fn changed(&self) -> &Signal<()> {
        &self.changed
    }
    fn vpn_failed(&self) -> &Signal<(String, String)> {
        &self.vpn
    }
    fn action(&self, a: ServiceAction) {
        self.actions.borrow_mut().push(a);
    }
    fn enable_wireless(&self, enabled: bool, done: Box<dyn FnOnce(bool)>) {
        self.action(ServiceAction::EnableWireless(enabled));
        self.wireless_replies.borrow_mut().push(done);
    }
    fn network_command(&self, c: NetworkCommand) {
        self.net.borrow_mut().push(c);
    }
    fn scanned_access_point(&self, _: &str) -> String {
        self.scanned.borrow().clone()
    }
    fn remembers_access_point(&self, _: &str) -> bool {
        self.remembered.get()
    }
    fn access_point_identity(&self, _: &str) -> Option<(String, String, VariantMap)> {
        Some(("/device/1".into(), "mock-wlan".into(), Default::default()))
    }
    fn listed_access_point(&self, _: &str, _: &VariantMap) -> String {
        self.listed.borrow().clone()
    }
}
#[derive(Clone, Default)]
struct WireCalls(Arc<Mutex<Vec<(String, bool)>>>);
struct Appearance(WireCalls);
#[zbus::interface(name = "org.cutefish.Services.Appearance")]
impl Appearance {
    #[zbus(name = "setDarkMode")]
    fn set_dark_mode(&self, value: bool) {
        self.0.0.lock().unwrap().push(("setDarkMode".into(), value));
    }
}
struct Privacy(WireCalls);
#[zbus::interface(name = "org.cutefish.Privacy")]
impl Privacy {
    #[zbus(name = "setCameraEnabled")]
    fn set_camera_enabled(&self, value: bool) {
        self.0
            .0
            .lock()
            .unwrap()
            .push(("setCameraEnabled".into(), value));
    }
    #[zbus(name = "setMicrophoneEnabled")]
    fn set_microphone_enabled(&self, value: bool) {
        self.0
            .0
            .lock()
            .unwrap()
            .push(("setMicrophoneEnabled".into(), value));
    }
}
struct Authority;
#[zbus::interface(name = "org.freedesktop.DBus")]
impl Authority {
    fn get_name_owner(&self, _name: &str) -> String {
        "org.freedesktop.DBus".into()
    }
}
struct Ready;
#[zbus::interface(name = "org.lawn.ControlCenterReady")]
impl Ready {
    fn ping(&self) {}
}
struct Fixture {
    main: MainLoop,
    clients: Rc<Clients>,
    services: Rc<SessionServices>,
    peer: Connection,
    calls: WireCalls,
    dir: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let calls = WireCalls::default();
        let (host, peer) = async_io::block_on(async {
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            let peer = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name("org.freedesktop.DBus")
                .unwrap()
                .name(APPEARANCE_SERVICE)
                .unwrap()
                .name(PRIVACY_SERVICE)
                .unwrap()
                .serve_at(APPEARANCE_PATH, Appearance(calls.clone()))
                .unwrap()
                .serve_at(PRIVACY_PATH, Privacy(calls.clone()))
                .unwrap()
                .serve_at("/org/freedesktop/DBus", Authority)
                .unwrap()
                .build()
                .await
                .unwrap();
            let host = Builder::authenticated_socket(b, guid)
                .unwrap()
                .p2p()
                .unique_name(":1.10")
                .unwrap()
                .serve_at("/org/lawn/ControlCenterReady", Ready)
                .unwrap()
                .build()
                .await
                .unwrap();
            (Connection::from_native(host), Connection::from_native(peer))
        });
        let dir = std::env::temp_dir().join(format!("lawn-controlcenter-{}", Uuid::generate()));
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("camera-off"), "").unwrap();
        let clients = Rc::new(Clients::default());
        let services = SessionServices::new(
            main.event_loop(),
            clients.clone(),
            Some(host.clone()),
            Some(host),
            dir.clone(),
        );
        let this = Self {
            main,
            clients,
            services,
            peer,
            calls,
            dir,
        };
        this.until(|| !this.services.state().camera_enabled);
        this
    }
    #[track_caller]
    fn until(&self, mut condition: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(7);
        while !condition() {
            self.main.event_loop().dispatch().unwrap();
            thread::sleep(Duration::from_millis(1));
            assert!(Instant::now() < until, "event deadline");
        }
    }
    fn pump(&self) {
        for _ in 0..5 {
            self.main.event_loop().dispatch().unwrap();
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn privacy_changed(&self, member: &str, value: bool) {
        async_io::block_on(self.peer.emit_signal(
            PRIVACY_PATH,
            PRIVACY_INTERFACE,
            member,
            &(value,),
        ))
        .unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
fn wifi(security: Security, state: WirelessState, connection: &str) -> WirelessNetwork {
    WirelessNetwork {
        name: "mock net".into(),
        icon: "wireless".into(),
        key: "mock".into(),
        security,
        state,
        specific_path: "/access/1".into(),
        device_path: "/device/1".into(),
        connection_path: connection.into(),
    }
}
#[test]
fn source_network_highest_carrier_state_and_first_addresses() {
    let devices = [
        NetworkDevice {
            is_wifi: true,
            ..Default::default()
        },
        NetworkDevice {
            is_ethernet: true,
            state: 100,
            carrier: false,
            ipv4: vec!["wrong".into()],
            ..Default::default()
        },
        NetworkDevice {
            is_ethernet: true,
            state: 40,
            carrier: true,
            ipv4: vec!["connecting".into()],
            ..Default::default()
        },
        NetworkDevice {
            is_ethernet: true,
            state: 110,
            carrier: true,
            ipv4: vec!["disconnecting".into()],
            ..Default::default()
        },
        NetworkDevice {
            is_ethernet: true,
            state: 100,
            carrier: true,
            ipv4: vec!["192.0.2.1".into(), "192.0.2.2".into()],
            ipv6: vec!["2001:db8::1".into()],
            ..Default::default()
        },
        NetworkDevice {
            is_ethernet: true,
            state: 100,
            carrier: true,
            ipv4: vec!["192.0.2.3".into()],
            ..Default::default()
        },
    ];
    assert_eq!(network_devices(false, &devices), NetworkDevices::default());
    assert_eq!(
        network_devices(true, &devices),
        NetworkDevices {
            wifi: true,
            ethernet: Ethernet::Connected,
            ipv4: "192.0.2.1".into(),
            ipv6: "2001:db8::1".into()
        }
    );
    assert_eq!(
        network_devices(true, &devices[..4]).ethernet,
        Ethernet::Connecting
    );
}
#[test]
fn source_privacy_wire_methods_signals_and_state_files() {
    let f = Fixture::new();
    assert!(!f.services.state().camera_enabled);
    assert!(f.services.state().microphone_enabled);
    f.services.action(ServiceAction::SetDarkMode(true));
    f.services.action(ServiceAction::SetCameraEnabled(true));
    f.services
        .action(ServiceAction::SetMicrophoneEnabled(false));
    f.until(|| f.calls.0.lock().unwrap().len() == 3);
    let mut actual = f.calls.0.lock().unwrap().clone();
    actual.sort();
    assert_eq!(
        actual,
        [
            ("setCameraEnabled".into(), true),
            ("setDarkMode".into(), true),
            ("setMicrophoneEnabled".into(), false)
        ]
    );
    // Method sends are not optimistic privacy edits; subscription owns the report.
    assert!(!f.services.state().camera_enabled);
    assert!(f.services.state().microphone_enabled);
    f.privacy_changed("cameraEnabledChanged", true);
    f.privacy_changed("microphoneEnabledChanged", false);
    f.until(|| {
        let s = f.services.state();
        s.camera_enabled && !s.microphone_enabled
    });
}
#[test]
fn source_wireless_requested_state_settles_after_reports_and_error() {
    let f = Fixture::new();
    let signals = Rc::new(Cell::new(0));
    let ss = signals.clone();
    let _sub = f.services.changed().connect(move |_| ss.set(ss.get() + 1));
    f.services.action(ServiceAction::EnableWireless(true));
    f.services.action(ServiceAction::EnableWireless(false));
    assert!(!f.services.state().network.wireless_enabled);
    assert_eq!(signals.get(), 0);
    f.until(|| signals.get() > 0);
    assert_eq!(signals.get(), 1);
    f.clients.modify(|s| s.network.wireless_enabled = true);
    f.clients.complete(true);
    assert!(!f.services.state().network.wireless_enabled);
    f.clients.complete(false);
    assert!(f.services.state().network.wireless_enabled);
    f.services.action(ServiceAction::EnableWireless(false));
    f.clients.complete(true);
    assert!(!f.services.state().network.wireless_enabled);
    f.clients.modify(|s| s.network.wireless_enabled = false);
    f.clients.modify(|s| s.network.wireless_enabled = true);
    assert!(f.services.state().network.wireless_enabled);
}
#[test]
fn source_activation_and_enterprise_scan_handoff() {
    let f = Fixture::new();
    assert!(!f.services.activate_network(&wifi(
        Security::Password,
        WirelessState::Activated,
        "/conn/1"
    )));
    assert!(!f.services.activate_network(&wifi(
        Security::Enterprise,
        WirelessState::Deactivated,
        "/conn/1"
    )));
    assert!(
        f.services
            .activate_network(&wifi(Security::Password, WirelessState::Deactivated, ""))
    );
    assert!(
        !f.services
            .activate_network(&wifi(Security::None, WirelessState::Deactivated, ""))
    );
    assert!(matches!(
        f.clients.net.borrow().as_slice(),
        [
            NetworkCommand::Deactivate { .. },
            NetworkCommand::Activate { .. },
            NetworkCommand::AddAndActivate { .. },
            NetworkCommand::AddAndActivate { .. }
        ]
    ));
    f.clients.scanned.replace("/ap/current".into());
    assert!(f.services.activate_network(&wifi(
        Security::Enterprise,
        WirelessState::Deactivated,
        ""
    )));
    assert_eq!(
        f.clients.actions.take(),
        [ServiceAction::OpenSettings(vec![
            "--join-wifi".into(),
            "/ap/current".into()
        ])]
    );
    f.clients.scanned.take();
    f.clients.remembered.set(true);
    assert!(f.services.activate_network(&wifi(
        Security::Enterprise,
        WirelessState::Deactivated,
        ""
    )));
    assert_eq!(
        f.clients.net.borrow().last(),
        Some(&NetworkCommand::ScanInterface("mock-wlan".into()))
    );
    f.clients.changed.emit(());
    assert!(f.clients.actions.borrow().is_empty());
    f.clients.listed.replace("/ap/rescanned".into());
    f.clients.changed.emit(());
    assert_eq!(
        f.clients.actions.take(),
        [ServiceAction::OpenSettings(vec![
            "--join-wifi".into(),
            "/ap/rescanned".into()
        ])]
    );
    f.clients.listed.take();
    assert!(f.services.activate_network(&wifi(
        Security::Enterprise,
        WirelessState::Deactivated,
        ""
    )));
    f.clients.remembered.set(false);
    f.clients.changed.emit(());
    f.clients.listed.replace("/ap/removed".into());
    f.clients.changed.emit(());
    assert!(f.clients.actions.borrow().is_empty());
}
#[test]
fn source_panel_rows_close_settings_and_bluetooth_optimism() {
    let f = Fixture::new();
    f.clients.modify(|s| {
        s.network.wireless_hw_enabled = true;
        s.network.wireless_enabled = true;
        s.network.hotspot_active = true;
        s.hotspot_name = "mock hotspot".into();
        s.networks = vec![
            wifi(Security::Unknown, WirelessState::Activating, ""),
            wifi(Security::Password, WirelessState::Deactivated, ""),
            wifi(Security::Password, WirelessState::Activated, "/conn/1"),
        ];
        s.bluetooth.available = true;
        s.bluetooth_devices = vec![
            BluetoothDevice {
                name: "mock headset".into(),
                path: "/device/headset".into(),
                battery_percentage: 83,
                ..Default::default()
            },
            BluetoothDevice {
                busy: true,
                path: "/device/busy".into(),
                ..Default::default()
            },
        ];
    });
    let center = ControlCenter::new(
        f.main.event_loop(),
        f.services.clone(),
        ShellStyle::default(),
        false,
    );
    center.open(Panel::Network);
    let panel = center.status(Panel::Network).unwrap();
    assert!(panel.scans_active());
    assert_eq!(f.clients.actions.take(), [ServiceAction::RequestScan]);
    let rows = panel.state().rows;
    assert!(rows[0].active);
    assert!(rows[1].busy && !rows[1].locked && !rows[1].enabled);
    assert!(rows[2].locked && rows[2].enabled);
    assert!(rows[3].bold);
    panel.click(1);
    assert!(f.clients.net.borrow().is_empty());
    panel.click(0);
    assert_eq!(f.clients.actions.take(), [ServiceAction::StopHotspot]);
    panel.click(2);
    assert!(!center.is_open(Panel::Network));
    assert!(!panel.scans_active());
    center.open(Panel::Bluetooth);
    let bt = center.status(Panel::Bluetooth).unwrap();
    assert!(!bt.state().body_visible);
    bt.toggle(true);
    assert!(bt.state().body_visible);
    assert_eq!(bt.state().rows[0].trailing, "83%");
    bt.click(1);
    bt.click(0);
    assert!(
        f.clients
            .actions
            .borrow()
            .contains(&ServiceAction::SetBluetoothDeviceConnected {
                path: "/device/headset".into(),
                connected: true
            })
    );
    assert!(
        !f.clients
            .actions
            .borrow()
            .contains(&ServiceAction::SetBluetoothDeviceConnected {
                path: "/device/busy".into(),
                connected: true
            })
    );
    f.clients.modify(|s| s.bluetooth.enabled = true);
    f.pump();
    f.clients.modify(|s| s.bluetooth.enabled = false);
    f.pump();
    assert!(!bt.state().body_visible);
    bt.open_settings();
    assert!(!center.is_open(Panel::Bluetooth));
    assert_eq!(
        f.clients.actions.borrow().last(),
        Some(&ServiceAction::OpenSettings(vec![
            "-m".into(),
            "bluetooth".into()
        ]))
    );
}
#[test]
fn source_cards_details_and_style_change_only_when_necessary() {
    let f = Fixture::new();
    f.clients.modify(|s| {
        s.network_devices.wifi = true;
        s.network_devices.ethernet = Ethernet::Connected;
        s.network.wireless_enabled = true;
        s.network.wireless_hw_enabled = true;
        s.network.wireless_name = "mock wifi".into();
        s.bluetooth.available = true;
        s.audio.has_sink = true;
        s.audio.volume = 0.75;
        s.brightness_enabled = true;
        s.brightness = 47;
        s.media.has_player = true;
        s.media.can_control = true;
        s.media.can_play = true;
    });
    let c = ControlCenter::new(
        f.main.event_loop(),
        f.services.clone(),
        ShellStyle::default(),
        false,
    );
    c.open(Panel::ControlCenter);
    let v = c.view().unwrap();
    let view = v.state();
    assert!(
        !view
            .cards
            .iter()
            .find(|t| t.tile == Tile::Ethernet)
            .unwrap()
            .visible
    );
    assert_eq!(view.cards[0].status, "mock wifi");
    assert_eq!(view.volume_icon, "audio-volume-medium-symbolic");
    assert_eq!(v.brightness.value(), 47.);
    v.open_detail(Detail::Network);
    assert!(c.status(Panel::ControlCenter).unwrap().scans_active());
    c.escape(Panel::ControlCenter);
    assert!(c.is_open(Panel::ControlCenter));
    assert!(c.status(Panel::ControlCenter).is_none());
    v.media(MediaAction::Play);
    v.media(MediaAction::Next);
    assert!(
        f.clients
            .actions
            .borrow()
            .contains(&ServiceAction::Media(MediaAction::Play))
    );
    assert!(
        !f.clients
            .actions
            .borrow()
            .contains(&ServiceAction::Media(MediaAction::Next))
    );
    c.set_style(ShellStyle::default());
    assert!(c.is_open(Panel::ControlCenter));
    let mut s = ShellStyle::default();
    s.control_center.modules = ModulesStyle::Separate;
    c.set_style(s);
    assert!(!c.is_open(Panel::ControlCenter));
    c.open(Panel::ControlCenter);
    assert!(c.view().unwrap().separate());
}
#[test]
fn source_volume_battery_actions_and_titles() {
    let f = Fixture::new();
    let volume = StatusPanel::new(f.main.event_loop(), Detail::Volume, f.services.clone());
    assert_eq!(volume.state().labels, ["No output device"]);
    volume.move_volume(0.5);
    assert!(f.clients.actions.borrow().is_empty());
    f.clients.modify(|s| {
        s.audio.has_sink = true;
        s.audio.volume = 0.4;
        s.outputs = vec![
            AudioOutput {
                id: 7,
                name: "mock sink".into(),
                is_default: true,
            },
            AudioOutput {
                id: 8,
                name: "mock alternate".into(),
                is_default: false,
            },
        ];
        s.charge_percent = 65;
        s.on_battery = true;
        s.battery_status = "mock charging".into();
        s.power_profile = "balanced".into();
        s.power_profiles = vec!["balanced".into(), "power-saver".into()];
    });
    volume.refresh();
    volume.click(0);
    assert!(f.clients.actions.borrow().is_empty());
    volume.click(1);
    volume.move_volume(0.);
    assert_eq!(
        f.clients.actions.take(),
        [
            ServiceAction::SetDefaultOutput(8),
            ServiceAction::SetVolume(0.),
            ServiceAction::SetMuted(true)
        ]
    );
    let battery = StatusPanel::new(f.main.event_loop(), Detail::Battery, f.services.clone());
    let b = battery.state();
    assert_eq!(b.title_detail, "65%");
    assert_eq!(b.labels, ["Power Source: Battery", "mock charging"]);
    assert_eq!(b.rows.len(), 2);
    assert!(b.rows[1].active);
    battery.click(0);
    assert_eq!(
        f.clients.actions.take(),
        [ServiceAction::SetPowerProfile("power-saver".into())]
    );
}
#[test]
fn source_slider_drag_settle_and_hardware_report() {
    let f = Fixture::new();
    let s = LevelSlider::new(f.main.event_loop());
    s.set_range(0., 1., 0.01);
    s.set_value(0.25);
    let moved = Rc::new(RefCell::new(vec![]));
    let m = moved.clone();
    let _sub = s.moved.connect(move |v| m.borrow_mut().push(v));
    s.press(50., 100., 20.);
    assert_eq!(s.visual_value(), 0.5);
    s.set_value(0.3);
    assert_eq!(s.visual_value(), 0.5);
    s.drag(90., 100., 20.);
    s.release();
    assert_eq!(s.visual_value(), 1.);
    f.until(|| s.visual_value() == 0.3);
    s.set_line(true);
    s.press(10., 100., 20.);
    s.release();
    assert_eq!(s.visual_value(), 0.1);
    s.set_value(0.4);
    s.wheel(0., 0., 0., -120.);
    assert!((s.visual_value() - 0.15).abs() < 1e-10);
    assert!(s.animated());
    f.until(|| s.visual_value() == 0.4);
    assert!(!s.animated());
    assert_eq!(moved.borrow().len(), 4);
}
#[test]
fn source_privacy_usage_and_media_caps_and_power_dialog_and_geometry() {
    let users = vec![
        DeviceUser {
            name: "mock mic".into(),
            microphone: true,
            ..Default::default()
        },
        DeviceUser {
            name: "mock camera".into(),
            camera: true,
            microphone: true,
            system_audio: true,
            ..Default::default()
        },
    ];
    let tile = DeviceUsersTile::from_users(&users);
    assert_eq!(tile.badge, Some(UsageBadge::Camera));
    assert_eq!(tile.names, "mock mic, mock camera");
    assert!(
        tile.rows[1]
            .text
            .contains("camera and microphone and recording system audio")
    );
    let state = MediaState {
        has_player: true,
        playing: true,
        identity: "mock player".into(),
        can_control: true,
        can_play: true,
        can_pause: false,
        ..Default::default()
    };
    let tile = MediaTile::from_state(&state);
    assert_eq!(tile.title, "mock player");
    assert!(!tile.play_pause);
    assert_eq!(
        MediaTile::from_state(&MediaState::default()).title,
        "Not Playing"
    );
    let d = PowerDialog::default();
    let accepted = Rc::new(Cell::new(None));
    let a = accepted.clone();
    let _sub = d.accepted.connect(move |action| a.set(Some(action)));
    d.open(Action::Reboot);
    d.finish(false);
    assert_eq!(accepted.get(), None);
    d.open(Action::Logout);
    d.finish(true);
    assert_eq!(accepted.get(), Some(Action::Logout));
    assert_eq!(Action::Shutdown.title(), "Shut down now?");
    let screen = Rect::new(-1600, 500, 1600, 900);
    let bar = Rect::new(-1600, 500, 1600, 32);
    let anchor = Rect::new(1510, 0, 80, 32);
    assert_eq!(
        center_frame(bar, anchor, screen, Size::new(340, 425), 16),
        Rect::new(-356, 548, 340, 425)
    );
    assert_eq!(
        status_panel_geometry(bar, anchor, Rect::new(-1600, 532, 1600, 868), 320, 6),
        Rect::new(-326, 538, 320, 856)
    );
    assert_eq!(whole_at(1.25, 33.9), 32.);
}
