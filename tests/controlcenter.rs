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
#[test]
fn source_grouped_and_module_layouts_and_pager_morph() {
    use lawn_compositor::core::look::DetailsStyle;
    use lawn_compositor::shell::controlcenter::control_center_layout::*;
    use lawn_toolkit::base::geometry::{RectF, SizeF};
    let f = Fixture::new();
    f.clients.modify(|s| {
        s.network_devices.wifi = true;
        s.network.wireless_hw_enabled = true;
        s.bluetooth.available = true;
        s.brightness_enabled = true;
        s.audio.has_sink = true;
    });
    let c = ControlCenter::new(
        f.main.event_loop(),
        f.services.clone(),
        ShellStyle::default(),
        false,
    );
    c.open(Panel::ControlCenter);
    let v = c.view().unwrap();
    let m = Measurements {
        privacy_width: 80.,
        privacy_height: 28.,
        brightness_height: 64.,
        sound_height: 64.,
    };
    assert_eq!(v.connection_target(), 66.);
    let grouped = v.layout(m, v.connection_target(), 1.);
    let bounds = |model: &CenterLayout, module| {
        model
            .placements
            .iter()
            .find(|p| p.module == module)
            .unwrap()
            .bounds
    };
    assert_eq!(grouped.size, SizeF::new(330., 422.));
    assert_eq!(
        bounds(&grouped, Module::Card(Tile::Wireless)),
        RectF::new(10., 10., 150., 56.)
    );
    assert_eq!(
        bounds(&grouped, Module::Card(Tile::Bluetooth)),
        RectF::new(10., 76., 150., 56.)
    );
    assert_eq!(
        bounds(&grouped, Module::Media),
        RectF::new(170., 10., 150., 122.)
    );
    let shrinking = v.layout(m, 33., 1.);
    assert!(
        shrinking
            .placements
            .iter()
            .find(|p| p.module == Module::Card(Tile::Wireless))
            .unwrap()
            .clipped
    );
    let mut style = ShellStyle::default();
    style.control_center.modules = ModulesStyle::Separate;
    c.set_style(style);
    c.open(Panel::ControlCenter);
    let v = c.view().unwrap();
    let separate = v.layout(m, 0., 1.25);
    assert_eq!(separate.size, SizeF::new(292., 368.));
    assert_eq!(
        bounds(&separate, Module::Media),
        RectF::new(152., 0., 140., 140.)
    );
    assert_eq!(
        bounds(&separate, Module::Card(Tile::Microphone)),
        RectF::new(228., 304., 64., 64.)
    );
    let slide = page_presentation(
        DetailsStyle::Slide,
        330.,
        422.,
        Some(201.5),
        None,
        12.,
        16.,
        0.5,
        1.25,
    );
    assert_eq!(slide.window_height, 312.);
    assert_eq!(slide.main_opacity, 0.5);
    assert_eq!(slide.detail_opacity, 0.5);
    assert_eq!(slide.main_offset, -44.8);
    assert_eq!(slide.detail_offset, 44.8);
    assert!(slide.sheet.is_none());
    let grow = page_presentation(
        DetailsStyle::FromModule,
        292.,
        368.,
        Some(200.),
        Some(RectF::new(0., 0., 140., 64.)),
        32.,
        16.,
        0.5,
        1.,
    );
    assert_eq!(grow.window_height, 368.);
    assert!(grow.holds_room);
    assert_eq!(grow.sheet, Some(RectF::new(0., 0., 216., 132.)));
    assert_eq!(grow.sheet_radius, 24.);
    let settled = page_presentation(
        DetailsStyle::FromModule,
        292.,
        368.,
        Some(200.),
        None,
        16.,
        16.,
        1.,
        1.,
    );
    assert_eq!(settled.window_height, 200.);
    assert!(!settled.holds_room);
    assert_eq!(settled.detail_opacity, 1.);
}
#[test]
fn source_status_metrics_and_shrink_keep_old_reach_until_settled() {
    use lawn_compositor::shell::controlcenter::status_panel::*;
    use lawn_toolkit::base::geometry::RectF;
    assert_eq!(row_height(20., None), 36.);
    assert_eq!(row_height(20., Some(19.)), 50.);
    assert_eq!(list_height(&[36., 50.]), 88.);
    let mut m = PanelMetrics {
        width: 0.,
        maximum_height: 240.,
        title_cap_height: 12.,
        link_cap_height: 10.,
        body_visible: true,
        body_height: 99.,
        body_ink_inset: 4.,
        scale: 1.,
    };
    assert_eq!(m.header_height(), 24.);
    assert_eq!(m.footer_height(), 43.);
    assert_eq!(m.content_height(), 192.);
    assert_eq!(m.body_maximum_height(), 147.);
    assert_eq!(m.clip(192.), RectF::new(0., 12., 320., 131.));
    assert_eq!(m.list_body_height(true, &[100., 100.]), 147.);
    m.body_visible = false;
    assert_eq!(m.content_height(), 81.);
    let mut h = PanelHeight::default();
    h.set_target(192., false);
    h.shown = true;
    h.set_target(81., true);
    assert_eq!(h.reach, 192.);
    h.sample(0.5);
    assert!(h.shown_bottom > 81. && h.shown_bottom < 136.5);
    assert_eq!(h.reach, 192.);
    h.sample(1.);
    assert_eq!(h.shown_bottom, 81.);
    assert_eq!(h.reach, 81.);
}
#[test]
fn source_notification_settings_key_roundtrip_does_not_overwrite_other_settings() {
    use lawn_toolkit::base::settings::Settings;
    let f = Fixture::new();
    let path = f.dir.join("mock-settings");
    let mut settings = Settings::new(&path);
    assert!(!read_do_not_disturb(&settings));
    settings.set_value("Notifications/Applications/mock/Name", "mock");
    write_do_not_disturb(&mut settings, true);
    settings.sync().unwrap();
    let settings = Settings::new(&path);
    assert!(read_do_not_disturb(&settings));
    assert_eq!(
        settings.string_value("Notifications/Applications/mock/Name", ""),
        "mock"
    );
    let text = std::fs::read_to_string(path).unwrap();
    assert!(text.contains("DoNotDisturb=true"));
}
#[test]
fn source_bluetooth_optimistic_request_expires_when_owner_never_responds() {
    let f = Fixture::new();
    f.clients.modify(|s| s.bluetooth.available = true);
    let c = ControlCenter::new(
        f.main.event_loop(),
        f.services.clone(),
        ShellStyle::default(),
        false,
    );
    c.open(Panel::Bluetooth);
    let panel = c.status(Panel::Bluetooth).unwrap();
    panel.toggle(true);
    assert_eq!(panel.state().switch, Some((true, true)));
    let start = Instant::now();
    f.until(|| panel.state().switch == Some((true, false)));
    assert!(start.elapsed() >= Duration::from_millis(4900));
}
#[test]
fn source_module_and_held_knob_use_existing_backdrop_capture_parameters() {
    use lawn_compositor::shell::controlcenter::{
        control_center_layout::*,
        level_slider::{knob_glass, knob_glass_params},
        panel_style as style,
    };
    use lawn_compositor::shell::glass_presence::GlassPresence;
    use lawn_toolkit::base::geometry::{RectF, SizeF};
    let fitted = style::fitted_glass(style::panel_glass(false), 20.);
    assert_eq!(fitted.bevel, 10.);
    assert!((fitted.depth - 11.4296875).abs() < 0.001);
    assert_eq!(fitted.displacement, 18.);
    let params = knob_glass_params(33.);
    assert!(params.enabled && params.ignores_opaque_backdrop);
    assert_eq!(params.blur_sigma, 0.);
    assert_eq!(params.tint_alpha, 0.);
    assert_eq!(params.sample_reach, 25.);
    assert!(knob_glass(RectF::new(10., 15., 20., 20.), false, 0., 1., true).is_none());
    let item = knob_glass(RectF::new(10., 15., 20., 20.), true, 0.5, 0.6, true).unwrap();
    assert_eq!(item.rect, RectF::new(7., 12., 26., 26.));
    assert_eq!(item.radius, 13.);
    assert!(item.circular);
    assert!((item.opacity - 0.3).abs() < 1e-6);
    let layout = CenterLayout {
        size: SizeF::new(292., 216.),
        placements: vec![
            Placement {
                module: Module::Card(Tile::Wireless),
                bounds: RectF::new(0., 0., 140., 64.),
                clipped: false,
            },
            Placement {
                module: Module::Media,
                bounds: RectF::new(152., 0., 140., 140.),
                clipped: false,
            },
        ],
    };
    let glass = style::append_glass(&layout, false, 1., GlassPresence::default(), None);
    assert_eq!(glass.len(), 2);
    assert!(glass[0].circular);
    assert_eq!(glass[0].radius, 32.);
    assert!(!glass[1].circular);
    let glass = style::append_glass(
        &layout,
        false,
        0.4,
        GlassPresence::default(),
        Some(Module::Media),
    );
    assert_eq!(glass.len(), 1);
    assert!((glass[0].opacity - 0.4).abs() < 1e-6);
}
#[test]
fn source_device_users_use_injected_privacy_owner_and_notify() {
    let f = Fixture::new();
    let user = DeviceUser {
        name: "mock session".into(),
        camera: true,
        ..Default::default()
    };
    f.clients.modify(|s| s.device_users = vec![user.clone()]);
    assert!(f.services.state().device_users.is_empty());
    let users = Rc::new(RefCell::new(vec![user.clone()]));
    let source = users.clone();
    f.services
        .set_device_users_source(Some(Rc::new(move || source.borrow().clone())));
    assert_eq!(f.services.state().device_users, [user]);
    let center = ControlCenter::new(
        f.main.event_loop(),
        f.services.clone(),
        ShellStyle::default(),
        false,
    );
    center.open(Panel::ControlCenter);
    assert!(center.view().unwrap().state().users_visible);
    users.borrow_mut().clear();
    f.services.device_users_changed();
    f.until(|| !center.view().unwrap().state().users_visible);
}
