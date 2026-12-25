// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! PermissionConsent source boundary only. Returns a one-shot decision to the
//! caller; does not create a Control, inject input, expose desktop data, or
//! register any computer-control interface.
use super::remembered_apps::{AgentApplication, ProcessIdentity, RememberedApps};
use crate::ipc::local_dispatch::LocalEndpoint;
use lawn_toolkit::base::{
    dbus::{Connection, Slot},
    dbus_types::{Value, Variant, VariantMap},
    event_loop::EventLoop,
    uuid::Uuid,
};
use std::{cell::RefCell, rc::Rc, time::Duration};
pub const SERVICE: &str = "org.cutefish.Services";
pub const PATH: &str = "/org/cutefish/Services/Permissions";
pub const INTERFACE: &str = "org.cutefish.Services.Permissions";
const DAEMON_PATH: &str = "/org/freedesktop/DBus";
const DAEMON_INTERFACE: &str = "org.freedesktop.DBus";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsentResult {
    Allowed,
    Denied,
    Unavailable,
}
type Answer = Box<dyn FnOnce(ConsentResult)>;
type DialogCheck = Rc<dyn Fn(i64) -> bool>;
struct Request {
    answer: RefCell<Option<Answer>>,
    owner: RefCell<Option<String>>,
    token: String,
    agent_name: String,
    app_id: String,
    application: Option<AgentApplication>,
    remembered: Option<Rc<RememberedApps>>,
    shows_system_dialogs: DialogCheck,
    bus: Option<Connection>,
    task: RefCell<Option<Slot>>,
    endpoint: RefCell<Option<LocalEndpoint<Request>>>,
}
impl Request {
    fn finish(&self, result: ConsentResult) {
        let callback = self.answer.take();
        if let Some(callback) = callback {
            callback(result);
        }
    }
    fn has_answer(&self) -> bool {
        self.answer.borrow().is_some()
    }
    fn validate_owner(&self, owner: String, pid: u32) -> bool {
        if !self.has_answer()
            || pid == 0
            || !owner.starts_with(':')
            || !self.shows_system_dialogs.as_ref()(i64::from(pid))
        {
            return false;
        }
        self.owner.replace(Some(owner));
        true
    }
    fn prompt_reply(&self, result: Option<(u32, VariantMap)>) {
        if !self.has_answer() {
            return;
        }
        match result {
            Some((0, results)) => {
                if let (Some(app), Some(remembered)) = (&self.application, &self.remembered)
                    && results.get("remember").and_then(|v| bool::try_from(v).ok()) == Some(true)
                {
                    remembered.remember(app, &self.agent_name, &self.app_id);
                }
                self.finish(ConsentResult::Allowed);
            }
            Some((1, _)) => self.finish(ConsentResult::Denied),
            _ => self.finish(ConsentResult::Unavailable),
        }
    }
    fn cancel(&self) {
        let pending = self.answer.take().is_some();
        self.task.take();
        self.endpoint.take();
        if !pending {
            return;
        }
        if let (Some(owner), Some(bus)) = (self.owner.borrow().clone(), self.bus.clone()) {
            let proxy = bus.proxy(&owner, PATH, INTERFACE);
            let token = self.token.clone();
            // The source sends Dismiss to the *unique owner* that was checked.
            bus.native()
                .executor()
                .spawn(
                    async move {
                        let _ = proxy.send("Dismiss", &(&token,)).await;
                    },
                    "lawn-consent-dismiss",
                )
                .detach();
        }
    }
}
/// The question remains live while this token is retained. Cancel suppresses
/// any late reply and withdraws a prompted question from the validated owner.
#[must_use = "dropping the request withdraws a still-pending question"]
pub struct ConsentRequest {
    request: Rc<Request>,
}
impl ConsentRequest {
    pub fn cancel(&self) {
        self.request.cancel();
    }
    pub fn pending(&self) -> bool {
        self.request.has_answer()
    }
}
impl Drop for ConsentRequest {
    fn drop(&mut self) {
        self.cancel();
    }
}
pub struct PermissionConsent {
    ev: Rc<EventLoop>,
    shows_system_dialogs: DialogCheck,
    remembered: Option<Rc<RememberedApps>>,
    identity: Option<Rc<ProcessIdentity>>,
    bus: Option<Connection>,
    authority: String,
}
impl PermissionConsent {
    /// A verified native host may provide its connection and process identity
    /// provider. This component never opens the ambient session bus itself.
    pub fn new(
        ev: &Rc<EventLoop>,
        shows_system_dialogs: DialogCheck,
        remembered: Option<Rc<RememberedApps>>,
        identity: Option<Rc<ProcessIdentity>>,
        bus: Option<Connection>,
    ) -> Self {
        Self {
            ev: ev.clone(),
            shows_system_dialogs,
            remembered,
            identity,
            bus,
            authority: DAEMON_INTERFACE.into(),
        }
    }
    pub fn ask(
        &self,
        agent_name: &str,
        pid: i64,
        app_id: &str,
        answer: impl FnOnce(ConsentResult) + 'static,
    ) -> ConsentRequest {
        let application = if self.remembered.is_some() {
            self.identity
                .as_ref()
                .and_then(|identity| identity.application_of(pid))
        } else {
            None
        };
        let req = Rc::new(Request {
            answer: RefCell::new(Some(Box::new(answer))),
            owner: Default::default(),
            token: Uuid::generate().to_string(),
            agent_name: agent_name.into(),
            app_id: app_id.into(),
            application,
            remembered: self.remembered.clone(),
            shows_system_dialogs: self.shows_system_dialogs.clone(),
            bus: self.bus.clone(),
            task: Default::default(),
            endpoint: Default::default(),
        });
        let handle = ConsentRequest {
            request: req.clone(),
        };
        if let (Some(app), Some(remembered)) = (&req.application, &self.remembered)
            && remembered.allows(app)
        {
            req.finish(ConsentResult::Allowed);
            return handle;
        }
        let Some(bus) = self.bus.clone() else {
            req.finish(ConsentResult::Unavailable);
            return handle;
        };
        let endpoint = LocalEndpoint::register(&req, &self.ev);
        let local = endpoint.proxy();
        req.endpoint.replace(Some(endpoint));
        let token = req.token.clone();
        let agent = req.agent_name.clone();
        let app_id = req.app_id.clone();
        let rememberable = req.application.is_some();
        let driver = bus.proxy(&self.authority, DAEMON_PATH, DAEMON_INTERFACE);
        let conn = bus.clone();
        let task = bus.spawn(async move {
            let owner: Option<String> = driver
                .call::<_, String>("GetNameOwner", &(SERVICE,))
                .await
                .ok()
                .filter(|name| name.starts_with(':'));
            let Some(owner) = owner else {
                local.post(|req| req.finish(ConsentResult::Unavailable));
                return;
            };
            let pid = driver
                .call::<_, u32>("GetConnectionUnixProcessID", &(&owner,))
                .await
                .ok();
            let Some(pid) = pid else {
                local.post(|req| req.finish(ConsentResult::Unavailable));
                return;
            };
            let owner_for_check = owner.clone();
            if local
                .call(move |req| req.validate_owner(owner_for_check, pid))
                .await
                != Some(true)
            {
                local.post(|req| req.finish(ConsentResult::Unavailable));
                return;
            }
            // A unique name is never reused; the process checked above is the
            // one that receives Prompt and supplies the decision.
            let mut prompt = conn.proxy(&owner, PATH, INTERFACE);
            prompt.set_timeout(Duration::from_millis(i32::MAX as u64));
            let mut values = VariantMap::new();
            let Ok(agent) = Variant::try_from(Value::from(agent)) else {
                local.post(|req| req.finish(ConsentResult::Unavailable));
                return;
            };
            values.insert("agent_name".into(), agent);
            values.insert("rememberable".into(), Variant::from(rememberable));
            let reply = prompt
                .call::<_, (u32, VariantMap)>(
                    "Prompt",
                    &(token, "computer-control", app_id, String::new(), values),
                )
                .await
                .ok();
            local.post(move |req| req.prompt_reply(reply));
        });
        req.task.replace(Some(task));
        handle
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        fs,
        os::unix::fs::symlink,
        path::PathBuf,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicU32, Ordering},
        },
        thread,
        time::Instant,
    };
    use zbus::{
        Guid,
        connection::{Builder, socket::Channel},
    };
    #[derive(Default)]
    struct Trace {
        owner: Mutex<String>,
        pid: AtomicU32,
        prompted: Mutex<Vec<(String, String, String, String, bool)>>,
        dismissed: Mutex<Vec<String>>,
        decide: AtomicBool,
        result: AtomicU32,
        remember: AtomicBool,
    }
    struct Daemon(Arc<Trace>);
    #[zbus::interface(name = "org.freedesktop.DBus")]
    impl Daemon {
        #[zbus(name = "GetNameOwner")]
        fn get_owner(&self, name: &str) -> String {
            assert_eq!(name, SERVICE);
            self.0.owner.lock().unwrap().clone()
        }
        #[zbus(name = "GetConnectionUnixProcessID")]
        fn get_pid(&self, owner: &str) -> u32 {
            assert_eq!(owner, self.0.owner.lock().unwrap().as_str());
            self.0.pid.load(Ordering::Relaxed)
        }
    }
    struct Dialogs(Arc<Trace>);
    #[zbus::interface(name = "org.cutefish.Services.Permissions")]
    impl Dialogs {
        #[zbus(name = "Prompt")]
        async fn prompt(
            &self,
            token: String,
            capability: String,
            app_id: String,
            detail: String,
            values: VariantMap,
        ) -> (u32, VariantMap) {
            let name = values
                .get("agent_name")
                .and_then(|v| <&str>::try_from(v).ok())
                .unwrap()
                .to_owned();
            let rememberable = values
                .get("rememberable")
                .and_then(|v| bool::try_from(v).ok())
                .unwrap();
            assert_eq!(capability, "computer-control");
            assert!(detail.is_empty());
            self.0
                .prompted
                .lock()
                .unwrap()
                .push((token, capability, app_id, name, rememberable));
            while !self.0.decide.load(Ordering::Acquire) {
                async_io::Timer::after(Duration::from_millis(5)).await;
            }
            let mut results = VariantMap::new();
            results.insert(
                "remember".into(),
                Variant::from(self.0.remember.load(Ordering::Relaxed)),
            );
            (self.0.result.load(Ordering::Relaxed), results)
        }
        #[zbus(name = "Dismiss")]
        fn dismiss(&self, token: String) {
            self.0.dismissed.lock().unwrap().push(token);
        }
    }
    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    struct Fixture {
        _server: Connection,
        client: Connection,
        ev: Rc<EventLoop>,
        trace: Arc<Trace>,
        dir: Dir,
        identity: Rc<ProcessIdentity>,
        remembered: Rc<RememberedApps>,
    }
    impl Fixture {
        fn new() -> Self {
            static SEQ: AtomicU32 = AtomicU32::new(0);
            let dir = Dir(std::env::temp_dir().join(format!(
                "lawn-permission-fixture-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            )));
            fs::create_dir(&dir.0).unwrap();
            fs::create_dir(dir.0.join("25")).unwrap();
            fs::create_dir(dir.0.join("12")).unwrap();
            fs::write(dir.0.join("25/stat"), "25 (test process) S 12 0").unwrap();
            let file = dir.0.join("fixture-agent");
            fs::write(&file, "synthetic-only").unwrap();
            symlink(file, dir.0.join("12/exe")).unwrap();
            let identity = Rc::new(ProcessIdentity::new(dir.0.clone()));
            let remembered = Rc::new(RememberedApps::new(dir.0.join("compositor.conf")));
            let trace = Arc::new(Trace::default());
            trace.owner.lock().unwrap().push_str(":1.91");
            trace.pid.store(4242, Ordering::Relaxed);
            let (server, client) = async_io::block_on(async {
                let (a, b) = Channel::pair();
                let guid = Guid::generate();
                let server = Builder::authenticated_socket(a, guid.clone())
                    .unwrap()
                    .p2p()
                    .unique_name(":1.91")
                    .unwrap()
                    .serve_at(DAEMON_PATH, Daemon(trace.clone()))
                    .unwrap()
                    .serve_at(PATH, Dialogs(trace.clone()))
                    .unwrap()
                    .build()
                    .await
                    .unwrap();
                let client = Builder::authenticated_socket(b, guid)
                    .unwrap()
                    .p2p()
                    .unique_name(":1.92")
                    .unwrap()
                    .build()
                    .await
                    .unwrap();
                (
                    Connection::from_native(server),
                    Connection::from_native(client),
                )
            });
            Self {
                _server: server,
                client,
                ev: EventLoop::new().unwrap(),
                trace,
                dir,
                identity,
                remembered,
            }
        }
        fn consent(&self, check: DialogCheck) -> PermissionConsent {
            let mut p = PermissionConsent::new(
                &self.ev,
                check,
                Some(self.remembered.clone()),
                Some(self.identity.clone()),
                Some(self.client.clone()),
            );
            p.authority = ":1.91".into();
            p
        }
        fn pump(&self, mut done: impl FnMut() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done() {
                self.ev.dispatch().unwrap();
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(1));
            }
        }
        fn ask(&self, p: &PermissionConsent) -> (ConsentRequest, Rc<Cell<Option<ConsentResult>>>) {
            let result = Rc::new(Cell::new(None));
            let r = result.clone();
            let h = p.ask("Fixture agent", 25, "fixture", move |v| r.set(Some(v)));
            (h, result)
        }
    }
    #[test]
    fn unavailable_without_bus_or_if_dialog_process_untrusted_never_prompts() {
        let f = Fixture::new();
        let none = PermissionConsent::new(&f.ev, Rc::new(|_| true), None, None, None);
        let (_r, status) = f.ask(&none);
        assert_eq!(status.get(), Some(ConsentResult::Unavailable));
        let p = f.consent(Rc::new(|_| false));
        let (h, status) = f.ask(&p);
        f.pump(|| !h.pending());
        assert_eq!(status.get(), Some(ConsentResult::Unavailable));
        assert!(f.trace.prompted.lock().unwrap().is_empty());
        assert!(f.remembered.allowed_apps().is_empty());
        *f.trace.owner.lock().unwrap() = SERVICE.into();
        let p = f.consent(Rc::new(|_| true));
        let (h, status) = f.ask(&p);
        f.pump(|| !h.pending());
        assert_eq!(status.get(), Some(ConsentResult::Unavailable));
        assert!(f.trace.prompted.lock().unwrap().is_empty());
    }
    #[test]
    fn explicit_user_denial_cannot_be_remembered_and_withdrawal_dismisses_unique_owner() {
        let f = Fixture::new();
        let p = f.consent(Rc::new(|pid| pid == 4242));
        f.trace.result.store(1, Ordering::Relaxed);
        f.trace.remember.store(true, Ordering::Relaxed);
        f.trace.decide.store(true, Ordering::Release);
        let (h, status) = f.ask(&p);
        f.pump(|| !h.pending());
        assert_eq!(status.get(), Some(ConsentResult::Denied));
        assert!(f.remembered.allowed_apps().is_empty());
        let token = f.trace.prompted.lock().unwrap()[0].0.clone();
        drop(h);
        f.trace.decide.store(false, Ordering::Release);
        f.trace.result.store(0, Ordering::Relaxed);
        let (h, status) = f.ask(&p);
        f.pump(|| f.trace.prompted.lock().unwrap().len() == 2);
        let second = f.trace.prompted.lock().unwrap()[1].clone();
        assert_ne!(second.0, token);
        assert!(!second.0.is_empty());
        assert_eq!(second.2, "fixture");
        assert_eq!(second.3, "Fixture agent");
        assert!(second.4);
        h.cancel();
        assert!(!h.pending());
        f.pump(|| f.trace.dismissed.lock().unwrap().as_slice() == &[second.0.clone()]);
        f.trace.decide.store(true, Ordering::Release);
        for _ in 0..25 {
            f.ev.dispatch().unwrap();
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(status.get(), None);
        assert!(f.remembered.allowed_apps().is_empty());
    }
    #[test]
    fn explicit_remember_only_specific_parent_identity_and_new_file_requires_prompt_again() {
        let f = Fixture::new();
        let p = f.consent(Rc::new(|pid| pid == 4242));
        f.trace.result.store(0, Ordering::Relaxed);
        f.trace.remember.store(true, Ordering::Relaxed);
        f.trace.decide.store(true, Ordering::Release);
        let (h, status) = f.ask(&p);
        f.pump(|| !h.pending());
        assert_eq!(status.get(), Some(ConsentResult::Allowed));
        assert!(f.remembered.allows(&f.identity.application_of(25).unwrap()));
        let (h, status) = f.ask(&p);
        assert!(!h.pending());
        assert_eq!(status.get(), Some(ConsentResult::Allowed));
        assert_eq!(f.trace.prompted.lock().unwrap().len(), 1);
        let path = f.dir.0.join("fixture-agent");
        fs::rename(&path, f.dir.0.join("old-agent")).unwrap();
        fs::write(&path, "different synthetic").unwrap();
        f.trace.result.store(1, Ordering::Relaxed);
        let (h, status) = f.ask(&p);
        f.pump(|| !h.pending());
        assert_eq!(status.get(), Some(ConsentResult::Denied));
        assert_eq!(f.trace.prompted.lock().unwrap().len(), 2);
        assert!(!f.remembered.allows(&f.identity.application_of(25).unwrap()));
    }
}
