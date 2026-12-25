// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source ApplicationLauncher: runtime proxy with 5-second reply deadline,
// local direct fallback, activation token carried on each actual attempt.
use crate::ipc::local_dispatch::LocalEndpoint;
use lawn_toolkit::base::{
    dbus::{Connection, Proxy, Slot},
    dbus_types::DynamicType,
    desktop_entry::DesktopEntry,
    event_loop::EventLoop,
    mime_apps,
    process::Process,
};
use serde::Serialize;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    ffi::OsString,
    path::Path,
    rc::Rc,
    time::Duration,
};
pub type TokenSource = Rc<dyn Fn() -> String>;
type Starter = Rc<dyn Fn(&[String], &str, &str) -> bool>;
type Done = Box<dyn FnOnce(bool)>;
/// A timed-out request may already have launched the application. Only a
/// definite zero/unavailable method may fall back to another launch.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LaunchReply {
    Started,
    Rejected,
    Unknown,
}
fn launch_reply(result: lawn_toolkit::base::dbus::Reply<u32>) -> LaunchReply {
    match result {
        Ok(0) => LaunchReply::Rejected,
        Ok(_) => LaunchReply::Started,
        Err(error)
            if matches!(
                error.name.as_str(),
                "org.freedesktop.DBus.Error.ServiceUnknown"
                    | "org.freedesktop.DBus.Error.NameHasNoOwner"
                    | "org.freedesktop.DBus.Error.UnknownMethod"
                    | "org.freedesktop.DBus.Error.UnknownObject"
                    | "org.freedesktop.DBus.Error.UnknownInterface"
            ) =>
        {
            LaunchReply::Rejected
        }
        Err(_) => LaunchReply::Unknown,
    }
}
struct Pending {
    callback: Box<dyn FnOnce(Rc<State>, LaunchReply)>,
    _task: Slot,
}
struct State {
    ev: Rc<EventLoop>,
    create_token: Option<TokenSource>,
    starter: Starter,
    connection: RefCell<Option<Connection>>,
    endpoint: RefCell<Option<LocalEndpoint<State>>>,
    pending: RefCell<BTreeMap<u64, Pending>>,
    seq: Cell<u64>,
    session_environment: bool,
    stopped: Cell<bool>,
}
pub struct ApplicationLauncher {
    state: Rc<State>,
}
const RUNTIME: &str = "org.cutefish.AppRuntime";
const PATH: &str = "/AppRuntime";
const TIMEOUT: Duration = Duration::from_secs(5);
fn start_here(command: &[String], working_directory: &str, token: &str) -> bool {
    let Some(program) = command.first().filter(|p| !p.is_empty()) else {
        return false;
    };
    let env = if token.is_empty() {
        vec![]
    } else {
        vec![("XDG_ACTIVATION_TOKEN".into(), token.into())]
    };
    let dir = (!working_directory.is_empty()).then(|| Path::new(working_directory));
    Process::start_detached(program, &command[1..], dir, &env).is_ok_and(|pid| pid > 0)
}
impl State {
    fn token(&self) -> String {
        self.create_token.as_ref().map_or_else(String::new, |f| f())
    }
    fn runtime(&self, bus: &Connection) -> Proxy {
        let mut proxy = bus.proxy(RUNTIME, PATH, RUNTIME);
        proxy.set_timeout(TIMEOUT);
        proxy
    }
    fn request<B: Serialize + DynamicType + Send + Sync + 'static>(
        self: &Rc<Self>,
        bus: &Connection,
        method: &'static str,
        body: B,
        callback: impl FnOnce(Rc<State>, LaunchReply) + 'static,
    ) {
        let id = self.seq.get();
        self.seq.set(id.wrapping_add(1));
        let local = self.endpoint.borrow().as_ref().unwrap().proxy();
        let proxy = self.runtime(bus);
        let slot = bus.spawn(async move {
            let reply = launch_reply(proxy.call::<_, u32>(method, &body).await);
            local.post(move |s| s.complete(id, reply));
        });
        self.pending.borrow_mut().insert(
            id,
            Pending {
                callback: Box::new(callback),
                _task: slot,
            },
        );
    }
    fn complete(self: Rc<Self>, id: u64, reply: LaunchReply) {
        let pending = self.pending.borrow_mut().remove(&id);
        if let Some(pending) = pending {
            (pending.callback)(self, reply);
        }
    }
    fn launch_command(self: &Rc<Self>, command: Vec<String>, dir: String, id: String, done: Done) {
        if self.stopped.get() || command.first().is_none_or(String::is_empty) {
            done(false);
            return;
        }
        let bus = self.connection.borrow().clone();
        let Some(bus) = bus else {
            done((self.starter)(&command, &dir, &self.token()));
            return;
        };
        let token = self.token();
        self.request(
            &bus,
            "launchCommand",
            (id, command.clone(), dir.clone(), token),
            move |s, reply| {
                let started = match reply {
                    LaunchReply::Started => true,
                    LaunchReply::Rejected if !s.stopped.get() => {
                        (s.starter)(&command, &dir, &s.token())
                    }
                    _ => false,
                };
                done(started);
            },
        );
    }
}
impl ApplicationLauncher {
    pub fn new(ev: &Rc<EventLoop>, create_token: Option<TokenSource>) -> Self {
        Self::with_starter(ev, create_token, Rc::new(start_here))
    }
    fn with_starter(
        ev: &Rc<EventLoop>,
        create_token: Option<TokenSource>,
        starter: Starter,
    ) -> Self {
        Self::with_state(ev, create_token, starter, false)
    }
    /// Source session owner supplies the current listening socket and
    /// activation token; None means launch is not admitted right now.
    pub(crate) fn with_session_environment(
        ev: &Rc<EventLoop>,
        create_token: Option<TokenSource>,
        environment: Rc<dyn Fn(&str) -> Option<Vec<(OsString, OsString)>>>,
    ) -> Self {
        Self::with_state(
            ev,
            create_token,
            Rc::new(move |command, working_directory, token| {
                let Some(program) = command.first().filter(|program| !program.is_empty()) else {
                    return false;
                };
                let Some(env) = environment(token) else {
                    return false;
                };
                let dir = (!working_directory.is_empty()).then(|| Path::new(working_directory));
                crate::core::process_environment::start_detached_exact(
                    program,
                    &command[1..],
                    dir,
                    &env,
                )
                .is_ok_and(|pid| pid > 0)
            }),
            true,
        )
    }
    fn with_state(
        ev: &Rc<EventLoop>,
        create_token: Option<TokenSource>,
        starter: Starter,
        session_environment: bool,
    ) -> Self {
        let s = Rc::new(State {
            ev: ev.clone(),
            create_token,
            starter,
            connection: Default::default(),
            endpoint: Default::default(),
            pending: Default::default(),
            seq: 0.into(),
            session_environment,
            stopped: false.into(),
        });
        s.endpoint.replace(Some(LocalEndpoint::register(&s, ev)));
        Self { state: s }
    }
    /// Original null session-bus mode remains until a connection is supplied.
    /// No ambient session or new service is opened by the launcher.
    pub fn attach(&self, bus: Connection) {
        if !self.state.stopped.get() {
            self.state.connection.replace(Some(bus));
        }
    }
    /// Cancel pending callbacks and prohibit a fallback launch during teardown.
    pub(crate) fn shutdown(&self) {
        if self.state.stopped.replace(true) {
            return;
        }
        self.state.connection.take();
        for (_, pending) in self.state.pending.take() {
            (pending.callback)(self.state.clone(), LaunchReply::Unknown);
        }
    }
    pub fn launch(
        &self,
        entry: &DesktopEntry,
        arguments: &[String],
        done: impl FnOnce(bool) + 'static,
    ) {
        let s = &self.state;
        if s.stopped.get() {
            done(false);
            return;
        }
        let cmd = entry.command_for_arguments(arguments);
        let dir = entry.working_directory.clone();
        let id = entry.id.clone();
        let bus = s.connection.borrow().clone();
        if bus.is_none() || id.is_empty() {
            s.launch_command(cmd, dir, id, Box::new(done));
            return;
        }
        let token = s.token();
        s.request(
            &bus.unwrap(),
            "launchApplication",
            (id.clone(), arguments.to_vec(), token),
            move |s, reply| match reply {
                LaunchReply::Started => done(true),
                LaunchReply::Rejected => s.launch_command(cmd, dir, id, Box::new(done)),
                LaunchReply::Unknown => done(false),
            },
        );
    }
    pub fn launch_command(
        &self,
        command: &[String],
        working_directory: &str,
        app_id: &str,
        done: impl FnOnce(bool) + 'static,
    ) {
        self.state.launch_command(
            command.to_vec(),
            working_directory.into(),
            app_id.into(),
            Box::new(done),
        );
    }
    pub fn open_uri(&self, uri: &str) {
        if self.state.stopped.get() {
            return;
        }
        let token = self.state.token();
        let owned = uri.to_owned();
        if self.state.session_environment {
            // The pinned MIME helper has no exact-environment override.
            // Use the system URI handler as a child of this session.
            (self.state.starter)(&["xdg-open".into(), owned], "", &token);
            return;
        }
        let fallback = token.clone();
        let starter = self.state.starter.clone();
        mime_apps::open_uri(
            &self.state.ev,
            uri,
            &token,
            &mime_apps::list_paths(),
            move |started| {
                if !started {
                    (starter)(&["xdg-open".into(), owned], "", &fallback);
                }
            },
        );
    }
    pub fn start_detached(program: &str, arguments: &[String], environment: &[String]) -> bool {
        let env: Vec<(OsString, OsString)> = environment
            .iter()
            .filter_map(|v| v.split_once('=').map(|(n, v)| (n.into(), v.into())))
            .collect();
        Process::start_detached(program, arguments, None, &env).is_ok_and(|pid| pid > 0)
    }
    pub fn quit_application(&self, app_id: &str) -> bool {
        if app_id.is_empty() {
            return false;
        }
        let Some(bus) = self.state.connection.borrow().clone() else {
            return false;
        };
        let proxy = self.state.runtime(&bus);
        let id = app_id.to_owned();
        bus.native()
            .executor()
            .spawn(
                async move {
                    let _ = proxy.send("quitApplication", &(&id,)).await;
                },
                "lawn-app-quit",
            )
            .detach();
        true
    }
    /// The older static helper is intentionally inert without an explicit
    /// host connection; use open_bundle_in_file_manager for the bus-aware owner.
    pub fn open_in_file_manager(_path: &str) -> bool {
        false
    }
    pub fn open_bundle_in_file_manager(&self, path: &str) -> bool {
        let Some(bus) = self.state.connection.borrow().clone() else {
            return false;
        };
        let proxy = bus.proxy(
            "org.cutefish.FileManager",
            "/FileManager",
            "org.cutefish.FileManager",
        );
        let paths = vec![path.to_owned()];
        bus.native()
            .executor()
            .spawn(
                async move {
                    let _ = proxy.send("openFiles", &(paths,)).await;
                },
                "lawn-open-bundle",
            )
            .detach();
        true
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            Arc, Mutex,
            atomic::{AtomicU32, Ordering},
        },
        thread,
        time::Instant,
    };
    #[test]
    fn ambiguous_runtime_reply_is_not_replayed_locally() {
        use lawn_toolkit::base::dbus::Error;
        assert_eq!(launch_reply(Ok(0)), LaunchReply::Rejected);
        assert_eq!(launch_reply(Ok(42)), LaunchReply::Started);
        assert_eq!(
            launch_reply(Err(Error {
                name: "org.freedesktop.DBus.Error.ServiceUnknown".into(),
                message: String::new()
            })),
            LaunchReply::Rejected
        );
        for name in [
            "org.freedesktop.DBus.Error.Timeout",
            "org.freedesktop.DBus.Error.NoReply",
            "org.freedesktop.DBus.Error.Disconnected",
            "org.freedesktop.DBus.Error.AccessDenied",
        ] {
            assert_eq!(
                launch_reply(Err(Error {
                    name: name.into(),
                    message: String::new()
                })),
                LaunchReply::Unknown
            );
        }
    }
    #[derive(Clone, Default)]
    struct Trace {
        calls: Arc<Mutex<Vec<(String, Vec<String>)>>>,
        app_pid: Arc<AtomicU32>,
        cmd_pid: Arc<AtomicU32>,
    }
    struct Runtime(Trace);
    #[allow(non_snake_case)]
    #[zbus::interface(name = "org.cutefish.AppRuntime")]
    impl Runtime {
        #[zbus(name = "launchApplication")]
        fn launch_application(&self, id: String, args: Vec<String>, token: String) -> u32 {
            self.0.calls.lock().unwrap().push((
                "application".into(),
                std::iter::once(id).chain(args).chain([token]).collect(),
            ));
            self.0.app_pid.load(Ordering::Relaxed)
        }
        #[zbus(name = "launchCommand")]
        fn launch_command(
            &self,
            id: String,
            command: Vec<String>,
            directory: String,
            token: String,
        ) -> u32 {
            self.0.calls.lock().unwrap().push((
                "command".into(),
                std::iter::once(id)
                    .chain(command)
                    .chain([directory, token])
                    .collect(),
            ));
            self.0.cmd_pid.load(Ordering::Relaxed)
        }
        #[zbus(name = "quitApplication")]
        fn quit_application(&self, id: String) {
            self.0.calls.lock().unwrap().push(("quit".into(), vec![id]));
        }
    }
    struct FileManager(Trace);
    #[zbus::interface(name = "org.cutefish.FileManager")]
    impl FileManager {
        #[zbus(name = "openFiles")]
        fn open_files(&self, paths: Vec<String>) {
            self.0.calls.lock().unwrap().push(("files".into(), paths));
        }
    }
    fn pump(ev: &EventLoop, mut done: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(4);
        while !done() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(1));
        }
    }
    #[test]
    fn real_runtime_methods_token_refresh_fallback_and_lifetime_without_launching_programs() {
        use zbus::{
            Guid,
            connection::{Builder, socket::Channel},
        };
        let ev = EventLoop::new().unwrap();
        let trace = Trace::default();
        trace.app_pid.store(42, Ordering::Relaxed);
        let (_server, client) = async_io::block_on(async {
            let (a, b) = Channel::pair();
            let g = Guid::generate();
            let s = Builder::authenticated_socket(a, g.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.81")
                .unwrap()
                .serve_at(PATH, Runtime(trace.clone()))
                .unwrap()
                .serve_at("/FileManager", FileManager(trace.clone()))
                .unwrap()
                .build()
                .await
                .unwrap();
            let c = Builder::authenticated_socket(b, g)
                .unwrap()
                .p2p()
                .unique_name(":1.82")
                .unwrap()
                .build()
                .await
                .unwrap();
            (Connection::from_native(s), Connection::from_native(c))
        });
        let seq = Rc::new(Cell::new(0));
        let next = seq.clone();
        let token = Rc::new(move || {
            next.set(next.get() + 1);
            format!("fixture-token-{}", next.get())
        });
        let fallback = Rc::new(RefCell::new(Vec::new()));
        let x = fallback.clone();
        let a = ApplicationLauncher::with_starter(
            &ev,
            Some(token),
            Rc::new(move |cmd, dir, token| {
                x.borrow_mut()
                    .push((cmd.to_vec(), dir.to_owned(), token.to_owned()));
                true
            }),
        );
        a.attach(client);
        let entry = DesktopEntry {
            id: "fixture".into(),
            exec: "/never-executed %f".into(),
            working_directory: "/fixture".into(),
            ..Default::default()
        };
        let result = Rc::new(Cell::new(None));
        let r = result.clone();
        a.launch(&entry, &["/fixture/file".into()], move |ok| r.set(Some(ok)));
        pump(&ev, || result.get().is_some());
        assert!(result.get().unwrap());
        assert!(fallback.borrow().is_empty());
        assert_eq!(
            trace.calls.lock().unwrap()[0],
            (
                "application".into(),
                vec![
                    "fixture".into(),
                    "/fixture/file".into(),
                    "fixture-token-1".into()
                ]
            )
        );
        trace.app_pid.store(0, Ordering::Relaxed);
        trace.cmd_pid.store(0, Ordering::Relaxed);
        result.set(None);
        let r = result.clone();
        a.launch(&entry, &["/fixture/file".into()], move |ok| r.set(Some(ok)));
        pump(&ev, || result.get().is_some());
        assert!(result.get().unwrap());
        assert_eq!(
            trace.calls.lock().unwrap()[2],
            (
                "command".into(),
                vec![
                    "fixture".into(),
                    "/never-executed".into(),
                    "/fixture/file".into(),
                    "/fixture".into(),
                    "fixture-token-3".into()
                ]
            )
        );
        assert_eq!(fallback.borrow()[0].2, "fixture-token-4");
        assert_eq!(fallback.borrow()[0].0, ["/never-executed", "/fixture/file"]);
        assert!(a.quit_application("fixture"));
        assert!(a.open_bundle_in_file_manager("/fixture/Bundle.app"));
        pump(&ev, || trace.calls.lock().unwrap().len() == 5);
        assert!(
            trace
                .calls
                .lock()
                .unwrap()
                .contains(&("quit".into(), vec!["fixture".into()]))
        );
        assert!(
            trace
                .calls
                .lock()
                .unwrap()
                .contains(&("files".into(), vec!["/fixture/Bundle.app".into()]))
        );
        let r = result.clone();
        result.set(None);
        a.launch_command(&["/never-executed".into()], "", "fixture", move |ok| {
            r.set(Some(ok))
        });
        drop(a);
        for _ in 0..20 {
            ev.dispatch().unwrap();
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(result.get(), None);
    }
}
