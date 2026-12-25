// SPDX-License-Identifier: BSD-3-Clause
//! Read-only adapter to the same PowerProfiles D-Bus contract as Lawn
//! Framework. No policy-setting calls, polling, or new compositor thread
//! blocking on D-Bus. Missing owner/field, degraded performance and
//! transport or subscription loss all leave the PEAK gate closed.
use super::AmdgpuBoost;
use crate::ipc::local_dispatch::LocalEndpoint;
use futures_lite::{StreamExt, future};
use lawn_toolkit::base::{
    dbus::{Bus, Connection, MatchRule, Reply},
    dbus_types::VariantMap,
    event_loop::EventLoop,
};
use std::{
    future::Future,
    io,
    rc::Rc,
    thread::{self, JoinHandle},
    time::Duration,
};

const SERVICE: &str = "org.freedesktop.UPower.PowerProfiles";
const PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
const DBUS: &str = "org.freedesktop.DBus";
const DBUS_PATH: &str = "/org/freedesktop/DBus";
const PROPS: &str = "org.freedesktop.DBus.Properties";

fn permits(props: &VariantMap) -> bool {
    let string = |key| -> Option<String> { props.get(key)?.try_clone().ok()?.try_into().ok() };
    string("ActiveProfile").as_deref() == Some("performance")
        && string("PerformanceDegraded").as_deref() == Some("")
}

type OwnerMessage = Option<zbus::Result<zbus::Message>>;
enum OwnerOr<T> {
    Changed(OwnerMessage),
    Work(T),
}
/// Prioritize a queued NameOwnerChanged over a stale reply from the old
/// unique owner. The single coroutine serializes all profile observations.
async fn during_owner<T>(
    owners: &mut zbus::MessageStream,
    work: impl Future<Output = T>,
) -> OwnerOr<T> {
    future::or(async { OwnerOr::Changed(owners.next().await) }, async {
        OwnerOr::Work(work.await)
    })
    .await
}

fn owner_signal(msg: OwnerMessage) -> Result<Option<String>, ()> {
    let msg = msg.ok_or(())?.map_err(|_| ())?;
    let (name, _, owner): (String, String, String) = msg.body().deserialize().map_err(|_| ())?;
    if name != SERVICE {
        return Err(());
    }
    if owner.is_empty() {
        Ok(None)
    } else if owner.starts_with(':') {
        Ok(Some(owner))
    } else {
        Err(())
    }
}

fn relevant_property(msg: &zbus::Message) -> Result<bool, ()> {
    let (interface, props, invalid): (String, VariantMap, Vec<String>) =
        msg.body().deserialize().map_err(|_| ())?;
    Ok(interface == SERVICE
        && ["ActiveProfile", "PerformanceDegraded"]
            .into_iter()
            .any(|key| props.contains_key(key) || invalid.iter().any(|name| name == key)))
}

async fn observe(mut report: impl FnMut(bool)) -> Result<(), ()> {
    let bus = Connection::open(Bus::System).await.map_err(|_| ())?;
    let mut owners = bus
        .subscribe(&MatchRule {
            sender: DBUS.into(),
            path: DBUS_PATH.into(),
            interface: DBUS.into(),
            member: "NameOwnerChanged".into(),
            arg0: SERVICE.into(),
            ..Default::default()
        })
        .await
        .map_err(|_| ())?;
    let mut control = bus.proxy(DBUS, DBUS_PATH, DBUS);
    control.set_timeout(Duration::from_secs(2));
    let mut owner = match during_owner(
        &mut owners,
        control.call::<_, String>("GetNameOwner", &(SERVICE,)),
    )
    .await
    {
        OwnerOr::Changed(msg) => owner_signal(msg)?,
        OwnerOr::Work(result) => result.ok().filter(|s| s.starts_with(':')),
    };

    'owner: loop {
        report(false);
        let Some(unique) = owner.take() else {
            owner = owner_signal(owners.next().await)?;
            continue;
        };
        // Avoid stale responses from a replaced well-known bus name.
        let properties = bus.proxy(&unique, PATH, PROPS);
        let mut service = bus.proxy(&unique, PATH, SERVICE);
        service.set_timeout(Duration::from_secs(2));
        let mut changes =
            match during_owner(&mut owners, properties.signals(Some("PropertiesChanged"))).await {
                OwnerOr::Changed(msg) => {
                    owner = owner_signal(msg)?;
                    continue 'owner;
                }
                OwnerOr::Work(stream) => stream.map_err(|_| ())?,
            };
        loop {
            enum Read {
                Change(Option<zbus::Message>),
                Snapshot(Reply<VariantMap>),
            }
            // Subscribe before GetAll; drop an obsolete in-flight snapshot
            // if relevant owner/property signals arrive before its reply.
            let read = future::or(async { Read::Change(changes.next().await) }, async {
                Read::Snapshot(service.get_all().await)
            });
            match during_owner(&mut owners, read).await {
                OwnerOr::Changed(msg) => {
                    owner = owner_signal(msg)?;
                    continue 'owner;
                }
                OwnerOr::Work(Read::Change(Some(msg))) => {
                    let _ = relevant_property(&msg)?;
                    report(false);
                    continue;
                }
                OwnerOr::Work(Read::Change(None)) => return Err(()),
                OwnerOr::Work(Read::Snapshot(snapshot)) => {
                    report(snapshot.as_ref().is_ok_and(permits));
                }
            }

            // A profile value never survives invalidation, loss of owner, or
            // the end of either D-Bus signal stream.
            loop {
                match during_owner(&mut owners, changes.next()).await {
                    OwnerOr::Changed(msg) => {
                        owner = owner_signal(msg)?;
                        continue 'owner;
                    }
                    OwnerOr::Work(Some(msg)) if relevant_property(&msg)? => {
                        report(false);
                        break;
                    }
                    OwnerOr::Work(Some(_)) => {}
                    OwnerOr::Work(None) => return Err(()),
                }
            }
        }
    }
}

pub(super) struct ProfileMonitor {
    endpoint: Option<LocalEndpoint<AmdgpuBoost>>,
    cancel: async_channel::Sender<()>,
    worker: Option<JoinHandle<()>>,
}
impl ProfileMonitor {
    pub(super) fn start(boost: &Rc<AmdgpuBoost>, ev: &EventLoop) -> io::Result<Self> {
        let endpoint = LocalEndpoint::register(boost, ev);
        let target = endpoint.proxy();
        let (cancel, receive) = async_channel::bounded(1);
        let worker = thread::Builder::new()
            .name("lawn-power-profile".into())
            .spawn(move || {
                let revoked = target.clone();
                let mut prior = false;
                async_io::block_on(future::or(
                    async {
                        let _ = receive.recv().await;
                    },
                    async {
                        let _ = observe(move |permitted| {
                            if prior != permitted {
                                prior = permitted;
                                target.post(move |boost| boost.set_performance_profile(permitted));
                            }
                        })
                        .await;
                        revoked.post(|boost| boost.set_performance_profile(false));
                    },
                ));
            })?;
        Ok(Self {
            endpoint: Some(endpoint),
            cancel,
            worker: Some(worker),
        })
    }
}
impl Drop for ProfileMonitor {
    fn drop(&mut self) {
        // Remove endpoint before crossing the worker boundary. In-flight
        // posted callbacks no longer have an object to authorize.
        self.endpoint.take();
        self.cancel.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lawn_toolkit::base::dbus::zvariant::Str;

    #[test]
    fn only_known_explicit_non_degraded_performance_permits_peak() {
        let mut props = VariantMap::new();
        assert!(!permits(&props));
        props.insert("ActiveProfile".into(), Str::from("performance").into());
        assert!(!permits(&props));
        props.insert("PerformanceDegraded".into(), Str::from("").into());
        assert!(permits(&props));
        for profile in ["power-saver", "balanced", "unknown", ""] {
            props.insert("ActiveProfile".into(), Str::from(profile).into());
            assert!(!permits(&props));
        }
        props.insert("ActiveProfile".into(), Str::from("performance").into());
        props.insert(
            "PerformanceDegraded".into(),
            Str::from("high-operating-temperature").into(),
        );
        assert!(!permits(&props));
        props.insert("PerformanceDegraded".into(), true.into());
        assert!(!permits(&props));
    }
}
