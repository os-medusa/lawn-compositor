//! Native Panel/WM observation over an actual private canonical registrar bus.
//! The fixture injects an empty desktop-file registry to avoid host application
//! discovery. It tests session source lifetime, not lazy source startup.
use super::*;
use crate::{
    compositor::surface::MenuAddress,
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::scene::Scene,
    shell::menubar::{
        app_menu_registrar::{PATH as REGISTRAR_PATH, SERVICE as REGISTRAR_SERVICE},
        dbus_menu::{INTERFACE as MENU_INTERFACE, Layout, Properties},
    },
    wayland::privileged_client::PrivilegedClients,
    wm::window_manager::WindowInit,
};
use lawn_toolkit::base::{
    application_registry::ApplicationRegistry,
    dbus::{Connection, Proxy as DbusProxy},
    geometry::{Rect, Size},
};
use std::{
    fs,
    future::Future,
    io::{BufRead, BufReader},
    os::unix::fs::{DirBuilderExt, FileTypeExt},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Structure, Value};

const AUTHORITY: &str = "org.freedesktop.DBus";
const AUTHORITY_PATH: &str = "/org/freedesktop/DBus";
const MENU_PATH: &str = "/FixtureMenu";
const WINDOW_ID: u32 = 42;

fn bounded<T>(future: impl Future<Output = T>) -> T {
    async_io::block_on(futures_lite::future::race(future, async {
        async_io::Timer::after(Duration::from_secs(5)).await;
        panic!("private D-Bus fixture deadline");
    }))
}

// Deliberately no session/system config or service activation. Its only
// listener is a fresh mode-0700 directory owned by this test.
struct PrivateBus {
    dir: PathBuf,
    address: String,
    daemon: Option<Child>,
}
impl PrivateBus {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = PathBuf::from(format!(
            "/tmp/lawn-appmenu-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let socket = dir.join("bus");
        let mut fixture = Self {
            dir,
            address: format!("unix:path={}", socket.display()),
            daemon: None,
        };
        let config = fixture.dir.join("bus.conf");
        fs::write(
            &config,
            format!(
                r#"<busconfig>
  <type>session</type>
  <listen>{}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow user="*"/>
    <allow own="*"/>
    <allow send_destination="*"/>
    <allow receive_sender="*"/>
  </policy>
</busconfig>"#,
                fixture.address
            ),
        )
        .unwrap();
        let mut daemon = Command::new("/usr/bin/dbus-daemon")
            .arg("--nofork")
            .arg("--nopidfile")
            .arg("--print-address=1")
            .arg(format!("--config-file={}", config.display()))
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("DBUS_SYSTEM_BUS_ADDRESS")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("isolated dbus-daemon");
        let stdout = daemon.stdout.take().unwrap();
        fixture.daemon = Some(daemon);
        // Wait for the daemon's actual readiness receipt, not the mere
        // existence of a socket pathname before it begins accepting.
        let (tx, rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut address = String::new();
            let result = BufReader::new(stdout)
                .read_line(&mut address)
                .map(|_| address);
            let _ = tx.send(result);
        });
        let address = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("private daemon startup deadline")
            .unwrap();
        reader.join().unwrap();
        assert_eq!(
            address.trim().split(',').next(),
            Some(fixture.address.as_str()),
            "private daemon must listen only at the requested test address"
        );
        assert!(fs::metadata(&socket).is_ok_and(|m| m.file_type().is_socket()));
        fixture
    }
    fn connect(&self) -> Connection {
        bounded(Connection::address(&self.address)).unwrap()
    }
    fn exporter(&self, leaf: Arc<Mutex<Leaf>>) -> Connection {
        Connection::from_native(
            bounded(
                zbus::connection::Builder::address(self.address.as_str())
                    .unwrap()
                    .serve_at(MENU_PATH, Exporter(leaf))
                    .unwrap()
                    .build(),
            )
            .unwrap(),
        )
    }
}
impl Drop for PrivateBus {
    fn drop(&mut self) {
        if let Some(mut daemon) = self.daemon.take() {
            let _ = daemon.kill();
            let _ = daemon.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct Leaf {
    id: i32,
    label: String,
    revision: u32,
    reads: usize,
}
struct Exporter(Arc<Mutex<Leaf>>);
#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Exporter {
    fn get_layout(&self, parent_id: i32, _depth: i32, _properties: Vec<String>) -> (u32, Layout) {
        assert_eq!(parent_id, 0, "fixture has only a flat leaf");
        let mut leaf = self.0.lock().unwrap();
        leaf.reads += 1;
        let properties = Properties::from([(
            "label".into(),
            OwnedValue::try_from(Value::from(leaf.label.clone())).unwrap(),
        )]);
        let item = OwnedValue::try_from(Structure::from((
            leaf.id,
            properties,
            Vec::<OwnedValue>::new(),
        )))
        .unwrap();
        (leaf.revision, (0, Properties::new(), vec![item]))
    }
}

// Calls to the production registrar are dispatched on its event-loop owner.
// Run the actual private D-Bus request on a worker while pumping that owner.
fn call<B, R>(
    server: &Rc<Server<ProtocolState>>,
    ev: &Rc<EventLoop>,
    proxy: DbusProxy,
    method: &'static str,
    body: B,
) -> R
where
    B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
    R: for<'a> zbus::zvariant::DynamicDeserialize<'a> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let worker =
        thread::spawn(move || tx.send(bounded(proxy.call::<_, R>(method, &body))).unwrap());
    let response = receive(server, ev, &rx).unwrap();
    worker.join().unwrap();
    response
}

fn until(server: &Rc<Server<ProtocolState>>, ev: &Rc<EventLoop>, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "canonical AppMenu fixture deadline"
        );
        server.dispatch(Duration::ZERO).unwrap();
        server.flush().unwrap();
        ev.dispatch().unwrap();
        thread::yield_now();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MenuRead {
    revision: u32,
    title: String,
    has_menu: u32,
    limited: u32,
    rows: Vec<(i32, i32, String)>,
}
#[derive(Default)]
struct ReadPeer {
    pending: Option<MenuRead>,
    complete: Option<MenuRead>,
}
impl wayland_client::Dispatch<wl_registry::WlRegistry, GlobalListContents> for ReadPeer {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &ClientConnection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl wayland_client::Dispatch<cw::CutefishGlobalMenuV1, ()> for ReadPeer {
    fn event(
        s: &mut Self,
        _: &cw::CutefishGlobalMenuV1,
        event: cw::Event,
        _: &(),
        _: &ClientConnection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            cw::Event::Begin {
                revision,
                title,
                has_menu,
                limited,
            } => {
                assert!(revision > 0 && s.pending.is_none());
                s.pending = Some(MenuRead {
                    revision,
                    title,
                    has_menu,
                    limited,
                    rows: vec![],
                });
            }
            cw::Event::Item {
                id, parent, label, ..
            } => s
                .pending
                .as_mut()
                .expect("item in snapshot")
                .rows
                .push((id, parent, label)),
            cw::Event::Done { revision } => {
                let read = s.pending.take().expect("done after begin");
                assert_eq!(read.revision, revision);
                s.complete = Some(read);
            }
            cw::Event::ActivationRequested { .. } => {
                panic!("fixture only observes flat menu leaves");
            }
            cw::Event::Unavailable => panic!("legacy v1 received v2 event"),
        }
    }
}

// Real supervised Panel socket, no mapped layer, input or action requests.
// Ending the peer closes its connection *without* menu.destroy().
struct PanelPeer {
    go: mpsc::Sender<bool>,
    snapshots: Receiver<MenuRead>,
    thread: thread::JoinHandle<()>,
}
impl PanelPeer {
    fn start(peer: UnixStream) -> Self {
        let (tx, snapshots) = mpsc::channel();
        let (go, command) = mpsc::channel();
        let thread = thread::spawn(move || {
            let connection = ClientConnection::from_socket(peer).unwrap();
            let (globals, mut queue) = registry_queue_init::<ReadPeer>(&connection).unwrap();
            let _menu: cw::CutefishGlobalMenuV1 = globals.bind(&queue.handle(), 1..=1, ()).unwrap();
            let mut state = ReadPeer::default();
            loop {
                queue.roundtrip(&mut state).unwrap();
                assert!(state.pending.is_none(), "incomplete wire snapshot");
                tx.send(state.complete.clone().expect("complete menu snapshot"))
                    .unwrap();
                if command.recv().ok() != Some(true) {
                    break;
                }
            }
        });
        Self {
            go,
            snapshots,
            thread,
        }
    }
    fn stop(self) {
        self.go.send(false).unwrap();
        self.thread.join().unwrap();
    }
}

#[test]
#[ignore = "requires a real isolated private dbus-daemon filesystem Unix socket (dedicated Linux CI gate)"]
fn real_canonical_appmenu_registrar_survives_panel_reconnect() {
    let daemon = PrivateBus::new();
    let compositor_bus = daemon.connect();
    let registrar_owner = compositor_bus.unique_name().to_owned();
    let auditor = daemon.connect();
    let leaf = Arc::new(Mutex::new(Leaf {
        id: 10,
        label: "Initial leaf".into(),
        revision: 1,
        reads: 0,
    }));
    let app = daemon.exporter(leaf.clone());
    let app_owner = app.unique_name().to_owned();
    assert!(!registrar_owner.is_empty() && !app_owner.is_empty());
    assert_ne!(registrar_owner, app_owner);

    let main = MainLoop::new().unwrap();
    let ev = main.event_loop();
    let scene = Scene::default();
    let tree = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
    let manager = WindowManager::new(tree.clone(), ev.clone(), Some(Seat::new()));
    tree.mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 900, 600)))
        .unwrap();
    let session = SessionController::new(None, None, SessionState::Active);
    let server = ProtocolState::create_server(tree.clone(), false).unwrap();
    let privileges = PrivilegedClients::new(&server);
    let auth = || auditor.proxy(AUTHORITY, AUTHORITY_PATH, AUTHORITY);
    let has_owner = |name: String| -> bool { call(&server, ev, auth(), "NameHasOwner", (name,)) };
    let registered_row = || -> (String, OwnedObjectPath) {
        call(
            &server,
            ev,
            auditor.proxy(REGISTRAR_SERVICE, REGISTRAR_PATH, REGISTRAR_SERVICE),
            "GetMenuForWindow",
            (WINDOW_ID,),
        )
    };
    assert!(!has_owner(REGISTRAR_SERVICE.into()));
    let pid: u32 = call(
        &server,
        ev,
        auth(),
        "GetConnectionUnixProcessID",
        (app_owner.clone(),),
    );
    assert_eq!(pid, std::process::id());

    let runtime = GlobalMenuRuntime::register(
        &server,
        ev,
        &manager,
        &session,
        privileges.gate(),
        Some(compositor_bus),
    )
    .unwrap();
    // Reuse the actual source owner, but inject an empty application registry
    // as in the existing native Panel fixture; no host registry scan.
    let apps = RegistryApplications::with_registry(
        ev,
        ApplicationRegistry::create(ev, vec![], vec![]),
        vec![],
    );
    runtime.ensure_source_with(&tree, apps).unwrap();
    let (registrar, application) = {
        let source = runtime.source.borrow();
        let source = source.as_ref().unwrap();
        (
            Rc::downgrade(
                source
                    ._registrar
                    .as_ref()
                    .expect("registered private canonical service"),
            ),
            Rc::downgrade(&source.application),
        )
    };
    let verify_retained_source = || {
        {
            let source = runtime.source.borrow();
            let source = source.as_ref().expect("session-owned source");
            assert!(registrar.ptr_eq(&Rc::downgrade(source._registrar.as_ref().unwrap())));
            assert!(application.ptr_eq(&Rc::downgrade(&source.application)));
        }
        // No strong test reference across the Panel disconnection, and
        // no source borrow held while the actual bus request pumps events.
        let owner: String = call(
            &server,
            ev,
            auth(),
            "GetNameOwner",
            (REGISTRAR_SERVICE.to_string(),),
        );
        assert_eq!(owner, registrar_owner);
    };
    verify_retained_source();

    let window = tree
        .mutate(|t| {
            let surface = t.create_surface();
            let window = manager
                .create_window(
                    t,
                    Some(surface),
                    WindowInit {
                        requested_size: Size::new(200, 100),
                        title: "Canonical menu app".into(),
                        application_id: "org.lawn.CanonicalMenuFixture".into(),
                        process_id: i64::from(pid),
                        ..Default::default()
                    },
                )
                .unwrap();
            runtime
                .source
                .borrow()
                .as_ref()
                .unwrap()
                .windows
                .activate(t, window.id());
            window
        })
        .unwrap();
    until(&server, ev, || runtime.current().1 == window.id());
    let info = runtime
        .source
        .borrow()
        .as_ref()
        .unwrap()
        .windows
        .window(window.id())
        .unwrap();
    assert_eq!(info.pid, i64::from(pid));
    assert!(info.main_menu.is_none() && !info.gtk_menu.has_menus());
    assert!(info.menu_service.is_empty() && info.menu_path.is_empty());
    assert!(
        runtime.current().2.is_none(),
        "canonical registration is the only source"
    );

    // A single actual registration from the application exporter connection.
    let _: () = call(
        &server,
        ev,
        app.proxy(REGISTRAR_SERVICE, REGISTRAR_PATH, REGISTRAR_SERVICE),
        "RegisterWindow",
        (WINDOW_ID, OwnedObjectPath::try_from(MENU_PATH).unwrap()),
    );
    until(&server, ev, || {
        registrar.upgrade().is_some_and(|r| {
            r.service_for_pid(pid) == app_owner && r.path_for_pid(pid) == MENU_PATH
        }) && runtime
            .current()
            .2
            .is_some_and(|m| m.item(10).is_some_and(|i| i.label == "Initial leaf"))
    });
    let (registered_owner, path) = registered_row();
    assert_eq!(
        (registered_owner.as_str(), path.as_str()),
        (app_owner.as_str(), MENU_PATH)
    );

    let factory = privileges.supervised_shell_connections();
    let (socket, lease) = factory.create(ShellComponent::Panel).unwrap();
    lease.activate(std::process::id()).unwrap();
    let first = PanelPeer::start(socket);
    let first_read = receive(&server, ev, &first.snapshots);
    assert_eq!((first_read.has_menu, first_read.limited), (1, 0));
    assert!(!first_read.title.is_empty());
    assert_eq!(first_read.rows, vec![(10, 0, "Initial leaf".into())]);
    first.stop();
    // Observe actual peer disconnect before dropping the supervisor lease.
    until(&server, ev, || runtime.binding.borrow().is_none());
    drop(lease);
    verify_retained_source();
    let (registered_owner, path) = registered_row();
    assert_eq!(
        (registered_owner.as_str(), path.as_str()),
        (app_owner.as_str(), MENU_PATH)
    );
    assert!(has_owner(app_owner.clone()));

    // Update the same live app/exporter while there is no Panel, without
    // registering again and without retaining a strong model in the fixture.
    let previous_reads = {
        let mut leaf = leaf.lock().unwrap();
        leaf.id = 11;
        leaf.label = "Updated while absent".into();
        leaf.revision += 1;
        leaf.reads
    };
    bounded(app.emit_signal(MENU_PATH, MENU_INTERFACE, "LayoutUpdated", &(2u32, 0i32))).unwrap();
    until(&server, ev, || {
        runtime.current().1 == window.id()
            && runtime.current().2.is_some_and(|m| {
                m.item(10).is_none()
                    && m.item(11)
                        .is_some_and(|i| i.label == "Updated while absent")
            })
    });
    assert!(leaf.lock().unwrap().reads > previous_reads);
    assert!(runtime.binding.borrow().is_none());
    let (socket, lease) = factory.create(ShellComponent::Panel).unwrap();
    lease.activate(std::process::id()).unwrap();
    let second = PanelPeer::start(socket);
    let second_read = receive(&server, ev, &second.snapshots);
    assert!(second_read.revision > first_read.revision);
    assert_eq!(second_read.title, first_read.title);
    assert_eq!((second_read.has_menu, second_read.limited), (1, 0));
    assert_eq!(
        second_read.rows,
        vec![(11, 0, "Updated while absent".into())]
    );
    verify_retained_source();
    let (registered_owner, path) = registered_row();
    assert_eq!(
        (registered_owner.as_str(), path.as_str()),
        (app_owner.as_str(), MENU_PATH)
    );

    // The daemon generates actual unique-name loss, not a fake owner-gone
    // signal; leave the same WM window focused to isolate menu owner loss.
    let native = app.native().clone();
    drop(app);
    bounded(native.close()).unwrap();
    until(&server, ev, || !has_owner(app_owner.clone()));
    until(&server, ev, || {
        registrar
            .upgrade()
            .is_some_and(|r| r.service_for_pid(pid).is_empty())
            && runtime.current().1 == window.id()
            && runtime.current().2.is_none()
            && runtime.published.borrow().window == window.id()
            && runtime.published.borrow().model.is_none()
            && !runtime.dirty.get()
    });
    assert!(manager.has_window(&window));
    let (empty_owner, empty_path) = registered_row();
    assert!(empty_owner.is_empty());
    assert_eq!(empty_path.as_str(), "/");
    second.go.send(true).unwrap();
    let cleared = receive(&server, ev, &second.snapshots);
    assert!(cleared.revision > second_read.revision);
    assert_eq!(cleared.title, first_read.title);
    assert_eq!((cleared.has_menu, cleared.limited), (0, 0));
    assert!(cleared.rows.is_empty());

    // A separate live exporter with an explicit address remains a distinct
    // existing import path even with the canonical registration gone.
    let explicit = daemon.exporter(Arc::new(Mutex::new(Leaf {
        id: 20,
        label: "Explicit address leaf".into(),
        revision: 1,
        reads: 0,
    })));
    let explicit_window = tree
        .mutate(|t| {
            let surface = t.create_surface();
            let w = manager
                .create_window(
                    t,
                    Some(surface),
                    WindowInit {
                        requested_size: Size::new(200, 100),
                        title: "Explicit menu app".into(),
                        application_id: "org.lawn.ExplicitMenuFixture".into(),
                        process_id: i64::from(pid),
                        ..Default::default()
                    },
                )
                .unwrap();
            let source = t.surface_mut(surface).unwrap().add_menu_source();
            t.set_menu_address(
                surface,
                source,
                MenuAddress {
                    service: explicit.unique_name().into(),
                    path: MENU_PATH.into(),
                },
            );
            runtime
                .source
                .borrow()
                .as_ref()
                .unwrap()
                .windows
                .activate(t, w.id());
            w
        })
        .unwrap();
    until(&server, ev, || {
        runtime.published.borrow().window == explicit_window.id()
            && runtime.current().2.is_some_and(|m| {
                m.item(20)
                    .is_some_and(|i| i.label == "Explicit address leaf")
            })
            && !runtime.dirty.get()
    });
    second.go.send(true).unwrap();
    let explicit_read = receive(&server, ev, &second.snapshots);
    assert!(explicit_read.revision > cleared.revision);
    assert_eq!((explicit_read.has_menu, explicit_read.limited), (1, 0));
    assert_eq!(
        explicit_read.rows,
        vec![(20, 0, "Explicit address leaf".into())]
    );
    assert!(registrar.upgrade().unwrap().service_for_pid(pid).is_empty());
    second.stop();
    until(&server, ev, || runtime.binding.borrow().is_none());
    drop(lease);

    // Only actual session-runtime shutdown retires the retained registrar.
    runtime.shutdown();
    assert!(registrar.upgrade().is_none() && application.upgrade().is_none());
    assert!(!has_owner(REGISTRAR_SERVICE.into()));
}
