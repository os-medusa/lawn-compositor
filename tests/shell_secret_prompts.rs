// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source tests/shell/secret_prompts_test.cpp. Only fixtures, no real
// credentials, active network, Bluetooth device or user session bus.
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::scene::Scene,
    shell::secrets::{
        bluetooth_pairing_dialog::{PairingBackend, PairingState},
        network_dialogs::{acceptable, intermediate},
        network_secret_agent::*,
        secret_dialog::{Frame, Measurements, RowId},
        secret_prompts::{DialogKind, SecretPrompts},
    },
    wm::{types::WindowRole, window_manager::WindowManager},
};
use lawn_toolkit::base::dbus::Connection;
use lawn_toolkit::{
    base::{geometry::Rect, signal::Signal},
    ui::{
        event::{SENSITIVE_DATA_HINT, TextPurpose},
        geometry::{RectF, SizeF},
        keys,
        text_field::EchoMode,
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};
use zbus::{
    Guid,
    connection::{Builder, socket::Channel},
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};
struct Ready;
#[zbus::interface(name = "org.lawn.FixtureReady")]
impl Ready {
    fn ping(&self) -> bool {
        true
    }
}
const UUID: &str = "fixture-uuid";
const PATH: &str = "/org/freedesktop/NetworkManager/Settings/7";
fn variant(value: &str) -> OwnedValue {
    Value::from(value).try_to_owned().unwrap()
}
fn wpa(flags: u32) -> Settings {
    [
        (
            "connection".into(),
            [
                ("id".into(), variant("Fixture Wi-Fi")),
                ("uuid".into(), variant(UUID)),
            ]
            .into(),
        ),
        (
            WIRELESS_SECURITY.into(),
            [
                ("key-mgmt".into(), variant("wpa-psk")),
                ("psk-flags".into(), flags.into()),
            ]
            .into(),
        ),
    ]
    .into()
}
fn vpn(flags: &str) -> Settings {
    let data: HashMap<_, _> = [
        ("connection-type".to_owned(), "password".to_owned()),
        ("password-flags".to_owned(), flags.to_owned()),
    ]
    .into();
    [
        (
            "connection".into(),
            [
                ("id".into(), variant("Fixture VPN")),
                ("uuid".into(), variant(UUID)),
            ]
            .into(),
        ),
        (
            "vpn".into(),
            [
                (
                    "service-type".into(),
                    variant("org.freedesktop.NetworkManager.openvpn"),
                ),
                ("data".into(), Value::from(data).try_to_owned().unwrap()),
            ]
            .into(),
        ),
    ]
    .into()
}
#[derive(Default)]
struct Bluetooth {
    state: RefCell<PairingState>,
    enabled: Cell<bool>,
    responses: RefCell<Vec<(bool, String)>>,
    changed: Signal<()>,
    error: Signal<()>,
}
impl Bluetooth {
    fn change(&self, state: PairingState) {
        *self.state.borrow_mut() = state;
        self.changed.emit(());
    }
}
impl PairingBackend for Bluetooth {
    fn pairing(&self) -> PairingState {
        self.state.borrow().clone()
    }
    fn respond_pairing(&self, accept: bool, code: &str) {
        self.responses.borrow_mut().push((accept, code.into()));
        if self.state.borrow().kind == "RequestPasskey" && code.len() != 6 {
            self.state.borrow_mut().error = "Fixture rejected passkey".into();
            self.error.emit(());
        } else {
            self.change(PairingState::default());
        }
    }
    fn cancel_pairing(&self) {
        self.responses.borrow_mut().push((false, String::new()));
        self.change(PairingState::default());
    }
    fn clear_error(&self) {
        self.state.borrow_mut().error.clear();
    }
    fn set_agent_enabled(&self, enabled: bool) {
        self.enabled.set(enabled);
    }
    fn pairing_changed(&self) -> &Signal<()> {
        &self.changed
    }
    fn error_changed(&self) -> &Signal<()> {
        &self.error
    }
}
struct Fixture {
    main: MainLoop,
    dispatcher: SurfaceDispatcher,
    _scene: Scene,
    agent: Rc<NetworkSecretAgent>,
    bluetooth: Rc<Bluetooth>,
    prompts: Rc<SecretPrompts>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let manager = WindowManager::new(
            dispatcher.clone(),
            main.event_loop().clone(),
            Some(Seat::new()),
        );
        dispatcher
            .mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 1440, 960)))
            .unwrap();
        let agent = NetworkSecretAgent::new(main.event_loop(), None, None, None);
        let bluetooth = Rc::new(Bluetooth::default());
        let zone = Cell::new(100);
        let prompts = SecretPrompts::new(
            dispatcher.clone(),
            manager,
            main.event_loop().clone(),
            Rc::new(move || {
                zone.set(zone.get() + 1);
                zone.get()
            }),
            Rc::new(|frame: &Frame| Measurements {
                title_height: 20.,
                body_height: 40.,
                rows: frame
                    .rows
                    .iter()
                    .map(|r| SizeF {
                        width: if r.fill_width { 328. } else { 100. },
                        height: 28.,
                    })
                    .collect(),
                cancel: SizeF {
                    width: 70.,
                    height: 28.,
                },
                primary: SizeF {
                    width: 86.,
                    height: 28.,
                },
            }),
            agent.clone(),
            Some(bluetooth.clone()),
        );
        prompts.start();
        Self {
            main,
            dispatcher,
            _scene: scene,
            agent,
            bluetooth,
            prompts,
        }
    }
    fn get(
        &self,
        connection: Settings,
        path: &str,
        setting: &str,
        flags: u32,
    ) -> async_channel::Receiver<AgentResult> {
        self.agent
            .get_secrets("", connection, path.into(), setting.into(), vec![], flags)
            .unwrap()
    }
    fn flush(&self) {
        self.main.event_loop().dispatch().unwrap();
    }
}
#[test]
fn source_wireless_key_rules() {
    assert!(acceptable(Kind::WpaPassword, "synthetic22"));
    assert!(!acceptable(Kind::WpaPassword, "short"));
    assert!(acceptable(Kind::WpaPassword, &"a".repeat(64)));
    assert!(!acceptable(Kind::WpaPassword, &"x".repeat(64)));
    assert!(!intermediate(Kind::WpaPassword, &"x".repeat(64)));
    assert!(!intermediate(Kind::WpaPassword, "café"));
    assert!(acceptable(Kind::WepKey, "abcde"));
    assert!(acceptable(Kind::WepKey, "0123456789"));
    assert!(!acceptable(Kind::WepKey, "abcdef"));
    assert!(intermediate(Kind::WepKey, &"f".repeat(20)));
    assert!(!intermediate(Kind::WepKey, &"x".repeat(14)));
    assert!(acceptable(Kind::EapPassword, "x"));
    assert!(!acceptable(Kind::EapPassword, ""));
}
#[test]
fn source_wireless_native_dialog_sensitive_text_and_deferred_close() {
    let f = Fixture::new();
    let reply = f.get(wpa(1), PATH, WIRELESS_SECURITY, ALLOW_INTERACTION);
    f.flush();
    assert!(f.agent.pending());
    let surface = f
        .prompts
        .with_wireless(|dialog, v| {
            let w = dialog.wm_window().unwrap();
            assert_eq!(w.role(), WindowRole::Normal);
            assert!(w.is_protected_from_control());
            assert!(w.is_always_on_top());
            assert_eq!(w.bounds().width(), 360);
            assert_eq!(w.title(), "Wi-Fi Password Required");
            assert_eq!(v.frame.focus, Some(RowId::Wireless));
            assert!(!v.frame.primary_enabled);
            assert!(v.field.echo_mode() == EchoMode::Password);
            assert_eq!(v.field.input_hints, SENSITIVE_DATA_HINT);
            assert_eq!(dialog.layout().unwrap().rows[0].0, RowId::Wireless);
            dialog.window().unwrap().surface()
        })
        .unwrap();
    assert!(f.prompts.edit_wireless(|v| {
        assert!(v.field.insert("synthetic22", true));
        v.set_show_password(true);
        assert!(v.field.echo_mode() == EchoMode::Normal);
        // The exact source sensitive hint protects even unmasked input.
        assert!(v.field.private_input());
        assert!(v.field.text_input_state(RectF::default()).is_none());
    }));
    f.prompts
        .with_wireless(|_, v| assert!(v.frame.primary_enabled));
    f.dispatcher.mutate(|t| f.prompts.retranslate(t)).unwrap();
    f.prompts
        .with_wireless(|_, v| assert_eq!(v.field.text(), "synthetic22"));
    assert!(f.prompts.accept(DialogKind::Wireless));
    assert_eq!(
        <&str>::try_from(&reply.try_recv().unwrap().unwrap()[WIRELESS_SECURITY]["psk"]).unwrap(),
        "synthetic22"
    );
    assert!(f.prompts.with_wireless(|_, _| ()).is_none());
    assert!(!f.agent.pending());
    f.dispatcher.read(|t| assert!(t.surface(surface).is_some()));
    f.flush();
    f.dispatcher.read(|t| assert!(t.surface(surface).is_none()));
}
#[test]
fn source_retry_cancel_replacement_collects_pending_and_no_interaction() {
    let f = Fixture::new();
    let old = f.get(wpa(1), PATH, WIRELESS_SECURITY, ALLOW_INTERACTION);
    f.flush();
    f.prompts.edit_wireless(|v| {
        v.field.set_text("typed-fixture");
    });
    let fresh = f.get(
        wpa(1),
        PATH,
        WIRELESS_SECURITY,
        ALLOW_INTERACTION | REQUEST_NEW,
    );
    assert!(matches!(
        old.try_recv().unwrap(),
        Err(AgentError::AgentCanceled(_))
    ));
    f.prompts.with_wireless(|_, v| {
        assert_eq!(v.field.text(), "");
        assert_eq!(
            v.frame.body.text(),
            "The password for “Fixture Wi-Fi” was not accepted. Try again."
        );
    });
    f.dispatcher
        .mutate(|t| assert!(f.prompts.shortcut(t, DialogKind::Wireless, keys::ESCAPE, 0)))
        .unwrap();
    assert!(matches!(
        fresh.try_recv().unwrap(),
        Err(AgentError::UserCanceled(_))
    ));
    let quiet = f.get(wpa(1), PATH, WIRELESS_SECURITY, 0);
    let no_errors = f.get(wpa(1), "/fixture/other", WIRELESS_SECURITY, NO_ERRORS);
    f.flush();
    assert!(matches!(
        quiet.try_recv().unwrap(),
        Err(AgentError::NoSecrets(_))
    ));
    assert!(no_errors.try_recv().unwrap().unwrap()[WIRELESS_SECURITY].is_empty());
    assert!(!f.agent.pending());
    // The null-keyring completion is posted; cancellation before that turn
    // must not put the canceled lookup back into the prompt queue.
    let canceled = f.get(wpa(1), PATH, WIRELESS_SECURITY, ALLOW_INTERACTION);
    f.agent.cancel_get_secrets(PATH, WIRELESS_SECURITY);
    f.flush();
    assert!(matches!(
        canceled.try_recv().unwrap(),
        Err(AgentError::AgentCanceled(_))
    ));
    assert!(!f.agent.pending());
}
#[test]
fn source_vpn_language_change_and_next_request_keep_correct_field_state() {
    let f = Fixture::new();
    let first = f.get(vpn("1"), PATH, "vpn", ALLOW_INTERACTION);
    let second = f.get(vpn("1"), "/fixture/next", "vpn", ALLOW_INTERACTION);
    f.flush();
    assert!(f.prompts.with_wireless(|_, _| ()).is_none());
    let first_window = f
        .prompts
        .with_vpn(|dialog, v| {
            assert_eq!(v.frame.title.text(), "VPN Password Required");
            assert_eq!(v.frame.focus, Some(RowId::VpnField(0)));
            assert_eq!(v.fields.len(), 1);
            dialog.wm_window().unwrap().id()
        })
        .unwrap();
    f.prompts.edit_vpn(|v| {
        v.set_show_password(true);
        v.fields[0].set_text("synthetic-vpn");
    });
    f.dispatcher.mutate(|t| f.prompts.retranslate(t)).unwrap();
    f.prompts.with_vpn(|_, v| {
        assert_eq!(v.fields[0].text(), "synthetic-vpn");
        assert!(v.show_password);
    });
    assert!(f.prompts.accept(DialogKind::Vpn));
    let first = first.try_recv().unwrap().unwrap();
    let secrets =
        HashMap::<String, String>::try_from(first["vpn"]["secrets"].try_clone().unwrap()).unwrap();
    assert_eq!(secrets["password"], "synthetic-vpn");
    f.prompts.with_vpn(|dialog, v| {
        assert_eq!(dialog.wm_window().unwrap().id(), first_window);
        assert_eq!(v.fields[0].text(), "");
        assert!(!v.show_password);
        assert!(v.fields[0].echo_mode() == EchoMode::Password);
    });
    f.prompts.edit_vpn(|v| {
        v.fields[0].set_text("synthetic-next");
    });
    assert!(f.prompts.accept(DialogKind::Vpn));
    assert!(second.try_recv().unwrap().is_ok());
    assert!(f.prompts.with_vpn(|_, _| ()).is_none());
}
#[test]
fn source_pairing_confirm_display_and_rejected_passkey() {
    let f = Fixture::new();
    assert!(f.bluetooth.enabled.get());
    f.bluetooth.change(PairingState {
        kind: "RequestConfirmation".into(),
        device: "Fixture device".into(),
        code: "123456".into(),
        ..Default::default()
    });
    f.prompts.with_pairing(|dialog, v| {
        assert_eq!(
            dialog.wm_window().unwrap().title(),
            "Bluetooth Pairing Request"
        );
        assert_eq!(
            v.frame.body.text(),
            "Confirm that “Fixture device” shows this code."
        );
        assert_eq!(v.code.text(), "123456");
        assert_eq!(v.frame.cancel, "Decline");
        assert_eq!(v.frame.primary, "Confirm");
        assert_eq!(v.frame.focus, None);
    });
    assert!(f.prompts.accept(DialogKind::Pairing));
    assert_eq!(*f.bluetooth.responses.borrow(), [(true, String::new())]);
    assert!(f.prompts.with_pairing(|_, _| ()).is_none());
    f.bluetooth.change(PairingState {
        kind: "DisplayPasskey".into(),
        device: "Fixture device".into(),
        code: "222222".into(),
        entered: 2,
        ..Default::default()
    });
    f.prompts.with_pairing(|dialog, v| {
        assert_eq!(v.entered.text(), "2 digits entered");
        assert!(!v.frame.primary_visible);
        assert!(dialog.layout().unwrap().primary.is_none());
    });
    assert!(!f.prompts.accept(DialogKind::Pairing));
    f.dispatcher
        .mutate(|t| f.prompts.dismiss(t, DialogKind::Pairing))
        .unwrap();
    f.bluetooth.change(PairingState {
        kind: "RequestPasskey".into(),
        device: "Fixture device".into(),
        ..Default::default()
    });
    f.prompts.edit_pairing(|v| {
        assert_eq!(v.field.input_purpose, TextPurpose::Digits);
        assert_eq!(v.field.maximum_length, 6);
        v.field.set_text("1");
    });
    assert!(f.prompts.accept(DialogKind::Pairing));
    f.prompts.with_pairing(|_, v| {
        assert_eq!(v.error.text(), "Fixture rejected passkey");
        assert_eq!(v.field.text(), "1");
    });
    f.prompts.edit_pairing(|v| {
        v.field.set_text("123456");
    });
    assert!(f.prompts.accept(DialogKind::Pairing));
    assert!(f.prompts.with_pairing(|_, _| ()).is_none());
}

#[derive(Default)]
struct Backend {
    owner: RefCell<String>,
    ready: Cell<bool>,
    active: RefCell<String>,
    has: Cell<bool>,
    ready_changed: Signal<()>,
    changed: Signal<()>,
    activated: RefCell<Vec<(String, String, String)>>,
}
impl NetworkBackend for Backend {
    fn owner(&self) -> String {
        self.owner.borrow().clone()
    }
    fn ready(&self) -> bool {
        self.ready.get()
    }
    fn active_connection(&self, _: &str) -> String {
        self.active.borrow().clone()
    }
    fn has_access_point(&self, _: &str) -> bool {
        self.has.get()
    }
    fn has_device(&self, _: &str) -> bool {
        self.has.get()
    }
    fn add_and_activate_connection(&self, device: &str, ap: &str, secret: &str) {
        self.activated
            .borrow_mut()
            .push((device.into(), ap.into(), secret.into()));
    }
    fn ready_changed(&self) -> &Signal<()> {
        &self.ready_changed
    }
    fn changed(&self) -> &Signal<()> {
        &self.changed
    }
}
#[derive(Default)]
struct Registrations(std::sync::Mutex<Vec<(String, u32)>>);
struct Manager(std::sync::Arc<Registrations>);
#[zbus::interface(name = "org.freedesktop.NetworkManager.AgentManager")]
impl Manager {
    fn register_with_capabilities(&self, identifier: &str, capabilities: u32) {
        self.0
            .0
            .lock()
            .unwrap()
            .push((identifier.into(), capabilities));
    }
    fn unregister(&self) {
        self.0.0.lock().unwrap().push(("unregistered".into(), 0));
    }
}
fn until(main: &MainLoop, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < deadline, "isolated NM call timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
}
fn call<A, R>(conn: &Connection, main: &MainLoop, method: &str, args: A) -> zbus::Result<R>
where
    A: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
    R: for<'a> zbus::zvariant::DynamicDeserialize<'a> + Send + 'static,
{
    let conn = conn.native().clone();
    let method = method.to_owned();
    let (tx, rx) = async_channel::bounded(1);
    let job = conn.clone().executor().spawn(
        async move {
            let result = conn
                .call_method(
                    Some(":1.81"),
                    AGENT_PATH,
                    Some(AGENT_INTERFACE),
                    method.as_str(),
                    &args,
                )
                .await
                .and_then(|m| m.body().deserialize::<R>());
            let _ = tx.send(result).await;
        },
        "fixture call",
    );
    until(main, || !rx.is_empty());
    let result = rx.try_recv().unwrap();
    drop(job);
    result
}
#[test]
fn source_native_nm_agent_registers_restarts_rejects_wrong_owner_and_handles_cancel() {
    let main = MainLoop::new().unwrap();
    let registrations = std::sync::Arc::new(Registrations::default());
    let (nm, lawn) = async_io::block_on(async {
        let (a, b) = Channel::pair();
        let guid = Guid::generate();
        let nm = Builder::authenticated_socket(a, guid.clone())
            .unwrap()
            .p2p()
            .unique_name(":1.80")
            .unwrap()
            .serve_at(
                "/org/freedesktop/NetworkManager/AgentManager",
                Manager(registrations.clone()),
            )
            .unwrap()
            .build()
            .await
            .unwrap();
        let lawn = Builder::authenticated_socket(b, guid)
            .unwrap()
            .p2p()
            .unique_name(":1.81")
            .unwrap()
            .serve_at("/org/lawn/FixtureReady", Ready)
            .unwrap()
            .build()
            .await
            .unwrap();
        (Connection::from_native(nm), Connection::from_native(lawn))
    });
    let backend = Rc::new(Backend::default());
    backend.owner.replace(":1.80".into());
    backend.ready.set(true);
    backend.has.set(true);
    let agent = NetworkSecretAgent::new(main.event_loop(), Some(lawn), None, Some(backend.clone()));
    until(&main, || agent.registered());
    assert_eq!(
        *registrations.0.lock().unwrap(),
        [("org.cutefish.network".into(), 1)]
    );
    let xml =
        async_io::block_on(nm.proxy(":1.81", AGENT_PATH, AGENT_INTERFACE).introspect()).unwrap();
    assert!(xml.contains("name=\"GetSecrets\"") && xml.contains("name=\"settingName\""));
    let path = OwnedObjectPath::try_from(PATH).unwrap();
    let call_get = (
        wpa(1),
        path.clone(),
        WIRELESS_SECURITY.to_string(),
        Vec::<String>::new(),
        0u32,
    );
    let err = call::<_, Settings>(&nm, &main, "GetSecrets", call_get).unwrap_err();
    assert!(
        matches!(err,zbus::Error::MethodError(name,_,_) if name.as_str()=="org.freedesktop.NetworkManager.SecretAgent.NoSecrets")
    );
    backend.owner.replace(":1.99".into()); // same peer is no longer the owner
    let args = (
        wpa(1),
        path.clone(),
        WIRELESS_SECURITY.to_string(),
        Vec::<String>::new(),
        ALLOW_INTERACTION,
    );
    let err = call::<_, Settings>(&nm, &main, "GetSecrets", args).unwrap_err();
    assert!(
        matches!(err,zbus::Error::MethodError(name,_,_) if name.as_str()=="org.freedesktop.NetworkManager.SecretAgent.PermissionDenied")
    );
    assert!(!agent.pending());
    backend.owner.replace(":1.80".into());
    let (tx, rx) = async_channel::bounded(1);
    let conn = nm.native().clone();
    let p = path.clone();
    let get = conn.clone().executor().spawn(
        async move {
            let result = conn
                .call_method(
                    Some(":1.81"),
                    AGENT_PATH,
                    Some(AGENT_INTERFACE),
                    "GetSecrets",
                    &(
                        wpa(1),
                        p,
                        WIRELESS_SECURITY,
                        Vec::<String>::new(),
                        REQUEST_NEW,
                    ),
                )
                .await;
            tx.send(result).await.unwrap();
        },
        "synthetic GetSecrets",
    );
    until(&main, || agent.pending());
    assert!(agent.prompt().unwrap().retry);
    call::<_, ()>(
        &nm,
        &main,
        "CancelGetSecrets",
        (path.clone(), WIRELESS_SECURITY.to_string()),
    )
    .unwrap();
    until(&main, || !rx.is_empty());
    assert!(
        matches!(rx.try_recv().unwrap().unwrap_err(),zbus::Error::MethodError(name,_,_) if name.as_str()=="org.freedesktop.NetworkManager.SecretAgent.AgentCanceled")
    );
    drop(get);
    assert!(!agent.pending());
    backend.ready.set(false);
    backend.ready_changed.emit(());
    assert!(!agent.registered());
    backend.ready.set(true);
    backend.ready_changed.emit(());
    until(&main, || agent.registered());
    assert_eq!(registrations.0.lock().unwrap().len(), 2);
    agent.shutdown();
    until(&main, || {
        registrations
            .0
            .lock()
            .unwrap()
            .last()
            .is_some_and(|v| v.0 == "unregistered")
    });
}
#[test]
fn source_connect_wireless_replaces_password_prompt_and_stale_device_dismisses() {
    let main = MainLoop::new().unwrap();
    let backend = Rc::new(Backend::default());
    backend.ready.set(true);
    backend.has.set(true);
    let agent = NetworkSecretAgent::new(main.event_loop(), None, None, Some(backend.clone()));
    let leaving = agent
        .get_secrets(
            "",
            wpa(1),
            PATH.into(),
            WIRELESS_SECURITY.into(),
            vec![],
            REQUEST_NEW,
        )
        .unwrap();
    agent.connect_wireless(
        "/fixture/device".into(),
        "/fixture/ap".into(),
        "Fixture Router".into(),
        true,
    );
    assert!(matches!(
        leaving.try_recv().unwrap(),
        Err(AgentError::UserCanceled(_))
    ));
    let prompt = agent.prompt().unwrap();
    assert_eq!(prompt.kind, Kind::WepKey);
    agent.connect_wireless(
        "/fixture/device".into(),
        "/fixture/ap".into(),
        "Ignored".into(),
        true,
    );
    assert_eq!(agent.prompt().unwrap().id, prompt.id);
    agent.respond("abcde".into());
    assert_eq!(
        *backend.activated.borrow(),
        [(
            "/fixture/device".into(),
            "/fixture/ap".into(),
            "abcde".into()
        )]
    );
    agent.connect_wireless(
        "/fixture/device".into(),
        "/fixture/ap".into(),
        "Fixture Router".into(),
        false,
    );
    backend.active.replace("/fixture/new-active".into());
    backend.changed.emit(());
    assert!(!agent.pending());
}

#[test]
fn source_native_wm_close_request_declines_current_dialog() {
    let f = Fixture::new();
    let reply = f.get(wpa(1), PATH, WIRELESS_SECURITY, REQUEST_NEW);
    let window = f
        .prompts
        .with_wireless(|dialog, _| dialog.wm_window().unwrap())
        .unwrap();
    f.dispatcher.mutate(|_| window.request_close()).unwrap();
    assert!(matches!(
        reply.try_recv().unwrap(),
        Err(AgentError::UserCanceled(_))
    ));
    assert!(f.prompts.with_wireless(|_, _| ()).is_none());
}
