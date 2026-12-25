// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source tests/shell/secret_prompts_test.cpp, SecretService transport.
// In-process authenticated peer only; never session bus or actual keyring.
use lawn_compositor::shell::secrets::{
    secret_store::{Entry, SecretStore, Secrets},
    vpn_secret_fields::*,
};
use lawn_toolkit::base::dbus::Connection;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};
use zbus::{
    Guid,
    connection::{Builder, socket::Channel},
    object_server::SignalEmitter,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};
const SERVICE: &str = "/org/freedesktop/secrets";
const COLLECTION: &str = "/org/freedesktop/secrets/collection/login";
const SESSION: &str = "/org/freedesktop/secrets/session/1";
const PROMPT: &str = "/org/freedesktop/secrets/prompt/1";
struct Ready;
#[zbus::interface(name = "org.lawn.FixtureReady")]
impl Ready {
    fn ping(&self) -> bool {
        true
    }
}
const UUID: &str = "fixture-uuid";
type Paths = Vec<OwnedObjectPath>;
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);
type Properties = BTreeMap<String, OwnedValue>;
fn path(s: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(s).unwrap()
}
fn variant(value: &str) -> OwnedValue {
    Value::from(value).try_to_owned().unwrap()
}
#[derive(Default)]
struct ItemData {
    attributes: Secrets,
    label: String,
    bytes: Vec<u8>,
}
#[derive(Default)]
struct Data {
    items: BTreeMap<String, ItemData>,
    next: u32,
    blocked: bool,
    dismiss: bool,
    silence: bool,
    pending_unlock: Paths,
    prompt_count: usize,
    opened: usize,
    closed: usize,
}
type State = Arc<Mutex<Data>>;
struct Service(State);
#[zbus::interface(name = "org.freedesktop.Secret.Service")]
impl Service {
    fn open_session(&self, algorithm: &str, input: OwnedValue) -> (OwnedValue, OwnedObjectPath) {
        assert_eq!(algorithm, "plain");
        assert_eq!(String::try_from(input).unwrap(), "");
        self.0.lock().unwrap().opened += 1;
        (variant(""), path(SESSION))
    }
    fn search_items(&self, attributes: Secrets) -> (Paths, Paths) {
        let state = self.0.lock().unwrap();
        let found: Paths = state
            .items
            .iter()
            .filter(|(_, v)| {
                attributes
                    .iter()
                    .all(|(k, v2)| v.attributes.get(k) == Some(v2))
            })
            .map(|(p, _)| path(p))
            .collect();
        if state.blocked {
            (vec![], found)
        } else {
            (found, vec![])
        }
    }
    fn unlock(&self, objects: Paths) -> (Paths, OwnedObjectPath) {
        let mut state = self.0.lock().unwrap();
        if state.blocked {
            state.pending_unlock = objects;
            (vec![], path(PROMPT))
        } else {
            (objects, path("/"))
        }
    }
    fn read_alias(&self, alias: &str) -> OwnedObjectPath {
        assert_eq!(alias, "default");
        path(COLLECTION)
    }
}
struct Session(State);
#[zbus::interface(name = "org.freedesktop.Secret.Session")]
impl Session {
    fn close(&self) {
        self.0.lock().unwrap().closed += 1;
    }
}
struct Prompt(State);
#[zbus::interface(name = "org.freedesktop.Secret.Prompt")]
impl Prompt {
    async fn prompt(&self, window_id: &str, #[zbus(signal_emitter)] emitter: SignalEmitter<'_>) {
        assert!(window_id.is_empty());
        let (dismissed, paths, silence) = {
            let mut state = self.0.lock().unwrap();
            state.prompt_count += 1;
            if !state.dismiss && !state.silence {
                state.blocked = false;
            }
            (
                state.dismiss,
                std::mem::take(&mut state.pending_unlock),
                state.silence,
            )
        };
        if !silence {
            // Deliberately before the method reply; store must subscribe first.
            let result = Value::from(paths).try_to_owned().unwrap();
            Self::completed(&emitter, dismissed, result).await.unwrap();
        }
    }
    #[zbus(signal)]
    async fn completed(
        emitter: &SignalEmitter<'_>,
        dismissed: bool,
        result: OwnedValue,
    ) -> zbus::Result<()>;
}
struct Collection(State);
#[zbus::interface(name = "org.freedesktop.Secret.Collection")]
impl Collection {
    async fn create_item(
        &self,
        mut properties: Properties,
        secret: Secret,
        replace: bool,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> (OwnedObjectPath, OwnedObjectPath) {
        assert!(replace);
        assert_eq!(secret.0.as_str(), SESSION);
        assert!(secret.1.is_empty());
        assert_eq!(secret.3, "text/plain");
        let attrs: Secrets = HashMap::<String, String>::try_from(
            properties
                .remove("org.freedesktop.Secret.Item.Attributes")
                .unwrap(),
        )
        .unwrap()
        .into_iter()
        .collect();
        let label = String::try_from(
            properties
                .remove("org.freedesktop.Secret.Item.Label")
                .unwrap(),
        )
        .unwrap();
        let item = {
            let mut state = self.0.lock().unwrap();
            state.items.retain(|_, item| item.attributes != attrs);
            state.next += 1;
            let item = format!("{COLLECTION}/{}", state.next);
            state.items.insert(
                item.clone(),
                ItemData {
                    attributes: attrs,
                    label,
                    bytes: secret.2,
                },
            );
            item
        };
        connection
            .object_server()
            .at(item.as_str(), Item(self.0.clone(), item.clone()))
            .await
            .unwrap();
        (path(&item), path("/"))
    }
}
struct Item(State, String);
#[zbus::interface(name = "org.freedesktop.Secret.Item")]
impl Item {
    #[zbus(property)]
    fn attributes(&self) -> HashMap<String, String> {
        self.0.lock().unwrap().items[&self.1]
            .attributes
            .clone()
            .into_iter()
            .collect()
    }
    fn get_secret(&self, session: OwnedObjectPath) -> Secret {
        assert_eq!(session.as_str(), SESSION);
        (
            session,
            vec![],
            self.0.lock().unwrap().items[&self.1].bytes.clone(),
            "text/plain".into(),
        )
    }
    fn delete(&self) -> OwnedObjectPath {
        self.0.lock().unwrap().items.remove(&self.1);
        path("/")
    }
}
async fn fixture_connection(state: State) -> (Connection, zbus::Connection) {
    let (a, b) = Channel::pair();
    let guid = Guid::generate();
    let server = Builder::authenticated_socket(a, guid.clone())
        .unwrap()
        .p2p()
        .unique_name(":1.70")
        .unwrap()
        .serve_at(SERVICE, Service(state.clone()))
        .unwrap()
        .serve_at(SESSION, Session(state.clone()))
        .unwrap()
        .serve_at(COLLECTION, Collection(state.clone()))
        .unwrap()
        .serve_at(PROMPT, Prompt(state))
        .unwrap()
        .build()
        .await
        .unwrap();
    let client = Builder::authenticated_socket(b, guid)
        .unwrap()
        .p2p()
        .unique_name(":1.71")
        .unwrap()
        .serve_at("/org/lawn/FixtureReady", Ready)
        .unwrap()
        .build()
        .await
        .unwrap();
    (Connection::from_native(client), server)
}
async fn fixture(state: State) -> (SecretStore, zbus::Connection) {
    let (conn, server) = fixture_connection(state).await;
    (
        SecretStore::with_prompt_timeout(Some(conn), Duration::from_millis(120)),
        server,
    )
}

fn run(f: impl Future<Output = ()>) {
    async_io::block_on(futures_lite::future::or(f, async {
        async_io::Timer::after(Duration::from_secs(8)).await;
        panic!("isolated SecretService timeout");
    }))
}
#[test]
fn source_item_attributes_filter_and_replace_removes_obsolete_keys() {
    run(async {
        let state = State::default();
        let (store, _server) = fixture(state.clone()).await;
        store
            .save(UUID, "Synthetic Network", "vpn", "password", "synthetic-A")
            .await;
        store
            .save(UUID, "Synthetic Network", "vpn", "old-key", "synthetic-B")
            .await;
        store
            .save("another-fixture", "Other", "vpn", "password", "synthetic-C")
            .await;
        assert_eq!(
            store.load(UUID, "vpn").await,
            [
                ("old-key".into(), "synthetic-B".into()),
                ("password".into(), "synthetic-A".into())
            ]
            .into()
        );
        assert!(store.load(UUID, "802-1x").await.is_empty());
        {
            let s = state.lock().unwrap();
            let p = s
                .items
                .values()
                .find(|item| item.attributes["setting-key"] == "old-key")
                .unwrap();
            assert_eq!(p.label, "Network secret for Synthetic Network/vpn/old-key");
            assert_eq!(
                p.attributes["xdg:schema"],
                "org.freedesktop.NetworkManager.Connection"
            );
        }
        store
            .replace(
                UUID,
                "Synthetic Network",
                &[Entry {
                    setting: "vpn".into(),
                    key: "password".into(),
                    value: "synthetic-D".into(),
                }],
            )
            .await;
        assert_eq!(
            store.load(UUID, "vpn").await,
            [("password".into(), "synthetic-D".into())].into()
        );
        store.remove(UUID).await;
        assert!(store.load(UUID, "vpn").await.is_empty());
        assert_eq!(
            store.load("another-fixture", "vpn").await["password"],
            "synthetic-C"
        );
        let s = state.lock().unwrap();
        assert_eq!(s.opened, s.closed);
        assert_eq!(s.items.len(), 1);
    })
}
#[test]
fn source_locked_collection_and_locked_search_prompt_completed_or_dismissed() {
    run(async {
        let state = State::default();
        let (store, _server) = fixture(state.clone()).await;
        state.lock().unwrap().blocked = true;
        store
            .save(UUID, "Synthetic", "vpn", "password", "synthetic-prompt")
            .await;
        assert_eq!(state.lock().unwrap().prompt_count, 1);
        state.lock().unwrap().blocked = true;
        assert_eq!(
            store.load(UUID, "vpn").await["password"],
            "synthetic-prompt"
        );
        assert_eq!(state.lock().unwrap().prompt_count, 2);
        {
            let mut s = state.lock().unwrap();
            s.blocked = true;
            s.dismiss = true;
        }
        assert!(store.load(UUID, "vpn").await.is_empty());
        {
            let mut s = state.lock().unwrap();
            s.dismiss = false;
            s.silence = true;
        }
        assert!(store.load(UUID, "vpn").await.is_empty());
        let s = state.lock().unwrap();
        assert_eq!(s.prompt_count, 4);
        assert_eq!(s.opened, s.closed);
    })
}
#[test]
fn source_no_session_bus_never_reads_any_keyring() {
    run(async {
        let store = SecretStore::new(None);
        assert!(store.load(UUID, "vpn").await.is_empty());
        store
            .replace(
                UUID,
                "Synthetic",
                &[Entry {
                    setting: "vpn".into(),
                    key: "password".into(),
                    value: "synthetic".into(),
                }],
            )
            .await;
        store.remove(UUID).await;
    })
}
#[test]
fn source_vpn_hints_and_plugin_rules() {
    let openvpn = "org.freedesktop.NetworkManager.openvpn";
    let password = [
        ("connection-type".into(), "password".into()),
        ("password-flags".into(), "1".into()),
    ]
    .into();
    assert_eq!(
        vpn_secret_fields(openvpn, &password, &[]),
        [VpnSecretField {
            key: "password".into(),
            label: "Password".into(),
            secret: true
        }]
    );
    let hints = [
        "x-vpn-message:  Enter the code  ".into(),
        "x-dynamic-challenge-echo:Code".into(),
    ];
    assert_eq!(vpn_hint_message(&hints), "Enter the code");
    assert_eq!(
        vpn_secret_fields(openvpn, &password, &hints),
        [VpnSecretField {
            key: hints[1].clone(),
            label: "Code".into(),
            secret: false
        }]
    );
    let fields = vpn_secret_fields(
        "fortisslvpn",
        &[("otp-flags".into(), "2".into())].into(),
        &[],
    );
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[1].key, "otp");
    assert!(!fields[1].secret);
    assert!(
        vpn_secret_fields(
            "org.freedesktop.NetworkManager.openconnect",
            &Default::default(),
            &[]
        )
        .is_empty()
    );
    assert!(
        vpn_secret_fields(
            openvpn,
            &[
                ("connection-type".into(), "password".into()),
                ("password-flags".into(), "4".into())
            ]
            .into(),
            &[]
        )
        .is_empty()
    );
    let fields = vpn_secret_fields(
        "l2tp",
        &[
            ("user-auth-type".into(), "tls".into()),
            ("machine-auth-type".into(), "psk".into()),
        ]
        .into(),
        &[],
    );
    assert_eq!(
        fields.iter().map(|f| f.key.as_str()).collect::<Vec<_>>(),
        ["user-certpass", "ipsec-psk"]
    );
    let fields = vpn_secret_fields(
        "libreswan",
        &[("xauthpasswordinputmodes".into(), "unused".into())].into(),
        &[],
    );
    assert_eq!(fields[0].key, "pskvalue");
}

// Complete NM wire -> agent -> actual SecretService transport fixture.
// Synthetic values are never sent outside these authenticated channels.
use lawn_compositor::{core::main_loop::MainLoop, shell::secrets::network_secret_agent::*};
use lawn_toolkit::base::signal::Signal;
use std::{cell::RefCell, rc::Rc, time::Instant};
const NM_PATH: &str = "/org/freedesktop/NetworkManager/Settings/77";
#[derive(Default)]
struct AgentBackend {
    changed: Signal<()>,
    ready_changed: Signal<()>,
    activated: RefCell<Vec<(String, String, String)>>,
}
impl NetworkBackend for AgentBackend {
    fn owner(&self) -> String {
        ":1.90".into()
    }
    fn ready(&self) -> bool {
        false
    }
    fn active_connection(&self, _: &str) -> String {
        String::new()
    }
    fn has_device(&self, _: &str) -> bool {
        true
    }
    fn has_access_point(&self, _: &str) -> bool {
        true
    }
    fn add_and_activate_connection(&self, d: &str, a: &str, s: &str) {
        self.activated
            .borrow_mut()
            .push((d.into(), a.into(), s.into()));
    }
    fn ready_changed(&self) -> &Signal<()> {
        &self.ready_changed
    }
    fn changed(&self) -> &Signal<()> {
        &self.changed
    }
}
fn wpa_connection(uuid: &str, flags: u32) -> Settings {
    [
        (
            "connection".into(),
            [
                ("id".into(), variant("Synthetic Network")),
                ("uuid".into(), variant(uuid)),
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
fn vpn_connection() -> Settings {
    let data: HashMap<_, _> = [
        ("connection-type".to_owned(), "password".to_owned()),
        ("password-flags".to_owned(), "1".to_owned()),
        ("otp-flags".to_owned(), "2".to_owned()),
    ]
    .into();
    [
        (
            "connection".into(),
            [
                ("id".into(), variant("Synthetic VPN")),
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
struct Integrated {
    main: MainLoop,
    state: State,
    _store_peer: zbus::Connection,
    nm: zbus::Connection,
    backend: Rc<AgentBackend>,
    agent: Rc<NetworkSecretAgent>,
}
impl Integrated {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let state = State::default();
        let ((session, store_peer), (nm, lawn)) = async_io::block_on(async {
            let fixture = fixture_connection(state.clone()).await;
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            let nm = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.90")
                .unwrap()
                .build()
                .await
                .unwrap();
            let lawn = Builder::authenticated_socket(b, guid)
                .unwrap()
                .p2p()
                .unique_name(":1.91")
                .unwrap()
                .serve_at("/org/lawn/FixtureReady", Ready)
                .unwrap()
                .build()
                .await
                .unwrap();
            (fixture, (nm, lawn))
        });
        let backend = Rc::new(AgentBackend::default());
        let agent = NetworkSecretAgent::new(
            main.event_loop(),
            Some(Connection::from_native(lawn)),
            Some(session),
            Some(backend.clone()),
        );
        assert!(agent.export_prompt());
        Self {
            main,
            state,
            _store_peer: store_peer,
            nm,
            backend,
            agent,
        }
    }
    fn until(&self, p: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !p() {
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < deadline, "synthetic integration timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn get(
        &self,
        settings: Settings,
        setting: &str,
        hints: Vec<String>,
        flags: u32,
    ) -> (
        zbus::Task<()>,
        async_channel::Receiver<zbus::Result<Settings>>,
    ) {
        let conn = self.nm.clone();
        let setting = setting.to_owned();
        let (tx, rx) = async_channel::bounded(1);
        let task = conn.clone().executor().spawn(
            async move {
                let result = conn
                    .call_method(
                        Some(":1.91"),
                        AGENT_PATH,
                        Some(AGENT_INTERFACE),
                        "GetSecrets",
                        &(settings, path(NM_PATH), setting, hints, flags),
                    )
                    .await
                    .and_then(|msg| msg.body().deserialize());
                let _ = tx.send(result).await;
            },
            "fixture NM request",
        );
        (task, rx)
    }
    #[track_caller]
    fn call(&self, member: &str, settings: Settings) {
        let conn = self.nm.clone();
        let member = member.to_owned();
        let phase = member.clone();
        let (tx, rx) = async_channel::bounded(1);
        let task = conn.clone().executor().spawn(
            async move {
                let result = conn
                    .call_method(
                        Some(":1.91"),
                        AGENT_PATH,
                        Some(AGENT_INTERFACE),
                        member.as_str(),
                        &(settings, path(NM_PATH)),
                    )
                    .await;
                let _ = tx.send(result).await;
            },
            "fixture NM save/delete",
        );
        let deadline = Instant::now() + Duration::from_secs(7);
        while rx.is_empty() {
            self.main.event_loop().dispatch().unwrap();
            if Instant::now() >= deadline {
                let s = self.state.lock().unwrap();
                panic!(
                    "synthetic {phase} timeout: opened={} closed={} items={} prompts={}",
                    s.opened,
                    s.closed,
                    s.items.len(),
                    s.prompt_count
                );
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        rx.try_recv().unwrap().unwrap();
        drop(task);
    }
    fn answer(&self, rx: &async_channel::Receiver<zbus::Result<Settings>>) -> Settings {
        self.until(|| !rx.is_empty());
        rx.try_recv().unwrap().unwrap()
    }
}
#[test]
fn source_native_network_agent_keyring_roundtrip_agent_owned_not_system_owned() {
    let f = Integrated::new();
    let mut saved = wpa_connection(UUID, 1);
    saved
        .get_mut(WIRELESS_SECURITY)
        .unwrap()
        .insert("psk".into(), variant("synthetic-old"));
    saved.get_mut(WIRELESS_SECURITY).unwrap().extend([
        ("system-secret".into(), variant("synthetic-system")),
        ("system-secret-flags".into(), 0u32.into()),
    ]);
    f.call("SaveSecrets", saved);
    {
        let state = f.state.lock().unwrap();
        assert_eq!(state.items.len(), 1);
        assert_eq!(
            state.items.values().next().unwrap().attributes["setting-key"],
            "psk"
        );
    }
    let (_task, rx) = f.get(
        wpa_connection(UUID, 1),
        WIRELESS_SECURITY,
        vec![],
        ALLOW_INTERACTION,
    );
    assert_eq!(
        <&str>::try_from(&f.answer(&rx)[WIRELESS_SECURITY]["psk"]).unwrap(),
        "synthetic-old"
    );
    assert!(!f.agent.pending());
    let (_task, rx) = f.get(
        wpa_connection(UUID, 1),
        WIRELESS_SECURITY,
        vec![],
        ALLOW_INTERACTION | REQUEST_NEW,
    );
    f.until(|| f.agent.pending());
    f.agent.respond("synthetic-new".into());
    assert_eq!(
        <&str>::try_from(&f.answer(&rx)[WIRELESS_SECURITY]["psk"]).unwrap(),
        "synthetic-new"
    );
    f.until(|| {
        f.state
            .lock()
            .unwrap()
            .items
            .values()
            .any(|v| v.bytes == b"synthetic-new")
    });
    let (_task, rx) = f.get(
        wpa_connection("other-fixture", 0),
        WIRELESS_SECURITY,
        vec![],
        REQUEST_NEW,
    );
    f.until(|| f.agent.pending());
    f.agent.respond("synthetic-unsaved".into());
    assert_eq!(
        <&str>::try_from(&f.answer(&rx)[WIRELESS_SECURITY]["psk"]).unwrap(),
        "synthetic-unsaved"
    );
    assert_eq!(f.state.lock().unwrap().items.len(), 1);
    f.call("DeleteSecrets", wpa_connection(UUID, 1));
    assert!(f.state.lock().unwrap().items.is_empty());
}
#[test]
fn source_native_vpn_never_saves_otp_and_session_connect_wireless_wire() {
    let f = Integrated::new();
    let hints = vec!["password".to_owned(), "otp".to_owned()];
    let (_task, rx) = f.get(vpn_connection(), "vpn", hints.clone(), ALLOW_INTERACTION);
    f.until(|| f.agent.pending());
    assert_eq!(f.agent.prompt().unwrap().fields.len(), 2);
    f.agent.respond_fields(
        [
            ("password".into(), "synthetic-vpn".into()),
            ("otp".into(), "123456".into()),
        ]
        .into(),
    );
    let returned =
        HashMap::<String, String>::try_from(f.answer(&rx)["vpn"]["secrets"].try_clone().unwrap())
            .unwrap();
    assert_eq!(returned["otp"], "123456");
    f.until(|| f.state.lock().unwrap().items.len() == 1);
    assert_eq!(
        f.state
            .lock()
            .unwrap()
            .items
            .values()
            .next()
            .unwrap()
            .attributes["setting-key"],
        "password"
    );
    let (_task, rx) = f.get(vpn_connection(), "vpn", hints, ALLOW_INTERACTION);
    f.until(|| f.agent.pending());
    let prompt = f.agent.prompt().unwrap();
    assert_eq!(prompt.fields[0].value, "synthetic-vpn");
    assert!(prompt.fields[1].value.is_empty());
    f.agent.cancel();
    f.until(|| !rx.is_empty());
    assert!(rx.try_recv().unwrap().is_err());
    let conn = f._store_peer.clone();
    let (tx, rx) = async_channel::bounded(1);
    let task = conn.clone().executor().spawn(
        async move {
            let result = conn
                .call_method(
                    Some(":1.71"),
                    PROMPT_PATH,
                    Some(PROMPT_SERVICE),
                    "ConnectWireless",
                    &("/fixture/device", "/fixture/ap", "Fixture Wi-Fi", true),
                )
                .await;
            let _ = tx.send(result).await;
        },
        "fixture session ConnectWireless",
    );
    f.until(|| !rx.is_empty());
    rx.try_recv().unwrap().unwrap();
    drop(task);
    assert_eq!(f.agent.prompt().unwrap().kind, Kind::WepKey);
    f.agent.respond("abcde".into());
    assert_eq!(
        *f.backend.activated.borrow(),
        [(
            "/fixture/device".into(),
            "/fixture/ap".into(),
            "abcde".into()
        )]
    );
}

#[test]
fn source_canceled_lookup_still_closes_keyring_session_without_reopening_prompt() {
    let f = Integrated::new();
    let mut saved = wpa_connection(UUID, 1);
    saved
        .get_mut(WIRELESS_SECURITY)
        .unwrap()
        .insert("psk".into(), variant("synthetic-locked"));
    f.call("SaveSecrets", saved);
    {
        let mut state = f.state.lock().unwrap();
        state.blocked = true;
        state.silence = true;
    }
    let (_task, rx) = f.get(
        wpa_connection(UUID, 1),
        WIRELESS_SECURITY,
        vec![],
        ALLOW_INTERACTION,
    );
    f.until(|| f.state.lock().unwrap().prompt_count == 1);
    f.agent.cancel_get_secrets(NM_PATH, WIRELESS_SECURITY);
    f.until(|| !rx.is_empty());
    assert!(
        matches!(rx.try_recv().unwrap().unwrap_err(),zbus::Error::MethodError(name,_,_) if name.as_str()=="org.freedesktop.NetworkManager.SecretAgent.AgentCanceled")
    );
    // Simulate the original independent keyring prompt eventually completing
    // after NetworkManager has already abandoned the request.
    let paths: Paths = {
        let mut state = f.state.lock().unwrap();
        state.blocked = false;
        state.items.keys().map(|p| path(p)).collect()
    };
    async_io::block_on(f._store_peer.emit_signal(
        None::<&str>,
        PROMPT,
        "org.freedesktop.Secret.Prompt",
        "Completed",
        &(false, Value::from(paths).try_to_owned().unwrap()),
    ))
    .unwrap();
    f.until(|| {
        let s = f.state.lock().unwrap();
        s.opened == s.closed
    });
    assert!(!f.agent.pending());
}
