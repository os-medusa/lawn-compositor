// Source: tests/display_config_service_test.cpp, e6f5c43.
// Real authenticated in-process D-Bus peers; no user's bus or native hardware.
use super::*;
use crate::{
    core::main_loop::MainLoop,
    display::{
        display_preferences::DisplayPreferences, hdr_state::HdrStatus, native_display_delegate::*,
    },
};
use lawn_toolkit::base::{
    dbus::Error,
    geometry::{Rect, Size},
    signal::Signal,
};
use std::{
    cell::Cell,
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
#[derive(Default)]
struct FakeDelegate {
    power: RefCell<Vec<(Vec<DisplayId>, PowerState)>>,
    invalidated: Signal<u64>,
}
impl NativeDisplayDelegate for FakeDelegate {
    fn take_display_control(&self, callback: ControlCallback) {
        callback(true);
    }
    fn query_hardware(&self, callback: QueryCallback) {
        callback(None, DisplayError::default());
    }
    fn configure(
        &self,
        _: &DisplayConfiguration,
        _: ConfigureMode,
        _: ConfigureOperation,
        callback: ConfigureCallback,
    ) {
        callback(ConfigurationResult {
            succeeded: true,
            ..Default::default()
        });
    }
    fn set_display_power(
        &self,
        displays: &[DisplayId],
        state: PowerState,
        callback: ConfigureCallback,
    ) {
        self.power.borrow_mut().push((displays.to_vec(), state));
        callback(ConfigurationResult {
            succeeded: true,
            ..Default::default()
        });
    }
    fn hardware_invalidated(&self) -> &Signal<u64> {
        &self.invalidated
    }
}
struct Authority {
    uid: Arc<AtomicU32>,
    calls: Arc<AtomicU32>,
}
#[zbus::interface(name = "org.freedesktop.DBus")]
impl Authority {
    fn get_connection_unix_user(&self, name: &str) -> u32 {
        assert_eq!(name, ":1.11");
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.uid.load(Ordering::SeqCst)
    }
}
struct Ready;
#[zbus::interface(name = "org.lawn.Ready")]
impl Ready {
    fn ping(&self) -> bool {
        true
    }
}
fn peer_pair(uid: &Arc<AtomicU32>, calls: &Arc<AtomicU32>) -> (Connection, Connection) {
    async_io::block_on(async {
        use zbus::{
            Guid,
            connection::{Builder, socket::Channel},
        };
        let (a, b) = Channel::pair();
        let guid = Guid::generate();
        let server = Builder::authenticated_socket(a, guid.clone())
            .unwrap()
            .p2p()
            .unique_name(":1.10")
            .unwrap()
            .serve_at("/org/lawn/Ready", Ready)
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = Builder::authenticated_socket(b, guid)
            .unwrap()
            .p2p()
            .unique_name(":1.11")
            .unwrap()
            .serve_at(
                "/org/freedesktop/DBus",
                Authority {
                    uid: uid.clone(),
                    calls: calls.clone(),
                },
            )
            .unwrap()
            .build()
            .await
            .unwrap();
        (
            Connection::from_native(server),
            Connection::from_native(client),
        )
    })
}
fn run_peer<T: Send + 'static>(
    ev: &EventLoop,
    future: impl Future<Output = T> + Send + 'static,
) -> T {
    let (tx, rx) = mpsc::sync_channel(1);
    let worker = thread::spawn(move || {
        let _ = tx.send(async_io::block_on(future));
    });
    let end = Instant::now() + Duration::from_secs(8);
    loop {
        match rx.try_recv() {
            Ok(result) => {
                worker.join().unwrap();
                return result;
            }
            Err(mpsc::TryRecvError::Disconnected) => panic!("peer worker failed"),
            _ => {}
        }
        ev.dispatch().unwrap();
        assert!(Instant::now() < end, "D-Bus reply timeout");
        thread::sleep(Duration::from_millis(1));
    }
}

/// Real D-Bus peer using the exact event loop and display owner of the
/// separate mapped LayerShell test fixture. No app session bus or hardware.
pub(crate) struct GeometryPeer {
    pub(crate) service: Rc<DisplayConfigService>,
    client: Connection,
    ev: Rc<EventLoop>,
    directory: std::path::PathBuf,
}
impl GeometryPeer {
    pub(crate) fn new(ev: &Rc<EventLoop>, manager: Rc<DisplayManager>) -> Self {
        let directory =
            std::env::temp_dir().join(format!("lawn-geometry-peer-{}", Uuid::generate()));
        std::fs::create_dir_all(&directory).unwrap();
        let controller = DisplayConfigurationController::new(
            ev,
            manager.clone(),
            Rc::new(FakeDelegate::default()),
            DisplayPreferences::new(directory.join("display.json")),
        );
        let service = DisplayConfigService::new(ev, manager, controller, Rc::new(|| false));
        let uid = Arc::new(AtomicU32::new(rustix::process::getuid().as_raw()));
        let calls = Arc::new(AtomicU32::new(0));
        let (server, client) = peer_pair(&uid, &calls);
        assert!(service.register_service_inner(server, SERVICE, ":1.11"));
        Self {
            service,
            client,
            ev: ev.clone(),
            directory,
        }
    }
    pub(crate) fn subscribe(&self) -> zbus::MessageStream {
        // Activating a local receiver does not order prior server sends with
        // delivery by the client's asynchronous reader. Establish a lower
        // bound on this same connection with a test-peer-only roundtrip,
        // before the owner thread performs the action under observation.
        // Ready is served by zbus, not the native compositor event loop; do
        // not dispatch that loop or inadvertently settle pending geometry.
        let conn = self.client.native();
        let mut stream = zbus::MessageStream::from(conn);
        async_io::block_on(futures_lite::future::race(
            async {
                let reply = conn
                    .call_method(
                        Some(":1.10"),
                        "/org/lawn/Ready",
                        Some("org.lawn.Ready"),
                        "Ping",
                        &(),
                    )
                    .await
                    .expect("geometry observation barrier");
                assert!(reply.body().deserialize::<bool>().unwrap());
                // Channel::Reader forwards Message objects without assigning
                // recv_position. Match the reply to our unique call instead.
                let boundary = reply.header().reply_serial().expect("barrier reply serial");
                loop {
                    let message = stream.next().await.expect("live barrier stream").unwrap();
                    let header = message.header();
                    if header.message_type() == zbus::message::Type::MethodReturn
                        && header.reply_serial() == Some(boundary)
                    {
                        break;
                    }
                }
            },
            async {
                async_io::Timer::after(Duration::from_secs(8)).await;
                panic!("geometry observation barrier timeout");
            },
        ));
        stream
    }
    pub(crate) fn prepare_state(&self) -> (bool, usize) {
        (
            self.service.geometry.borrow().prepare.is_some(),
            self.service.geometry_prepare_calls.get(),
        )
    }
    pub(crate) fn read_geometry(
        &self,
        mut stream: zbus::MessageStream,
    ) -> (wire::UsableGeometry, Vec<u64>, Vec<(u64, u64)>) {
        let client = self.client.clone();
        run_peer(&self.ev, async move {
            let reply = client
                .native()
                .call_method(
                    Some(":1.10"),
                    PATH,
                    Some(INTERFACE),
                    "GetUsableGeometry",
                    &(),
                )
                .await
                .unwrap();
            assert_eq!(
                reply.body().signature().to_string_no_parens(),
                "sstttba(t(ssasiiiiiiiiuub))"
            );
            let geometry = reply.body().deserialize::<wire::UsableGeometry>().unwrap();
            let serial = reply.header().reply_serial();
            let mut invalidated = vec![];
            let mut state_changed = vec![];
            loop {
                let message = stream.next().await.expect("live D-Bus stream").unwrap();
                let h = message.header();
                if h.message_type() == zbus::message::Type::Signal
                    && let Some(member) = h.member()
                {
                    match member.as_str() {
                        "UsableGeometryInvalidated" => {
                            assert_eq!(message.body().signature().to_string_no_parens(), "t");
                            invalidated.push(message.body().deserialize::<(u64,)>().unwrap().0);
                        }
                        "StateChanged" => {
                            state_changed.push(message.body().deserialize::<(u64, u64)>().unwrap());
                        }
                        _ => {}
                    }
                }
                if h.message_type() == zbus::message::Type::MethodReturn
                    && h.reply_serial() == serial
                {
                    break;
                }
            }
            (geometry, invalidated, state_changed)
        })
    }
    pub(crate) fn geometry_reply(&self) -> zbus::Result<zbus::Message> {
        let client = self.client.clone();
        run_peer(&self.ev, async move {
            client
                .native()
                .call_method(
                    Some(":1.10"),
                    PATH,
                    Some(INTERFACE),
                    "GetUsableGeometry",
                    &(),
                )
                .await
        })
    }
    pub(crate) fn read_state(&self, mut stream: zbus::MessageStream) -> (Vec<u8>, Vec<(u64, u64)>) {
        let client = self.client.clone();
        run_peer(&self.ev, async move {
            let reply = client
                .native()
                .call_method(Some(":1.10"), PATH, Some(INTERFACE), "GetState", &())
                .await
                .unwrap();
            // The actual reply body stays byte-identical, including tuple
            // fields not expressible as a std PartialEq/Debug tuple.
            let bytes = reply.body().data().bytes().to_vec();
            assert!(reply.body().deserialize::<wire::State>().is_ok());
            let serial = reply.header().reply_serial();
            let mut changed = vec![];
            loop {
                let message = stream.next().await.expect("live D-Bus stream").unwrap();
                let h = message.header();
                if h.message_type() == zbus::message::Type::Signal
                    && h.member().is_some_and(|m| m.as_str() == "StateChanged")
                {
                    changed.push(message.body().deserialize::<(u64, u64)>().unwrap());
                }
                if h.message_type() == zbus::message::Type::MethodReturn
                    && h.reply_serial() == serial
                {
                    break;
                }
            }
            (bytes, changed)
        })
    }
}
impl Drop for GeometryPeer {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

struct Fixture {
    service: Rc<DisplayConfigService>,
    client: Connection,
    main: MainLoop,
    manager: Rc<DisplayManager>,
    controller: Rc<DisplayConfigurationController>,
    delegate: Rc<FakeDelegate>,
    active: Rc<Cell<bool>>,
    uid: Arc<AtomicU32>,
    calls: Arc<AtomicU32>,
    directory: std::path::PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let (fixture, server) = Self::unregistered();
        assert!(
            fixture
                .service
                .register_service_inner(server, SERVICE, ":1.11")
        );
        fixture
    }
    fn unregistered() -> (Self, Connection) {
        let main = MainLoop::new().unwrap();
        let manager = Rc::new(DisplayManager::default());
        let delegate = Rc::new(FakeDelegate::default());
        let directory = std::env::temp_dir().join(format!("lawn-service-{}", Uuid::generate()));
        std::fs::create_dir_all(&directory).unwrap();
        let controller = DisplayConfigurationController::new(
            main.event_loop(),
            manager.clone(),
            delegate.clone(),
            DisplayPreferences::new(directory.join("display.json")),
        );
        let active = Rc::new(Cell::new(false));
        let observed = active.clone();
        let service = DisplayConfigService::new(
            main.event_loop(),
            manager.clone(),
            controller.clone(),
            Rc::new(move || observed.get()),
        );
        let uid = Arc::new(AtomicU32::new(rustix::process::getuid().as_raw()));
        let calls = Arc::new(AtomicU32::new(0));
        let (server, client) = peer_pair(&uid, &calls);
        (
            Self {
                service,
                client,
                main,
                manager,
                controller,
                delegate,
                active,
                uid,
                calls,
                directory,
            },
            server,
        )
    }
    fn run<T: Send + 'static>(&self, future: impl Future<Output = T> + Send + 'static) -> T {
        run_peer(self.main.event_loop(), future)
    }
    fn call<B, R>(&self, method: &'static str, body: B) -> std::result::Result<R, Error>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
        R: for<'a> zbus::zvariant::DynamicDeserialize<'a> + Send + 'static,
    {
        let client = self.client.clone();
        self.run(async move {
            client
                .proxy(":1.10", PATH, INTERFACE)
                .call(method, &body)
                .await
        })
    }
    fn install(&self, internal: bool, external: bool, active: Option<(bool, bool)>) {
        let mut displays = vec![];
        let mode = DisplayMode {
            pixel_size: Size::new(1920, 1080),
            refresh_millihz: 60000,
            pixel_clock_khz: 148500,
            horizontal_total: 2200,
            vertical_total: 1125,
            flags: 0,
            name: "mode".into(),
            preferred: true,
        };
        for (name, kind, enabled) in [
            ("internal", DisplayConnectionType::Internal, internal),
            ("external", DisplayConnectionType::External, external),
        ] {
            if enabled {
                displays.push(DisplaySnapshot {
                    session_id: DisplayId::new(name),
                    persistent_key: format!("edid-{name}"),
                    port_key: format!("port-{name}"),
                    connector_name: name.into(),
                    device_path: "/dev/dri/card0".into(),
                    connection_type: kind,
                    physical_size_mm: Size::new(600, 340),
                    modes: vec![mode.clone()],
                    current_mode: Some(mode.clone()),
                    capabilities: DisplayCapability::Power.into(),
                    ..Default::default()
                });
            }
        }
        assert!(self.manager.install_hardware(
            HardwareSnapshot {
                compositor_instance_id: "instance".into(),
                seat_id: "seat0".into(),
                topology_generation: 1,
                displays: displays.clone()
            },
            None
        ));
        if let Some((i, e)) = active {
            let logical_displays: Vec<_> = displays
                .iter()
                .filter(|d| {
                    if d.connection_type == DisplayConnectionType::Internal {
                        i
                    } else {
                        e
                    }
                })
                .enumerate()
                .map(|(index, d)| {
                    let bounds = Rect::new(index as i32 * 1920, 0, 1920, 1080);
                    LogicalDisplay {
                        id: d.session_id.clone(),
                        destinations: vec![d.session_id.clone()],
                        wayland_name: d.connector_name.clone(),
                        bounds,
                        work_area: bounds,
                        primary: index == 0,
                        ..Default::default()
                    }
                })
                .collect();
            let placements = if logical_displays.len() == 2 {
                vec![DisplayPlacement {
                    display: DisplayId::new("external"),
                    parent: DisplayId::new("internal"),
                    edge: LayoutEdge::Right,
                    offset: 0,
                }]
            } else {
                vec![]
            };
            assert!(self.manager.install_applied(
                AppliedConfiguration {
                    compositor_instance_id: "instance".into(),
                    topology_generation: 1,
                    revision: 1,
                    physical_displays: displays,
                    logical_displays,
                    placements
                },
                None
            ));
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}
#[test]
fn failed_registration_withdraws_export_and_allows_retry() {
    let (f, server) = Fixture::unregistered();
    // Invalid well-known name fails real zbus RequestName validation even
    // on our isolated authenticated peer; Object::publish succeeded first.
    assert!(
        !f.service
            .register_service_inner(server.clone(), "invalid", ":1.11")
    );
    assert!(f.service.object.borrow().is_none());
    assert!(f.service.connection.borrow().is_none());
    assert!(f.service.service_name.borrow().is_empty());
    assert!(f.service.owner_changes.borrow().is_null());
    assert!(matches!(
        async_io::block_on(
            server
                .native()
                .object_server()
                .interface::<_, WireService>(PATH)
        ),
        Err(zbus::Error::InterfaceNotFound)
    ));
    // A valid later request must reuse the exact same path and connection.
    assert!(f.service.register_service_inner(server, SERVICE, ":1.11"));
    let xml = f.run({
        let client = f.client.clone();
        async move {
            client
                .proxy(":1.10", PATH, INTERFACE)
                .introspect()
                .await
                .unwrap()
        }
    });
    assert!(xml.contains(INTERFACE));
}

#[test]
fn lawn_interface_is_published_without_cutefish_alias() {
    let f = Fixture::new();
    assert_eq!(
        f.service.service_name.borrow().as_str(),
        "ru.medusium.lawn.DisplayConfig"
    );
    let client = f.client.clone();
    let xml = f.run(async move {
        client
            .proxy(
                ":1.10",
                "/ru/medusium/lawn/DisplayConfig",
                "ru.medusium.lawn.DisplayConfig1",
            )
            .introspect()
            .await
            .unwrap()
    });
    assert!(xml.contains("ru.medusium.lawn.DisplayConfig1"));
    assert!(!xml.contains("org.cutefish.DisplayConfig1"));
    let client = f.client.clone();
    let legacy = f.run(async move {
        client
            .proxy(
                ":1.10",
                "/org/cutefish/DisplayConfig1",
                "org.cutefish.DisplayConfig1",
            )
            .call::<_, wire::State>("GetState", &())
            .await
    });
    assert!(legacy.is_err());
}

// Characterize the two existing geometry contracts before changing an IPC
// interface. This fixture uses the real DisplayManager, WindowManager zone
// reducer and D-Bus GetState/StateChanged endpoint. It does not simulate a
// physical KMS modeset or claim that a Wayland surface has been reconfigured.
#[test]
fn display_state_is_base_geometry_while_live_work_areas_change() {
    use crate::{
        compositor::{fence_watch::SurfaceDispatcher, output_scale::OutputScale},
        input::seat::Seat,
        scene::scene::Scene,
        wm::{layer_shell::Margins, window_manager::WindowManager},
    };
    use std::collections::BTreeMap;

    let f = Fixture::new();
    f.install(true, true, Some((true, true)));
    let a = Rect::new(0, 0, 1920, 1080);
    let b = Rect::new(1920, 0, 720, 1280);
    let mut applied = f.manager.applied().unwrap();
    applied.revision = 2;
    let other = applied
        .logical_displays
        .iter_mut()
        .find(|logical| logical.id == DisplayId::new("external"))
        .unwrap();
    other.bounds = b;
    other.work_area = b;
    other.scale = OutputScale::from_numerator(180).unwrap();
    other.rotation = DisplayRotation::Rotate90;
    assert!(f.manager.install_applied(applied.clone(), None));

    let scene = Scene::default();
    scene.set_size(Size::new(2640, 1280));
    let tree = SurfaceDispatcher::with_surface_container(f.main.event_loop().clone(), scene.root());
    let wm = WindowManager::new(tree.clone(), f.main.event_loop().clone(), Some(Seat::new()));
    tree.mutate(|t| {
        wm.set_display_manager(t, Some(&f.manager));
        wm.set_output_bounds(t, Rect::new(0, 0, 2640, 1280));
    })
    .unwrap();

    fn logical_row<'a>(state: &'a wire::State, name: &str) -> &'a wire::LogicalDisplay {
        state.5.iter().find(|row| row.1 == name).unwrap()
    }
    // The physical/logical wire tuples exceed the arity of Rust's standard
    // Debug and PartialEq implementations. Compare every field, including
    // destination IDs, mode details, ordering, and preview state.
    fn assert_same_state(a: &wire::State, b: &wire::State) {
        assert_eq!(
            (&a.0, &a.1, a.2, a.3, &a.6, &a.7, a.8),
            (&b.0, &b.1, b.2, b.3, &b.6, &b.7, b.8)
        );
        assert_eq!(a.4.len(), b.4.len());
        for (a, b) in a.4.iter().zip(&b.4) {
            assert_eq!(
                (&a.0, &a.1, &a.2, &a.3, &a.4, &a.5, &a.6, &a.7, &a.8, &a.9),
                (&b.0, &b.1, &b.2, &b.3, &b.4, &b.5, &b.6, &b.7, &b.8, &b.9)
            );
            assert_eq!(
                (a.10, a.11, a.12, a.13, a.14, &a.15),
                (b.10, b.11, b.12, b.13, b.14, &b.15)
            );
        }
        assert_eq!(a.5.len(), b.5.len());
        for (a, b) in a.5.iter().zip(&b.5) {
            assert_eq!((&a.0, &a.1, &a.2), (&b.0, &b.1, &b.2));
            assert_eq!(
                (a.3, a.4, a.5, a.6, a.7, a.8, a.9, a.10, a.11, a.12, a.13),
                (b.3, b.4, b.5, b.6, b.7, b.8, b.9, b.10, b.11, b.12, b.13)
            );
        }
    }
    let areas = || {
        wm.output_areas()
            .into_iter()
            .map(|area| (area.name, (area.bounds, area.work_area, area.scale)))
            .collect::<BTreeMap<_, _>>()
    };

    // A reply on the same connection is the ordering barrier: StateChanged
    // is emitted synchronously by the actual service, not sampled with a
    // timer or inferred from a mock transport. Subscribe before each mutation.
    let read_state = |mut stream: zbus::MessageStream| {
        let client = f.client.clone();
        f.run(async move {
            let reply = client
                .native()
                .call_method(Some(":1.10"), PATH, Some(INTERFACE), "GetState", &())
                .await
                .unwrap();
            let state = reply.body().deserialize::<wire::State>().unwrap();
            let serial = reply.header().reply_serial();
            let mut changed = vec![];
            loop {
                let message = stream.next().await.expect("live D-Bus stream").unwrap();
                let h = message.header();
                if h.message_type() == zbus::message::Type::Signal
                    && h.member().is_some_and(|m| m.as_str() == "StateChanged")
                {
                    changed.push(message.body().deserialize::<(u64, u64)>().unwrap());
                }
                if h.message_type() == zbus::message::Type::MethodReturn
                    && h.reply_serial() == serial
                {
                    break;
                }
            }
            (state, changed)
        })
    };

    let initial = f.call::<_, wire::State>("GetState", ()).unwrap();
    assert_eq!(
        (initial.0.as_str(), initial.1.as_str(), initial.2, initial.3),
        ("instance", "seat0", 1, 2)
    );
    assert_eq!(areas()["internal"], (a, a, 1.0));
    assert_eq!(areas()["external"], (b, b, 1.5));
    let row = logical_row(&initial, "external");
    assert_eq!(row.0, "external");
    assert_eq!(row.2, ["external"]);
    assert_eq!((row.3, row.4, row.5, row.6), (1920, 0, 720, 1280));
    assert_eq!((row.7, row.8, row.9, row.10), (1920, 0, 720, 1280));
    assert_eq!((row.11, row.12), (180, DisplayRotation::Rotate90.raw()));
    let row = logical_row(&initial, "internal");
    assert_eq!(row.0, "internal");
    assert_eq!((row.7, row.8, row.9, row.10), (0, 0, 1920, 1080));

    // The layer owner publishes its ordinary and overview margin aggregates
    // through set_layer_zone_views. Here set_layer_zones is the existing
    // wrapper passing the same margins for both; it exercises that reducer
    // without recreating the Wayland layer owner's surface lifecycle.
    let zones = BTreeMap::from([
        (
            "internal".to_owned(),
            Margins {
                top: 32,
                ..Default::default()
            },
        ),
        (
            "external".to_owned(),
            Margins {
                bottom: 40,
                ..Default::default()
            },
        ),
    ]);
    let stream = zbus::MessageStream::from(f.client.native());
    tree.mutate(|t| wm.set_layer_zones(t, zones.clone()))
        .unwrap();
    assert_eq!(areas()["internal"], (a, Rect::new(0, 32, 1920, 1048), 1.0));
    assert_eq!(areas()["external"], (b, Rect::new(1920, 0, 720, 1240), 1.5));
    let (reserved, notifications) = read_state(stream);
    assert!(notifications.is_empty());
    // The existing wire snapshot remains base geometry, not live reserved
    // work area, although the real WindowManager above has changed.
    assert_same_state(&reserved, &initial);
    assert_eq!(f.manager.applied().unwrap().revision, 2);

    // Remove only B's reservation. Neither its unchanged output identity nor
    // A's reserved work area is reconstructed from an applied KMS revision.
    let a_only = BTreeMap::from([("internal".to_owned(), zones["internal"])]);
    let stream = zbus::MessageStream::from(f.client.native());
    tree.mutate(|t| wm.set_layer_zones(t, a_only)).unwrap();
    assert_eq!(areas()["external"], (b, b, 1.5));
    assert_eq!(areas()["internal"].1, Rect::new(0, 32, 1920, 1048));
    let (unreserved, notifications) = read_state(stream);
    assert!(notifications.is_empty());
    assert_same_state(&unreserved, &initial);

    // Positive wire control: replacing an actual logical identity at the same
    // connector name advances topology and emits real StateChanged events.
    // B's reservation was withdrawn above, modeling a settled layer-owner
    // aggregate. This is not proof of automatic Wayland reflow on hotplug.
    let stream = zbus::MessageStream::from(f.client.native());
    let mut hardware = f.manager.hardware().unwrap();
    hardware.topology_generation += 1;
    let replacement = hardware
        .displays
        .iter_mut()
        .find(|d| d.session_id == DisplayId::new("external"))
        .unwrap();
    replacement.session_id = DisplayId::new("replacement");
    replacement.persistent_key = "edid-replacement".into();
    assert!(f.manager.install_hardware(hardware.clone(), None));
    assert!(
        wm.output_areas().is_empty(),
        "no fabricated fallback while applied topology is absent"
    );
    applied.topology_generation = hardware.topology_generation;
    applied.revision = 1;
    applied.physical_displays = hardware.displays;
    let other = applied
        .logical_displays
        .iter_mut()
        .find(|d| d.wayland_name == "external")
        .unwrap();
    other.id = DisplayId::new("replacement");
    other.destinations = vec![other.id.clone()];
    applied.placements[0].display = other.id.clone();
    assert!(f.manager.install_applied(applied, None));
    let (replaced, notifications) = read_state(stream);
    assert_eq!(notifications, [(2, 0), (2, 1)]);
    assert_eq!((replaced.2, replaced.3), (2, 1));
    assert_eq!(logical_row(&replaced, "external").0, "replacement");
    assert_eq!(logical_row(&replaced, "external").2, ["replacement"]);
    assert_eq!(areas()["external"], (b, b, 1.5));
    assert_eq!(areas()["internal"].1, Rect::new(0, 32, 1920, 1048));
}

#[test]
fn source_night_light_inactive_clamped_and_authorized() {
    let f = Fixture::new();
    let value = Rc::new(Cell::new(None));
    let v = value.clone();
    f.service
        .set_night_light_handler(Some(Rc::new(move |s, d| v.set(Some((s, d))))));
    for (input, expected) in [(0.5, 0.5), (2.5, 1.), (-1., 0.)] {
        f.call::<_, ()>("SetNightLight", (input, 1000u32)).unwrap();
        assert_eq!(value.get(), Some((expected, 1000)));
    }
    assert_eq!(
        f.call::<_, ()>("SetNightLight", (f64::NAN, 0u32))
            .unwrap_err()
            .name,
        INVALID_ARGS
    );
    let calls = f.calls.load(Ordering::SeqCst);
    assert_eq!(
        f.call::<_, String>("SetDockedLidClosed", (true,))
            .unwrap_err()
            .name,
        UNAUTHORIZED
    );
    assert_eq!(f.calls.load(Ordering::SeqCst), calls);
    f.uid.store(
        rustix::process::getuid().as_raw().wrapping_add(1),
        Ordering::SeqCst,
    );
    assert_eq!(
        f.call::<_, ()>("SetNightLight", (0.5f64, 0u32))
            .unwrap_err()
            .name,
        UNAUTHORIZED
    );
    f.active.set(true);
    assert_eq!(
        f.call::<_, String>("SetDockedLidClosed", (true,))
            .unwrap_err()
            .name,
        UNAUTHORIZED
    );
}
#[test]
fn source_docked_external_only_rejects_without_global_power() {
    let f = Fixture::new();
    f.active.set(true);
    f.install(false, true, Some((false, true)));
    for closed in [true, false] {
        let client = f.client.clone();
        let (token, signal) = f.run(async move {
            let mut stream = zbus::MessageStream::from(client.native());
            let reply = client
                .native()
                .call_method(
                    Some(":1.10"),
                    PATH,
                    Some(INTERFACE),
                    "SetDockedLidClosed",
                    &(closed,),
                )
                .await
                .unwrap();
            let token = reply.body().deserialize::<String>().unwrap();
            let serial = reply.header().reply_serial();
            let mut signal = None;
            while let Some(Ok(message)) = stream.next().await {
                let h = message.header();
                if h.message_type() == zbus::message::Type::Signal
                    && h.member()
                        .is_some_and(|m| m.as_str() == "OperationFinished")
                {
                    let row = message
                        .body()
                        .deserialize::<wire::OperationFinished>()
                        .unwrap();
                    if row.0 == token {
                        signal = Some(row);
                    }
                }
                if h.message_type() == zbus::message::Type::MethodReturn
                    && h.reply_serial() == serial
                {
                    break;
                }
            }
            (
                token,
                signal.expect("operation signal must precede method reply"),
            )
        });
        assert!(token.starts_with("rejected-"));
        assert!(!signal.1);
        assert_eq!(signal.3, DisplayErrorCode::UnsupportedProperty as u32);
        assert!(f.delegate.power.borrow().is_empty());
    }
    f.call::<_, String>("SetDisplayPower", (Vec::<String>::new(), 1u32))
        .unwrap();
    assert_eq!(*f.delegate.power.borrow(), vec![(vec![], PowerState::Off)]);
}
#[test]
fn source_docked_internal_and_external_targets_only_internal() {
    let f = Fixture::new();
    f.active.set(true);
    f.install(true, true, Some((true, true)));
    for closed in [true, false] {
        assert!(
            !f.call::<_, String>("SetDockedLidClosed", (closed,))
                .unwrap()
                .starts_with("rejected-")
        );
    }
    assert_eq!(
        *f.delegate.power.borrow(),
        vec![
            (vec![DisplayId::new("internal")], PowerState::Off),
            (vec![DisplayId::new("internal")], PowerState::On)
        ]
    );
}
#[test]
fn source_docked_without_available_external_or_applied_state() {
    let f = Fixture::new();
    f.active.set(true);
    assert!(
        f.call::<_, String>("SetDockedLidClosed", (true,))
            .unwrap()
            .starts_with("rejected-")
    );
    f.install(true, true, None);
    assert!(
        f.call::<_, String>("SetDockedLidClosed", (true,))
            .unwrap()
            .starts_with("rejected-")
    );
    assert!(f.delegate.power.borrow().is_empty());
    drop(f);
    let f = Fixture::new();
    f.active.set(true);
    f.install(true, true, Some((true, false)));
    assert!(
        f.call::<_, String>("SetDockedLidClosed", (true,))
            .unwrap()
            .starts_with("rejected-")
    );
    assert!(f.delegate.power.borrow().is_empty());
    f.call::<_, String>("SetDockedLidClosed", (false,)).unwrap();
    assert_eq!(
        *f.delegate.power.borrow(),
        vec![(vec![DisplayId::new("internal")], PowerState::On)]
    );
}
#[test]
fn source_service_reply_signature_and_introspection() {
    let f = Fixture::new();
    let client = f.client.clone();
    let (sig, geometry_sig, unknown, xml) = f.run(async move {
        let reply = client
            .native()
            .call_method(Some(":1.10"), PATH, Some(INTERFACE), "GetState", &())
            .await
            .unwrap();
        let sig = reply.body().signature().to_string_no_parens();
        let geometry = client
            .native()
            .call_method(
                Some(":1.10"),
                PATH,
                Some(INTERFACE),
                "GetUsableGeometry",
                &(),
            )
            .await
            .unwrap();
        let geometry_sig = geometry.body().signature().to_string_no_parens();
        let unknown = geometry
            .body()
            .deserialize::<wire::UsableGeometry>()
            .unwrap();
        let xml = client
            .proxy(":1.10", PATH, INTERFACE)
            .introspect()
            .await
            .unwrap();
        (sig, geometry_sig, unknown, xml)
    });
    assert_eq!(
        sig,
        "sstta(sssssssasssiiuuua(iiiiiiubbs))a(ssasiiiiiiiiuub)a(ssui)st"
    );
    assert_eq!(geometry_sig, "sstttba(t(ssasiiiiiiiiuub))");
    assert_eq!((&unknown.0, &unknown.1), (&String::new(), &String::new()));
    assert!(unknown.2 > 0);
    assert_eq!((unknown.3, unknown.4, unknown.5), (0, 0, false));
    assert!(unknown.6.is_empty());
    let method = xml
        .split("<method name=\"GetUsableGeometry\">")
        .nth(1)
        .expect("additive geometry method")
        .split("</method>")
        .next()
        .unwrap();
    for name in [
        "instanceId",
        "seatId",
        "geometryRevision",
        "topologyGeneration",
        "appliedRevision",
        "available",
        "outputs",
    ] {
        assert!(
            method.contains(&format!("name=\"{name}\"")),
            "{name}: {method}"
        );
    }
    let signal = xml
        .split("<signal name=\"UsableGeometryInvalidated\">")
        .nth(1)
        .expect("additive invalidation signal")
        .split("</signal>")
        .next()
        .unwrap();
    assert!(signal.contains("name=\"geometryRevision\""));
    assert!(signal.contains("type=\"t\""));
    assert!(xml.contains("<signal name=\"StateChanged\">"));
    for name in [
        "displays",
        "operationToken",
        "physicalDisplays",
        "previewDeadlineMs",
        "strength",
        "affectedDisplayIds",
        "deadlineMs",
    ] {
        assert!(xml.contains(&format!("name=\"{name}\"")), "{name}: {xml}");
    }
}
#[test]
fn source_hdr_status_and_color_diagnostics_are_distinct() {
    let f = Fixture::new();
    f.active.set(true);
    f.install(false, true, None);
    let state = Rc::new(RefCell::new(HdrOutputState {
        supported: true,
        status: HdrStatus::Off,
        peak_luminance: 1000,
        ..Default::default()
    }));
    let r = state.clone();
    let w = state.clone();
    let writes = Rc::new(Cell::new(0));
    let c = writes.clone();
    f.service.set_hdr_handlers(
        Some(Rc::new(move |_| r.borrow().clone())),
        Some(Rc::new(move |_, enabled| {
            c.set(c.get() + 1);
            let mut state = w.borrow_mut();
            state.requested = enabled;
            state.status = if enabled {
                HdrStatus::Requested
            } else {
                HdrStatus::Off
            };
            state.detail = if enabled {
                "Waiting for verified output".into()
            } else {
                String::new()
            };
            HdrRequestResult {
                accepted: true,
                state: state.clone(),
            }
        })),
    );
    let client = f.client.clone();
    let (accepted, row): (bool, wire::HdrState) = f.run(async move {
        let mut stream = zbus::MessageStream::from(client.native());
        let reply = client
            .native()
            .call_method(
                Some(":1.10"),
                PATH,
                Some(INTERFACE),
                "SetHdrEnabled",
                &("external", true),
            )
            .await
            .unwrap();
        assert_eq!(reply.body().signature().to_string_no_parens(), "b(sbbbss)");
        let result = reply
            .body()
            .deserialize::<(bool, wire::HdrState)>()
            .unwrap();
        let serial = reply.header().reply_serial();
        let mut replied = false;
        while let Some(Ok(message)) = stream.next().await {
            let h = message.header();
            if h.message_type() == zbus::message::Type::MethodReturn && h.reply_serial() == serial {
                replied = true;
            }
            if h.message_type() == zbus::message::Type::Signal
                && h.member()
                    .is_some_and(|m| m.as_str() == "OutputColorChanged")
            {
                assert!(replied, "source color notification is sent after the reply");
                assert_eq!(message.body().deserialize::<String>().unwrap(), "external");
                break;
            }
        }
        assert!(replied);
        result
    });
    assert!(accepted && row.1 && row.2 && !row.3);
    assert_eq!(row.4, "requested");
    assert_eq!(
        f.call::<_, Vec<wire::HdrState>>("GetHdrState", ()).unwrap(),
        vec![row]
    );
    let json: String = f.call("GetOutputColorState", ()).unwrap();
    let doc = Value::parse(&json).unwrap();
    let rows = doc["outputs"].to_array();
    let row = &rows[0];
    assert_eq!(row["linkBitsPerChannel"], Value::Null);
    assert_eq!(row["scanoutBitsPerChannel"], Value::Null);
    assert_eq!(row["effectiveReferenceWhite"], Value::Null);
    assert_eq!(row["targetPeakLuminance"], Value::Number(1000.));
    f.controller.set_topology_pending(true);
    assert!(
        !f.call::<_, (bool, wire::HdrState)>("SetHdrEnabled", ("external", false))
            .unwrap()
            .0
    );
    assert_eq!(writes.get(), 1);
    f.controller.set_topology_pending(false);
    let (accepted, row) = f
        .call::<_, (bool, wire::HdrState)>("SetHdrEnabled", ("external", false))
        .unwrap();
    assert!(accepted && !row.2 && !row.3);
    assert_eq!(row.4, "off");
    for id in ["", "not-a-display"] {
        assert_eq!(
            f.call::<_, (bool, wire::HdrState)>("SetHdrEnabled", (id, true))
                .unwrap_err()
                .name,
            INVALID_ARGS
        );
    }
    assert_eq!(writes.get(), 2);
    assert_eq!(
        f.call::<_, String>(
            "PreviewOutputColor",
            ("stale", 1u64, 0u64, "external", true, 203i32)
        )
        .unwrap_err()
        .name,
        STALE
    );
    assert_eq!(
        f.call::<_, String>(
            "PreviewOutputColor",
            ("instance", 1u64, 0u64, "external", true, 401i32)
        )
        .unwrap_err()
        .name,
        INVALID_ARGS
    );
}

#[test]
fn source_preview_owner_disappearing_rolls_back_over_real_dbus_signal() {
    let f = Fixture::new();
    f.active.set(true);
    f.install(false, true, Some((false, true)));
    let body: wire::Configuration = (
        "instance".into(),
        1,
        1,
        vec![(
            "external".into(),
            true,
            (
                1920,
                1080,
                60000,
                148500,
                2200,
                1125,
                0,
                true,
                "mode".into(),
            ),
            120,
            0,
        )],
        "external".into(),
        vec![],
        vec![],
    );
    let token: String = f.call("ApplyConfiguration", body).unwrap();
    assert!(token.starts_with("apply-"));
    let preview = f.controller.preview_token();
    assert!(!preview.is_empty());
    assert_eq!(f.manager.applied().unwrap().revision, 2);
    // The authenticated peer is the test bus authority. Ignore ownership
    // changes with an owner still present, then process its disappearance.
    let client = f.client.clone();
    f.run(async move {
        client
            .emit_signal(
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "NameOwnerChanged",
                &(":1.11", ":1.11", ":1.12"),
            )
            .await
            .unwrap();
    });
    let end = Instant::now() + Duration::from_millis(30);
    while Instant::now() < end {
        f.main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(f.controller.preview_token(), preview);
    let client = f.client.clone();
    f.run(async move {
        client
            .emit_signal(
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "NameOwnerChanged",
                &(":1.11", ":1.11", ""),
            )
            .await
            .unwrap();
    });
    let end = Instant::now() + Duration::from_secs(3);
    while !f.controller.preview_token().is_empty() {
        f.main.event_loop().dispatch().unwrap();
        assert!(
            Instant::now() < end,
            "owner-disconnected signal did not clear preview"
        );
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(f.manager.applied().unwrap().revision, 3);
}

// tools/displayctl.cpp integration, source tests/displayctl_tool_test.cpp.
// This reuses the real DisplayConfigService fake-native delegate and closed
// authenticated peer; never connects to or modifies any real display.
use crate::tools::displayctl::{self, PreviewDecision};
impl Fixture {
    fn install_tool_output(&self) {
        let mode = DisplayMode {
            pixel_size: Size::new(1920, 1080),
            refresh_millihz: 60000,
            pixel_clock_khz: 148500,
            horizontal_total: 2020,
            vertical_total: 1130,
            flags: 0,
            preferred: true,
            name: "mode".into(),
        };
        let id = DisplayId::new("internal");
        let output = DisplaySnapshot {
            session_id: id.clone(),
            persistent_key: "edid-internal".into(),
            port_key: "port-internal".into(),
            connector_name: "internal".into(),
            device_path: "/dev/dri/card0".into(),
            physical_size_mm: Size::new(600, 340),
            connection_type: DisplayConnectionType::Internal,
            modes: vec![mode.clone()],
            current_mode: Some(mode),
            capabilities: DisplayCapability::Scale | DisplayCapability::Power,
            ..Default::default()
        };
        assert!(self.manager.install_hardware(
            HardwareSnapshot {
                compositor_instance_id: "instance".into(),
                seat_id: "seat0".into(),
                topology_generation: 3,
                displays: vec![output.clone()]
            },
            None
        ));
        let bounds = Rect::new(0, 0, 1920, 1080);
        assert!(self.manager.install_applied(
            AppliedConfiguration {
                compositor_instance_id: "instance".into(),
                topology_generation: 3,
                revision: 7,
                physical_displays: vec![output],
                logical_displays: vec![LogicalDisplay {
                    id: id.clone(),
                    destinations: vec![id],
                    wayland_name: "eDP-1".into(),
                    bounds,
                    work_area: bounds,
                    primary: true,
                    ..Default::default()
                }],
                placements: vec![]
            },
            None
        ));
        self.active.set(true);
        std::fs::write(self.directory.join("request.json"),r#"{"instanceId":"instance","topologyGeneration":"3","appliedRevision":"7","primary":"internal","displays":[{"id":"internal","enabled":true,"scale120":150,"mode":{"width":1920,"height":1080,"refreshMilliHz":60000,"pixelClockKHz":148500,"horizontalTotal":2020,"verticalTotal":1130,"flags":0,"name":"mode","preferred":true}}]}"#).unwrap();
    }
    fn run_displayctl(
        &self,
        args: Vec<String>,
        json: bool,
        answer: Option<PreviewDecision>,
    ) -> (i32, String, String) {
        let client = self.client.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let code = async_io::block_on(displayctl::run(
                &client,
                ":1.10",
                &args,
                json,
                &mut out,
                &mut err,
                |deadline, _| {
                    assert!(deadline > displayctl::now_ms());
                    answer.expect("only interactive tests may prompt")
                },
                Duration::from_secs(3),
            ));
            tx.send((
                code,
                String::from_utf8(out).unwrap(),
                String::from_utf8(err).unwrap(),
            ))
            .unwrap();
        });
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            match rx.try_recv() {
                Ok(result) => {
                    worker.join().unwrap();
                    return result;
                }
                Err(mpsc::TryRecvError::Disconnected) => panic!("displayctl worker failed"),
                _ => (),
            };
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end, "displayctl timeout");
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn config_args(&self, command: &str) -> Vec<String> {
        vec![
            command.into(),
            self.directory
                .join("request.json")
                .to_string_lossy()
                .into_owned(),
        ]
    }
}
#[test]
fn displayctl_method_reply_token_does_not_mean_operation_succeeded() {
    let f = Fixture::new();
    f.active.set(true);
    std::fs::write(f.directory.join("request.json"), "{}").unwrap();
    let (code, out, err) = f.run_displayctl(f.config_args("test"), false, None);
    assert_eq!(code, 1, "{err}");
    assert!(out.is_empty());
    assert!(err.contains("No display hardware state"), "{err}");
}
#[test]
fn displayctl_preview_confirmation_and_decline_keep_same_peer() {
    for keep in [false, true] {
        let f = Fixture::new();
        f.install_tool_output();
        let (code, out, err) = f.run_displayctl(
            f.config_args("apply"),
            false,
            Some(if keep {
                PreviewDecision::Confirm
            } else {
                PreviewDecision::Revert
            }),
        );
        assert_eq!(code, if keep { 0 } else { 1 }, "{err}");
        if keep {
            assert!(out.starts_with("apply-"), "{out}");
        } else {
            assert!(err.contains("not saved"), "{err}");
            assert!(out.is_empty());
        }
        assert!(f.controller.preview_token().is_empty());
        assert_eq!(f.directory.join("display.json").exists(), keep);
        assert_eq!(
            f.manager.applied().unwrap().logical_displays[0]
                .scale
                .numerator(),
            if keep { 150 } else { 120 }
        );
    }
}
#[test]
fn displayctl_color_details_exact_filter_and_color_preview_decision() {
    let f = Fixture::new();
    f.install_tool_output();
    let (code, out, err) = f.run_displayctl(vec!["hdr".into(), "internal".into()], true, None);
    assert_eq!(code, 0, "{err}");
    let json = Value::parse(&out).unwrap();
    assert_eq!(json["outputs"].size(), 1);
    let output = &json["outputs"].to_array()[0];
    assert_eq!(output["id"].as_str(""), "internal");
    assert_eq!(output["linkBitsPerChannel"], Value::Null);
    for keep in [false, true] {
        let (code, out, err) = f.run_displayctl(
            ["hdr", "preview", "internal", "on", "260"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            false,
            Some(if keep {
                PreviewDecision::Confirm
            } else {
                PreviewDecision::Revert
            }),
        );
        assert_eq!(code, if keep { 0 } else { 1 }, "{err}\n{out}");
        assert!(f.controller.preview_token().is_empty());
        let a = f.manager.applied().unwrap();
        assert_eq!(a.physical_displays[0].color.hdr, keep);
        assert_eq!(
            a.physical_displays[0].color.reference_white,
            if keep { 260 } else { 203 }
        );
        assert_eq!(f.directory.join("display.json").exists(), keep);
    }
}
#[test]
fn displayctl_list_outputs_and_large_string_counters() {
    let f = Fixture::new();
    f.install_tool_output();
    let (code, out, err) = f.run_displayctl(vec!["list".into()], false, None);
    assert_eq!(code, 0, "{err}");
    let json = Value::parse(&out).unwrap();
    assert_eq!(json["instanceId"].as_str(""), "instance");
    assert_eq!(json["topologyGeneration"].as_str(""), "3");
    assert_eq!(json["appliedRevision"].as_str(""), "7");
    let p = &json["physicalDisplays"].to_array()[0];
    assert_eq!(p["id"].as_str(""), "internal");
    assert!(p["modes"].to_array()[0]["current"].to_bool(false));
    let row = &json["logicalDisplays"].to_array()[0];
    assert_eq!(row["name"].as_str(""), "eDP-1");
    assert_eq!(row["width"].to_int(0), 1920);
    let parsed=displayctl::parse_configuration(r#"{"topologyGeneration":"18446744073709551615","appliedRevision":"9007199254740993","displays":[{"scale120":120.5,"mode":{"width":99999999999999}},{"enabled":false,"scale120":200}]}"#).unwrap();
    assert_eq!((parsed.1, parsed.2), (u64::MAX, 9007199254740993));
    assert_eq!(parsed.3[0].3, 120);
    assert_eq!(parsed.3[0].2.0, 0);
    assert!(parsed.3[0].1);
    assert!(!parsed.3[1].1);
    assert_eq!(parsed.3[1].3, 200);
}
