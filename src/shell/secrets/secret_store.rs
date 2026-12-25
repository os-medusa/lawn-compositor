// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source shell/secrets/secret_store.cpp. Only an explicit, caller-provided
// session connection is used; no automatic discovery or keyring fallback.
use futures_lite::{StreamExt, future};
use futures_util::stream::FuturesUnordered;
use lawn_toolkit::base::{
    dbus::{Connection, MatchRule, Proxy},
    dbus_types::{OwnedObjectPath, Value, Variant, VariantMap},
};
use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};

const SERVICE: &str = "org.freedesktop.secrets";
const SERVICE_PATH: &str = "/org/freedesktop/secrets";
const SERVICE_INTERFACE: &str = "org.freedesktop.Secret.Service";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const ITEM: &str = "org.freedesktop.Secret.Item";
const PROMPT: &str = "org.freedesktop.Secret.Prompt";
const SESSION: &str = "org.freedesktop.Secret.Session";
const NO_PROMPT: &str = "/";
const PROMPT_TIMEOUT: Duration = Duration::from_secs(600);
type Paths = Vec<OwnedObjectPath>;
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);
pub type Secrets = BTreeMap<String, String>;
pub struct Entry {
    pub setting: String,
    pub key: String,
    pub value: String,
}
pub struct SecretStore {
    bus: Option<Connection>,
    prompt_timeout: Duration,
}
pub(crate) fn variant_string(value: impl Into<String>) -> Variant {
    Value::from(value.into())
        .try_to_owned()
        .expect("owned D-Bus string")
}
pub(crate) fn variant_map(values: Secrets) -> Variant {
    Value::from(values.into_iter().collect::<HashMap<_, _>>())
        .try_to_owned()
        .expect("owned D-Bus a{ss}")
}
pub(crate) fn strings_from_variant(value: Variant) -> Option<Secrets> {
    Some(
        HashMap::<String, String>::try_from(value)
            .ok()?
            .into_iter()
            .collect(),
    )
}
impl SecretStore {
    pub fn new(bus: Option<Connection>) -> Self {
        Self {
            bus,
            prompt_timeout: PROMPT_TIMEOUT,
        }
    }
    /// Source timeout is 10 minutes; shorter deadlines allowed for isolated
    /// transport tests, not a different production policy.
    pub fn with_prompt_timeout(bus: Option<Connection>, prompt_timeout: Duration) -> Self {
        Self {
            bus,
            prompt_timeout,
        }
    }
    fn proxy(&self, path: &str, interface: &str) -> Proxy {
        Proxy::new(self.bus.clone(), SERVICE, path, interface)
    }
    fn service(&self) -> Proxy {
        self.proxy(SERVICE_PATH, SERVICE_INTERFACE)
    }
    async fn open_session(&self) -> Option<OwnedObjectPath> {
        if self.bus.is_none() {
            // Source null bus always completes on a later turn.
            future::yield_now().await;
            return None;
        }
        self.service()
            .call::<_, (Variant, OwnedObjectPath)>("OpenSession", &("plain", variant_string("")))
            .await
            .ok()
            .map(|(_, path)| path)
    }
    async fn close_session(&self, session: &OwnedObjectPath) {
        let _: Result<(), _> = self
            .proxy(session.as_str(), SESSION)
            .call("Close", &())
            .await;
    }
    async fn prompt(&self, path: &OwnedObjectPath) -> Paths {
        let Some(bus) = &self.bus else {
            return vec![];
        };
        let proxy = self.proxy(path.as_str(), PROMPT);
        // Include subscription in the deadline. On a real bus, zbus filters
        // signals against the well-known name's unique owner. On an explicit
        // point-to-point transport there is only the authenticated peer, and
        // there is no message-bus GetNameOwner method to call.
        future::or(
            async {
                if bus.native().is_bus() {
                    let Ok(signals) = proxy.signals(Some("Completed")).await else {
                        return vec![];
                    };
                    Self::wait_prompt(&proxy, signals).await
                } else {
                    let Ok(signals) = bus
                        .subscribe(&MatchRule {
                            path: path.to_string(),
                            interface: PROMPT.into(),
                            member: "Completed".into(),
                            ..Default::default()
                        })
                        .await
                    else {
                        return vec![];
                    };
                    Self::wait_prompt(&proxy, signals.filter_map(Result::ok)).await
                }
            },
            async {
                async_io::Timer::after(self.prompt_timeout).await;
                vec![]
            },
        )
        .await
    }
    async fn wait_prompt(
        proxy: &Proxy,
        mut signals: impl futures_lite::Stream<Item = zbus::Message> + Unpin,
    ) -> Paths {
        // Subscribe before calling Prompt, since completion may be emitted
        // even before the method reply. A failed call counts as dismissed.
        let answer = async {
            let Some(message) = signals.next().await else {
                return vec![];
            };
            let Ok((dismissed, value)) = message.body().deserialize::<(bool, Variant)>() else {
                return vec![];
            };
            if dismissed {
                vec![]
            } else {
                Paths::try_from(value).unwrap_or_default()
            }
        };
        let call = async {
            if proxy.call::<_, ()>("Prompt", &("",)).await.is_err() {
                return vec![];
            }
            future::pending::<Paths>().await
        };
        future::or(answer, call).await
    }
    async fn unlock(&self, objects: Paths) -> Paths {
        if objects.is_empty() {
            return vec![];
        }
        let Ok((mut unlocked, prompt)) = self
            .service()
            .call::<_, (Paths, OwnedObjectPath)>("Unlock", &(objects,))
            .await
        else {
            return vec![];
        };
        if prompt.as_str() != NO_PROMPT {
            unlocked.extend(self.prompt(&prompt).await);
        }
        unlocked
    }
    async fn search(&self, attributes: Secrets) -> Paths {
        if self.bus.is_none() {
            future::yield_now().await;
            return vec![];
        }
        let Ok((mut unlocked, locked)) = self
            .service()
            .call::<_, (Paths, Paths)>("SearchItems", &(attributes,))
            .await
        else {
            return vec![];
        };
        unlocked.extend(self.unlock(locked).await);
        unlocked
    }
    /// Load all matching items concurrently and settle after the last result.
    pub async fn load(&self, uuid: &str, setting: &str) -> Secrets {
        let Some(session) = self.open_session().await else {
            return Secrets::new();
        };
        let items = self
            .search(
                [
                    ("connection-uuid".into(), uuid.into()),
                    ("setting-name".into(), setting.into()),
                ]
                .into(),
            )
            .await;
        let mut pending = FuturesUnordered::new();
        for item in items {
            let session = session.clone();
            pending.push(async move {
                let proxy = self.proxy(item.as_str(), ITEM);
                let attributes =
                    strings_from_variant(proxy.get_property("Attributes").await.ok()?)?;
                let key = attributes.get("setting-key")?.clone();
                if key.is_empty() {
                    return None;
                }
                let (_, _, bytes, _): Secret = proxy.call("GetSecret", &(session,)).await.ok()?;
                // D-Bus text secrets are UTF-8; do not silently replace
                // invalid bytes with a different password.
                Some((key, String::from_utf8(bytes).ok()?))
            });
        }
        let mut secrets = Secrets::new();
        while let Some(entry) = pending.next().await {
            if let Some((key, value)) = entry {
                secrets.insert(key, value);
            }
        }
        drop(pending);
        self.close_session(&session).await;
        secrets
    }
    pub async fn save(&self, uuid: &str, name: &str, setting: &str, key: &str, value: &str) {
        let Some(session) = self.open_session().await else {
            return;
        };
        // Always close the native session, including all early error branches.
        self.save_in_session(&session, uuid, name, setting, key, value)
            .await;
        self.close_session(&session).await;
    }
    async fn save_in_session(
        &self,
        session: &OwnedObjectPath,
        uuid: &str,
        name: &str,
        setting: &str,
        key: &str,
        value: &str,
    ) {
        let Ok(collection) = self
            .service()
            .call::<_, OwnedObjectPath>("ReadAlias", &("default",))
            .await
        else {
            return;
        };
        if collection.as_str() == NO_PROMPT
            || self.unlock(vec![collection.clone()]).await.is_empty()
        {
            return;
        }
        let attributes: Secrets = [
            (
                "xdg:schema".into(),
                "org.freedesktop.NetworkManager.Connection".into(),
            ),
            ("connection-uuid".into(), uuid.into()),
            ("setting-name".into(), setting.into()),
            ("setting-key".into(), key.into()),
        ]
        .into();
        let label = format!("Network secret for {name}/{setting}/{key}");
        let properties: VariantMap = [
            (
                "org.freedesktop.Secret.Item.Label".into(),
                variant_string(label),
            ),
            (
                "org.freedesktop.Secret.Item.Attributes".into(),
                variant_map(attributes),
            ),
        ]
        .into();
        let secret: Secret = (
            session.clone(),
            vec![],
            value.as_bytes().to_vec(),
            "text/plain".into(),
        );
        if let Ok((_, prompt)) = self
            .proxy(collection.as_str(), COLLECTION)
            .call::<_, (OwnedObjectPath, OwnedObjectPath)>(
                "CreateItem",
                &(properties, secret, true),
            )
            .await
        {
            if prompt.as_str() != NO_PROMPT {
                self.prompt(&prompt).await;
            }
        }
    }
    pub async fn replace(&self, uuid: &str, name: &str, entries: &[Entry]) {
        // Old keys are removed before any new key is saved.
        self.remove(uuid).await;
        let mut pending = FuturesUnordered::new();
        for entry in entries {
            pending.push(self.save(uuid, name, &entry.setting, &entry.key, &entry.value));
        }
        while pending.next().await.is_some() {}
    }
    pub async fn remove(&self, uuid: &str) {
        let items = self
            .search([("connection-uuid".into(), uuid.into())].into())
            .await;
        let mut pending = FuturesUnordered::new();
        for item in items {
            pending.push(async move {
                if let Ok(prompt) = self
                    .proxy(item.as_str(), ITEM)
                    .call::<_, OwnedObjectPath>("Delete", &())
                    .await
                {
                    if prompt.as_str() != NO_PROMPT {
                        self.prompt(&prompt).await;
                    }
                }
            });
        }
        while pending.next().await.is_some() {}
    }
}
