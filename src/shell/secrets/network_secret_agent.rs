// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source shell/secrets/network_secret_agent.{h,cpp}. Toolkit's zbus
// object/slot and LocalEndpoint keep pending calls off the compositor loop.
#![allow(non_snake_case)] // Original D-Bus argument names are part of introspection.
use super::{
    secret_store::{
        Entry, SecretStore, Secrets, strings_from_variant, variant_map, variant_string,
    },
    vpn_secret_fields::{
        NOT_SAVED, VpnSecretField, string_flags, vpn_hint_message, vpn_secret_fields,
    },
};
use crate::ipc::local_dispatch::{LocalEndpoint, LocalProxy};
use lawn_toolkit::base::{
    dbus::{Connection, Object, Slot},
    dbus_types::{OwnedObjectPath, VariantMap},
    event_loop::EventLoop,
    signal::{Signal, Subscription},
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    rc::{Rc, Weak},
    sync::Arc,
    time::Duration,
};
use zbus::message::Header;

pub const AGENT_PATH: &str = "/org/freedesktop/NetworkManager/SecretAgent";
pub const AGENT_INTERFACE: &str = "org.freedesktop.NetworkManager.SecretAgent";
const MANAGER_PATH: &str = "/org/freedesktop/NetworkManager/AgentManager";
const MANAGER_INTERFACE: &str = "org.freedesktop.NetworkManager.AgentManager";
const AGENT_IDENTIFIER: &str = "org.cutefish.network";
pub const PROMPT_SERVICE: &str = "org.cutefish.SecretAgent";
pub const PROMPT_PATH: &str = "/SecretAgent";
pub const WIRELESS_SECURITY: &str = "802-11-wireless-security";
pub const IEEE8021X: &str = "802-1x";
pub const ALLOW_INTERACTION: u32 = 1;
pub const REQUEST_NEW: u32 = 2;
pub const NO_ERRORS: u32 = 0x40000000;
const AGENT_OWNED: u32 = 1;
const VPN_HINTS: u32 = 1;

pub type Settings = BTreeMap<String, VariantMap>;
pub type AgentResult<T = Settings> = Result<T, AgentError>;
#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.NetworkManager.SecretAgent")]
pub enum AgentError {
    NoSecrets(String),
    UserCanceled(String),
    AgentCanceled(String),
    PermissionDenied(String),
    #[zbus(error)]
    ZBus(zbus::Error),
}
fn gone() -> AgentError {
    AgentError::AgentCanceled("The agent is going away".into())
}
fn sender(header: Header<'_>) -> String {
    header.sender().map(|s| s.to_string()).unwrap_or_default()
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    WpaPassword,
    WepKey,
    LeapPassword,
    EapPassword,
    PrivateKeyPassword,
    VpnSecrets,
}
#[derive(Clone)]
pub struct Field {
    pub key: String,
    pub label: String,
    pub secret: bool,
    pub value: String,
}
#[derive(Clone)]
pub struct Prompt {
    pub id: u64,
    pub connection_name: String,
    pub kind: Kind,
    pub identity: String,
    pub retry: bool,
    pub fields: Vec<Field>,
    pub message: String,
}
/// Adapter to the Framework NetworkManager Client/Handler. Source operations
/// stay on the host-owned model; no new NetworkManager settings builder,
/// service discovery or action against a live network is introduced here.
pub trait NetworkBackend {
    fn owner(&self) -> String;
    fn ready(&self) -> bool;
    fn active_connection(&self, device_path: &str) -> String;
    fn has_access_point(&self, path: &str) -> bool;
    fn has_device(&self, path: &str) -> bool;
    fn add_and_activate_connection(&self, device_path: &str, access_point_path: &str, secret: &str);
    fn ready_changed(&self) -> &Signal<()>;
    fn changed(&self) -> &Signal<()>;
}
fn flags_key(key: &str) -> String {
    if key.starts_with("wep-key") && key.len() == 8 {
        "wep-key-flags".into()
    } else {
        format!("{key}-flags")
    }
}
fn saved_by_agent(flags: u32) -> bool {
    flags & AGENT_OWNED != 0 && flags & NOT_SAVED == 0
}
fn string(setting: Option<&VariantMap>, key: &str) -> String {
    setting
        .and_then(|s| s.get(key))
        .and_then(|v| <&str>::try_from(v).ok())
        .unwrap_or_default()
        .into()
}
fn uint(setting: Option<&VariantMap>, key: &str) -> u32 {
    setting
        .and_then(|s| s.get(key))
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or_default()
}
fn string_map(setting: Option<&VariantMap>, key: &str) -> Secrets {
    setting
        .and_then(|s| s.get(key))
        .and_then(|v| v.try_clone().ok())
        .and_then(strings_from_variant)
        .unwrap_or_default()
}
fn strings(setting: Option<&VariantMap>, key: &str) -> Vec<String> {
    setting
        .and_then(|s| s.get(key))
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| Vec::<String>::try_from(v).ok())
        .unwrap_or_default()
}
fn reply_setting(setting: String, values: Secrets) -> Settings {
    [(
        setting,
        values
            .into_iter()
            .map(|(k, v)| (k, variant_string(v)))
            .collect(),
    )]
    .into()
}
fn reply_vpn(values: Secrets) -> Settings {
    let values = values.into_iter().filter(|(_, v)| !v.is_empty()).collect();
    [(
        "vpn".into(),
        [("secrets".into(), variant_map(values))].into(),
    )]
    .into()
}
type Answer = async_channel::Sender<AgentResult>;
#[derive(Default)]
struct Request {
    id: u64,
    answer: Option<Answer>,
    connection_path: String,
    setting_name: String,
    connection_name: String,
    uuid: String,
    identity: String,
    key: String,
    secret_flags: u32,
    kind: Kind,
    interactive: bool,
    retry: bool,
    no_errors: bool,
    fields: Vec<VpnSecretField>,
    vpn_service_type: String,
    hints: Vec<String>,
    vpn_data: Secrets,
    values: Secrets,
    server_message: String,
    device_path: String,
    access_point_path: String,
    device_active: String,
}
impl Request {
    fn from_connection(
        id: u64,
        answer: Answer,
        connection: Settings,
        connection_path: String,
        setting_name: String,
        hints: Vec<String>,
        flags: u32,
    ) -> Self {
        let cs = connection.get("connection");
        let mut r = Self {
            id,
            answer: Some(answer),
            connection_path,
            connection_name: string(cs, "id"),
            uuid: string(cs, "uuid"),
            interactive: flags & (ALLOW_INTERACTION | REQUEST_NEW) != 0,
            retry: flags & REQUEST_NEW != 0,
            no_errors: flags & NO_ERRORS != 0,
            setting_name,
            ..Default::default()
        };
        let s = connection.get(&r.setting_name);
        match r.setting_name.as_str() {
            "vpn" => {
                r.kind = Kind::VpnSecrets;
                r.vpn_data = string_map(s, "data");
                r.vpn_service_type = string(s, "service-type");
                r.fields = vpn_secret_fields(&r.vpn_service_type, &r.vpn_data, &hints);
                r.server_message = vpn_hint_message(&hints);
                r.hints = hints;
                r.values = string_map(s, "secrets");
            }
            WIRELESS_SECURITY => match string(s, "key-mgmt").as_str() {
                "wpa-psk" | "sae" | "wpa-none" => {
                    r.key = "psk".into();
                }
                "none" => {
                    r.kind = Kind::WepKey;
                    r.key = format!("wep-key{}", uint(s, "wep-tx-keyidx"));
                }
                "ieee8021x" if string(s, "auth-alg") == "leap" => {
                    r.kind = Kind::LeapPassword;
                    r.key = "leap-password".into();
                    r.identity = string(s, "leap-username");
                }
                _ => {}
            },
            IEEE8021X => {
                r.identity = string(s, "identity");
                if strings(s, "eap") == ["tls"] {
                    r.kind = Kind::PrivateKeyPassword;
                    r.key = "private-key-password".into();
                } else if !r.identity.is_empty() {
                    r.kind = Kind::EapPassword;
                    r.key = "password".into();
                }
            }
            _ => {}
        }
        r.secret_flags = uint(s, &flags_key(&r.key));
        r
    }
    fn same(&self, path: &str, setting: &str) -> bool {
        self.connection_path == path && self.setting_name == setting
    }
    fn settle(&self, result: AgentResult) {
        if let Some(answer) = &self.answer {
            let _ = answer.try_send(result);
        }
    }
    fn prompt(&self) -> Prompt {
        Prompt {
            id: self.id,
            connection_name: self.connection_name.clone(),
            kind: self.kind,
            identity: self.identity.clone(),
            retry: self.retry,
            fields: self
                .fields
                .iter()
                .map(|f| Field {
                    key: f.key.clone(),
                    label: f.label.clone(),
                    secret: f.secret,
                    value: self.values.get(&f.key).cloned().unwrap_or_default(),
                })
                .collect(),
            message: self.server_message.clone(),
        }
    }
}

struct WireAgent(LocalProxy<NetworkSecretAgent>);
#[zbus::interface(name = "org.freedesktop.NetworkManager.SecretAgent")]
impl WireAgent {
    #[zbus(name = "GetSecrets", out_args("result"))]
    async fn get_secrets(
        &self,
        #[zbus(header)] header: Header<'_>,
        connection: Settings,
        connectionPath: OwnedObjectPath,
        settingName: String,
        hints: Vec<String>,
        flags: u32,
    ) -> Result<Settings, AgentError> {
        let sender = sender(header);
        let response = self
            .0
            .call(move |agent| {
                agent.get_secrets(
                    &sender,
                    connection,
                    connectionPath.to_string(),
                    settingName,
                    hints,
                    flags,
                )
            })
            .await
            .ok_or_else(gone)??;
        response.recv().await.unwrap_or_else(|_| Err(gone()))
    }
    async fn cancel_get_secrets(
        &self,
        #[zbus(header)] header: Header<'_>,
        connectionPath: OwnedObjectPath,
        settingName: String,
    ) -> Result<(), AgentError> {
        let sender = sender(header);
        self.0
            .call(move |a| {
                a.check_sender(&sender)?;
                a.cancel_get_secrets(connectionPath.as_str(), &settingName);
                Ok(())
            })
            .await
            .ok_or_else(gone)?
    }
    async fn save_secrets(
        &self,
        #[zbus(header)] header: Header<'_>,
        connection: Settings,
        connectionPath: OwnedObjectPath,
    ) -> Result<(), AgentError> {
        let _ = connectionPath;
        let sender = sender(header);
        let r = self
            .0
            .call(move |a| {
                a.check_sender(&sender)?;
                Ok::<_, AgentError>(a.save_secrets(connection))
            })
            .await
            .ok_or_else(gone)??;
        r.recv().await.map_err(|_| gone())
    }
    async fn delete_secrets(
        &self,
        #[zbus(header)] header: Header<'_>,
        connection: Settings,
        connectionPath: OwnedObjectPath,
    ) -> Result<(), AgentError> {
        let _ = connectionPath;
        let sender = sender(header);
        let r = self
            .0
            .call(move |a| {
                a.check_sender(&sender)?;
                Ok::<_, AgentError>(a.delete_secrets(connection))
            })
            .await
            .ok_or_else(gone)??;
        r.recv().await.map_err(|_| gone())
    }
}
struct WirePrompt(LocalProxy<NetworkSecretAgent>);
#[zbus::interface(name = "org.cutefish.SecretAgent")]
impl WirePrompt {
    async fn connect_wireless(
        &self,
        devicePath: String,
        accessPointPath: String,
        name: String,
        wep: bool,
    ) -> zbus::fdo::Result<()> {
        self.0
            .call(move |a| a.connect_wireless(devicePath, accessPointPath, name, wep))
            .await
            .ok_or_else(|| zbus::fdo::Error::Failed("Secret agent unavailable".into()))
    }
}
pub struct NetworkSecretAgent {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    system: Option<Connection>,
    session: Option<Connection>,
    backend: Option<Rc<dyn NetworkBackend>>,
    store: Arc<SecretStore>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    agent_object: RefCell<Option<Object<WireAgent>>>,
    prompt_object: RefCell<Option<Object<WirePrompt>>>,
    prompt_name_owned: Cell<bool>,
    lookups: RefCell<BTreeMap<u64, Request>>,
    requests: RefCell<VecDeque<Request>>,
    jobs: RefCell<BTreeMap<u64, Slot>>,
    next_id: Cell<u64>,
    registration: Cell<u64>,
    registered: Cell<bool>,
    stopped: Cell<bool>,
    register_timer: Rc<Timer>,
    register_call: RefCell<Slot>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub request_changed: Signal<()>,
}
impl NetworkSecretAgent {
    pub fn new(
        ev: &Rc<EventLoop>,
        system: Option<Connection>,
        session: Option<Connection>,
        backend: Option<Rc<dyn NetworkBackend>>,
    ) -> Rc<Self> {
        let a = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ev: ev.clone(),
            system,
            session: session.clone(),
            backend,
            store: Arc::new(SecretStore::new(session)),
            endpoint: Default::default(),
            agent_object: Default::default(),
            prompt_object: Default::default(),
            prompt_name_owned: Cell::default(),
            lookups: Default::default(),
            requests: Default::default(),
            jobs: Default::default(),
            next_id: Cell::default(),
            registration: Cell::default(),
            registered: Cell::default(),
            stopped: Cell::default(),
            register_timer: Timer::new(ev),
            register_call: Default::default(),
            subscriptions: Default::default(),
            request_changed: Default::default(),
        });
        a.endpoint.replace(Some(LocalEndpoint::register(&a, ev)));
        a.register_timer.set_single_shot(true);
        if let Some(backend) = &a.backend {
            let weak = a.this.clone();
            a.subscriptions
                .borrow_mut()
                .push(backend.ready_changed().connect(move |_| {
                    if let Some(a) = weak.upgrade() {
                        a.ready_changed();
                    }
                }));
            let weak = a.this.clone();
            a.subscriptions
                .borrow_mut()
                .push(backend.changed().connect(move |_| {
                    if let Some(a) = weak.upgrade() {
                        a.dismiss_stale_prompts();
                    }
                }));
            a.export_agent();
            if backend.ready() {
                a.register_agent(0);
            }
        }
        a
    }
    fn local(&self) -> LocalProxy<Self> {
        self.endpoint.borrow().as_ref().unwrap().proxy()
    }
    fn next_id(&self) -> u64 {
        let id = self
            .next_id
            .get()
            .checked_add(1)
            .expect("request identity exhausted");
        self.next_id.set(id);
        id
    }
    fn export_agent(&self) -> bool {
        let Some(bus) = &self.system else {
            return false;
        };
        if self.agent_object.borrow().is_some() {
            return true;
        }
        let Ok(object) =
            async_io::block_on(Object::publish(bus, AGENT_PATH, WireAgent(self.local())))
        else {
            return false;
        };
        self.agent_object.replace(Some(object));
        true
    }
    /// Publish the same object for embedded/isolated peers; the production
    /// session's well-known name is acquired by register_service.
    pub fn export_prompt(&self) -> bool {
        if self.stopped.get() {
            return false;
        }
        let Some(bus) = &self.session else {
            return false;
        };
        if self.prompt_object.borrow().is_some() {
            return true;
        }
        let Ok(object) =
            async_io::block_on(Object::publish(bus, PROMPT_PATH, WirePrompt(self.local())))
        else {
            return false;
        };
        self.prompt_object.replace(Some(object));
        true
    }
    pub fn register_service(&self) -> bool {
        if self.stopped.get() {
            return false;
        }
        if self.prompt_name_owned.get() {
            return true;
        }
        if !self.export_prompt() {
            return false;
        }
        let Some(bus) = &self.session else {
            return false;
        };
        let flags = zbus::fdo::RequestNameFlags::DoNotQueue as u32;
        self.prompt_name_owned.set(
            async_io::block_on(bus.request_name_with_flags(PROMPT_SERVICE, flags)).unwrap_or(false),
        );
        self.prompt_name_owned.get()
    }
    pub fn registered(&self) -> bool {
        self.registered.get()
    }
    fn ready_changed(&self) {
        self.registered.set(false);
        self.registration
            .set(self.registration.get().wrapping_add(1));
        self.register_timer.stop();
        self.register_call.borrow_mut().reset();
        if self.backend.as_ref().is_some_and(|b| b.ready()) {
            self.register_agent(0);
            return;
        }
        let prompting = self.pending();
        // Do not cancel the independent keyring operation. Like the C++
        // SecretStore, let it settle and close its native session; the
        // removed request identity makes the completion a no-op.
        // Source owner disappeared; pending calls no longer have an NM peer.
        // Explicitly fail local waiters rather than leave a detached task.
        for (_, request) in self.lookups.take() {
            request.settle(Err(gone()));
        }
        for request in self.requests.take() {
            request.settle(Err(gone()));
        }
        if prompting {
            self.request_changed.emit(());
        }
    }
    fn register_agent(&self, attempt: u32) {
        let Some(bus) = &self.system else { return };
        let owner = self
            .backend
            .as_ref()
            .map_or_else(String::new, |b| b.owner());
        if owner.is_empty() {
            return;
        }
        let generation = self.registration.get();
        let proxy = bus.proxy(&owner, MANAGER_PATH, MANAGER_INTERFACE);
        let local = self.local();
        let call = bus.spawn(async move {
            let ok = proxy
                .call::<_, ()>("RegisterWithCapabilities", &(AGENT_IDENTIFIER, VPN_HINTS))
                .await
                .is_ok();
            local.post(move |a| {
                if a.registration.get() != generation {
                    return;
                }
                if ok {
                    a.registered.set(true);
                } else if attempt < 6 {
                    let weak = a.this.clone();
                    a.register_timer.on_timeout(move |_| {
                        if let Some(a) = weak
                            .upgrade()
                            .filter(|a| a.registration.get() == generation)
                        {
                            a.register_agent(attempt + 1);
                        }
                    });
                    let _ = a
                        .register_timer
                        .start_with(Duration::from_millis(100 << attempt));
                }
            });
        });
        drop(self.register_call.replace(call));
    }
    fn check_sender(&self, sender: &str) -> AgentResult<()> {
        if self.stopped.get() {
            return Err(gone());
        }
        let owner = self
            .backend
            .as_ref()
            .map_or_else(String::new, |b| b.owner());
        if owner.is_empty() || owner == sender {
            Ok(())
        } else {
            Err(AgentError::PermissionDenied(
                "Only NetworkManager may ask for secrets".into(),
            ))
        }
    }
    pub fn pending(&self) -> bool {
        !self.requests.borrow().is_empty()
    }
    pub fn prompt(&self) -> Option<Prompt> {
        self.requests.borrow().front().map(Request::prompt)
    }
    pub fn retranslate(&self) {
        for request in self.requests.borrow_mut().iter_mut() {
            if request.kind == Kind::VpnSecrets {
                request.fields =
                    vpn_secret_fields(&request.vpn_service_type, &request.vpn_data, &request.hints);
            }
        }
    }
    /// Native wire method and host unit tests share this request path.
    pub fn get_secrets(
        &self,
        sender: &str,
        connection: Settings,
        path: String,
        setting: String,
        hints: Vec<String>,
        flags: u32,
    ) -> AgentResult<async_channel::Receiver<AgentResult>> {
        self.check_sender(sender)?;
        let (answer, receive) = async_channel::bounded(1);
        let request = Request::from_connection(
            self.next_id(),
            answer,
            connection,
            path.clone(),
            setting.clone(),
            hints,
            flags,
        );
        let lookups: Vec<_> = self
            .lookups
            .borrow()
            .iter()
            .filter_map(|(id, r)| r.same(&path, &setting).then_some(*id))
            .collect();
        for id in lookups {
            if let Some(old) = self.lookups.borrow_mut().remove(&id) {
                old.settle(Err(AgentError::AgentCanceled(
                    "A newer request replaced it".into(),
                )));
            }
        }
        let old = self
            .requests
            .borrow()
            .iter()
            .position(|r| r.same(&path, &setting));
        if let Some(i) = old {
            let mut requests = self.requests.borrow_mut();
            let old = requests.remove(i).unwrap();
            old.settle(Err(AgentError::AgentCanceled(
                "A newer request replaced it".into(),
            )));
            if request.interactive && (!request.key.is_empty() || !request.fields.is_empty()) {
                requests.insert(i, request);
                drop(requests);
                if i == 0 {
                    self.request_changed.emit(());
                }
                return Ok(receive);
            }
            drop(requests);
            if i == 0 {
                self.request_changed.emit(());
            }
        }
        if request.kind == Kind::VpnSecrets && request.fields.is_empty() {
            request.settle(Ok(reply_vpn(request.values.clone())));
        } else if request.retry
            || request.uuid.is_empty()
            || (request.kind != Kind::VpnSecrets && request.secret_flags & NOT_SAVED != 0)
        {
            self.ask(request);
        } else {
            let id = request.id;
            let uuid = request.uuid.clone();
            let setting = request.setting_name.clone();
            self.lookups.borrow_mut().insert(id, request);
            let store = self.store.clone();
            if let Some(bus) = self.session.as_ref().or(self.system.as_ref()) {
                let local = self.local();
                let job = bus.spawn(async move {
                    let secrets = store.load(&uuid, &setting).await;
                    local.post(move |a| a.lookup_done(id, secrets));
                });
                self.jobs.borrow_mut().insert(id, job);
            } else {
                let weak = self.this.clone();
                self.ev.post(move |_| {
                    if let Some(a) = weak.upgrade() {
                        a.lookup_done(id, Secrets::new());
                    }
                });
            }
        }
        Ok(receive)
    }
    fn lookup_done(&self, id: u64, stored: Secrets) {
        self.jobs.borrow_mut().remove(&id);
        let request = self.lookups.borrow_mut().remove(&id);
        let Some(mut request) = request else {
            return;
        };
        if request.kind == Kind::VpnSecrets {
            for (key, value) in stored {
                let entry = request.values.entry(key).or_default();
                if entry.is_empty() {
                    *entry = value;
                }
            }
            let complete = request.fields.iter().all(|f| {
                string_flags(&request.vpn_data, &f.key) & NOT_SAVED == 0
                    && request.values.get(&f.key).is_some_and(|v| !v.is_empty())
            });
            if complete || !request.interactive {
                request.settle(Ok(reply_vpn(request.values.clone())));
            } else {
                self.ask(request);
            }
        } else {
            let complete =
                !stored.is_empty() && (request.key.is_empty() || stored.contains_key(&request.key));
            if complete || (!stored.is_empty() && !request.interactive) {
                request.settle(Ok(reply_setting(request.setting_name.clone(), stored)));
            } else {
                self.ask(request);
            }
        }
    }
    fn ask(&self, request: Request) {
        if !request.interactive
            || (request.key.is_empty()
                && request.fields.is_empty()
                && request.access_point_path.is_empty())
        {
            if request.no_errors {
                request.settle(Ok(
                    [(request.setting_name.clone(), VariantMap::new())].into()
                ));
            } else {
                request.settle(Err(AgentError::NoSecrets(format!(
                    "No {} secrets to offer",
                    request.setting_name
                ))));
            }
            return;
        }
        let mut requests = self.requests.borrow_mut();
        let first = requests.is_empty();
        requests.push_back(request);
        drop(requests);
        if first {
            self.request_changed.emit(());
        }
    }
    pub fn cancel_get_secrets(&self, path: &str, setting: &str) {
        let id = self
            .lookups
            .borrow()
            .iter()
            .find_map(|(id, r)| r.same(path, setting).then_some(*id));
        if let Some(id) = id {
            if let Some(r) = self.lookups.borrow_mut().remove(&id) {
                r.settle(Err(AgentError::AgentCanceled(
                    "Canceled by NetworkManager".into(),
                )));
            }
            return;
        }
        let i = self
            .requests
            .borrow()
            .iter()
            .position(|r| r.same(path, setting));
        if let Some(i) = i {
            let r = self.requests.borrow_mut().remove(i).unwrap();
            r.settle(Err(AgentError::AgentCanceled(
                "Canceled by NetworkManager".into(),
            )));
            if i == 0 {
                self.request_changed.emit(());
            }
        }
    }
    fn store_job(
        &self,
        work: impl Future<Output = ()> + Send + 'static,
        answer: Option<async_channel::Sender<()>>,
    ) {
        let id = self.next_id();
        if let Some(bus) = self.session.as_ref().or(self.system.as_ref()) {
            let local = self.local();
            let job = bus.spawn(async move {
                work.await;
                if let Some(answer) = answer {
                    let _ = answer.try_send(());
                }
                local.post(move |a| {
                    a.jobs.borrow_mut().remove(&id);
                });
            });
            self.jobs.borrow_mut().insert(id, job);
        } else {
            let weak = self.this.clone();
            self.ev.post(move |_| {
                if weak.upgrade().is_some() {
                    // No bus: the store has no I/O. Complete next loop turn.
                    async_io::block_on(work);
                    if let Some(answer) = answer {
                        let _ = answer.try_send(());
                    }
                }
            });
        }
    }
    pub fn save_secrets(&self, connection: Settings) -> async_channel::Receiver<()> {
        let (answer, receive) = async_channel::bounded(1);
        let uuid = string(connection.get("connection"), "uuid");
        let name = string(connection.get("connection"), "id");
        if uuid.is_empty() {
            let _ = answer.try_send(());
            return receive;
        }
        let mut entries = vec![];
        for (setting_name, setting) in &connection {
            if setting_name == "vpn" {
                let data = string_map(Some(setting), "data");
                for (key, value) in string_map(Some(setting), "secrets") {
                    if saved_by_agent(string_flags(&data, &key)) {
                        entries.push(Entry {
                            setting: setting_name.clone(),
                            key,
                            value,
                        });
                    }
                }
            } else {
                for (key, value) in setting {
                    if saved_by_agent(uint(Some(setting), &flags_key(key))) {
                        if let Ok(value) = <&str>::try_from(value) {
                            entries.push(Entry {
                                setting: setting_name.clone(),
                                key: key.clone(),
                                value: value.into(),
                            });
                        }
                    }
                }
            }
        }
        let store = self.store.clone();
        self.store_job(
            async move {
                store.replace(&uuid, &name, &entries).await;
            },
            Some(answer),
        );
        receive
    }
    pub fn delete_secrets(&self, connection: Settings) -> async_channel::Receiver<()> {
        let (answer, receive) = async_channel::bounded(1);
        let uuid = string(connection.get("connection"), "uuid");
        if uuid.is_empty() {
            let _ = answer.try_send(());
            return receive;
        }
        let store = self.store.clone();
        self.store_job(
            async move {
                store.remove(&uuid).await;
            },
            Some(answer),
        );
        receive
    }
    pub fn connect_wireless(
        &self,
        device_path: String,
        access_point_path: String,
        name: String,
        wep: bool,
    ) {
        if self.stopped.get() {
            return;
        }
        if self
            .requests
            .borrow()
            .front()
            .is_some_and(|r| r.access_point_path == access_point_path)
        {
            return;
        }
        let mut requests = self.requests.borrow_mut();
        requests.retain(|r| {
            if r.access_point_path.is_empty() {
                if !matches!(r.setting_name.as_str(), WIRELESS_SECURITY | IEEE8021X) {
                    return true;
                }
                r.settle(Err(AgentError::UserCanceled(
                    "Another network was chosen".into(),
                )));
            }
            false
        });
        let device_active = self
            .backend
            .as_ref()
            .map_or_else(String::new, |b| b.active_connection(&device_path));
        requests.push_front(Request {
            id: self.next_id(),
            connection_name: name,
            kind: if wep { Kind::WepKey } else { Kind::WpaPassword },
            interactive: true,
            device_path,
            access_point_path,
            device_active,
            ..Default::default()
        });
        drop(requests);
        self.request_changed.emit(());
    }
    pub fn respond(&self, secret: String) {
        let request = self.requests.borrow_mut().pop_front();
        let Some(request) = request else {
            return;
        };
        if !request.access_point_path.is_empty() {
            if let Some(b) = &self.backend {
                b.add_and_activate_connection(
                    &request.device_path,
                    &request.access_point_path,
                    &secret,
                );
            }
        } else {
            request.settle(Ok(reply_setting(
                request.setting_name.clone(),
                [(request.key.clone(), secret.clone())].into(),
            )));
            if !request.uuid.is_empty() && saved_by_agent(request.secret_flags) {
                let store = self.store.clone();
                self.store_job(
                    async move {
                        store
                            .save(
                                &request.uuid,
                                &request.connection_name,
                                &request.setting_name,
                                &request.key,
                                &secret,
                            )
                            .await;
                    },
                    None,
                );
            }
        }
        self.request_changed.emit(());
    }
    pub fn respond_fields(&self, values: Secrets) {
        if self
            .requests
            .borrow()
            .front()
            .is_none_or(|r| r.kind != Kind::VpnSecrets)
        {
            return;
        }
        let mut request = self.requests.borrow_mut().pop_front().unwrap();
        request.values.extend(values.clone());
        request.settle(Ok(reply_vpn(request.values.clone())));
        for field in request.fields {
            if let Some(value) = values.get(&field.key).filter(|v| !v.is_empty())
                && !request.uuid.is_empty()
                && saved_by_agent(string_flags(&request.vpn_data, &field.key))
            {
                let (store, uuid, name, value, key) = (
                    self.store.clone(),
                    request.uuid.clone(),
                    request.connection_name.clone(),
                    value.clone(),
                    field.key,
                );
                self.store_job(
                    async move {
                        store.save(&uuid, &name, "vpn", &key, &value).await;
                    },
                    None,
                );
            }
        }
        self.request_changed.emit(());
    }
    pub fn cancel(&self) {
        let request = self.requests.borrow_mut().pop_front();
        if let Some(r) = request {
            if r.access_point_path.is_empty() {
                r.settle(Err(AgentError::UserCanceled("Canceled by the user".into())));
            }
            self.request_changed.emit(());
        }
    }
    fn dismiss_stale_prompts(&self) {
        let Some(b) = &self.backend else {
            return;
        };
        if !b.ready() {
            return;
        }
        let mut requests = self.requests.borrow_mut();
        let before = requests.front().map(|r| r.id);
        requests.retain(|r| {
            if r.access_point_path.is_empty() {
                return true;
            }
            if b.has_access_point(&r.access_point_path) && b.has_device(&r.device_path) {
                let active = b.active_connection(&r.device_path);
                return active.is_empty() || active == r.device_active;
            }
            false
        });
        let changed = before != requests.front().map(|r| r.id);
        drop(requests);
        if changed {
            self.request_changed.emit(());
        }
    }
}
impl NetworkSecretAgent {
    pub fn shutdown(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.subscriptions.borrow_mut().clear();
        self.register_timer.stop();
        self.register_call.borrow_mut().reset();
        for (_, r) in self.lookups.take() {
            r.settle(Err(gone()));
        }
        for r in self.requests.take() {
            r.settle(Err(gone()));
        }
        self.jobs.borrow_mut().clear();
        if self.registered.get()
            && let (Some(bus), Some(backend)) = (&self.system, &self.backend)
        {
            let owner = backend.owner();
            if !owner.is_empty() {
                let proxy = bus.proxy(&owner, MANAGER_PATH, MANAGER_INTERFACE);
                bus.native()
                    .executor()
                    .spawn(
                        async move {
                            let _ = proxy.send("Unregister", &()).await;
                        },
                        "lawn-secret-unregister",
                    )
                    .detach();
            }
        }
        if self.prompt_name_owned.get()
            && let Some(bus) = &self.session
        {
            let bus = bus.clone();
            bus.clone()
                .native()
                .executor()
                .spawn(
                    async move {
                        let _ = bus.release_name(PROMPT_SERVICE).await;
                    },
                    "lawn-secret-name-release",
                )
                .detach();
        }
        self.agent_object.borrow_mut().take();
        self.prompt_object.borrow_mut().take();
        self.registered.set(false);
        self.prompt_name_owned.set(false);
    }
}

impl Drop for NetworkSecretAgent {
    fn drop(&mut self) {
        self.shutdown();
    }
}
