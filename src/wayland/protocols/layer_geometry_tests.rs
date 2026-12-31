//! Source-owner geometry observation contracts. Real output globals and
//! LayerRegistry reflow; the socketpair integration suite separately covers
//! mapped client reservations and actual old-role closure on replacement.
use super::*;
use crate::{
    compositor::{
        output::{Output, OutputTransform, OutputView},
        output_scale::OutputScale,
    },
    core::main_loop::MainLoop,
    display::{
        display_manager::DisplayManager,
        display_runtime::initialize_virtual,
        display_types::{DisplayId, DisplayRotation},
    },
    input::{input_manager::InputManager, seat::Seat},
    scene::scene::Scene,
};

struct Fixture {
    main: MainLoop,
    _scene: Scene,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    display: Rc<DisplayManager>,
    server: Rc<Server<ProtocolState>>,
    outputs: OutputRegistry,
    models: [Output; 2],
    globals: [OutputId; 2],
}
impl Fixture {
    fn new(late_registry: bool) -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let manager = WindowManager::new(
            dispatcher.clone(),
            main.event_loop().clone(),
            Some(seat.clone()),
        );
        let input = InputManager::new(seat, dispatcher.clone(), main.event_loop().clone());
        let display = Rc::new(DisplayManager::default());
        let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
        let outputs = server.with_state(|state| state.outputs.clone()).unwrap();
        if !late_registry {
            create_layer_shell_global(&server, &manager).unwrap();
        }
        let mut models = [
            Output {
                name: "settled-A".into(),
                model: "settled-A".into(),
                pixel_size: Size::new(1000, 800),
                logical_extent: Size::new(1000, 800),
                physical_size_mm: Size::new(265, 212),
                refresh_milli_hz: 60000,
                preferred: true,
                ..Default::default()
            },
            Output {
                name: "settled-B".into(),
                model: "settled-B".into(),
                position: Point::new(1000, 0),
                pixel_size: Size::new(900, 1200),
                logical_extent: Size::new(600, 800),
                scale: OutputScale::from_numerator(180).unwrap(),
                physical_size_mm: Size::new(240, 320),
                refresh_milli_hz: 60000,
                preferred: true,
                ..Default::default()
            },
        ];
        let globals = dispatcher
            .mutate(|t| {
                manager.set_display_manager(t, Some(&display));
                manager.set_output_bounds(t, Rect::new(0, 0, 1600, 800));
                assert!(initialize_virtual(
                    &display,
                    &mut models,
                    "settled-test",
                    &[],
                    t,
                    &input
                ));
                // All actual globals exist before the deferred manager/reflow
                // work for this complete applied configuration is drained.
                std::array::from_fn(|i| {
                    outputs.create(&server.handle(), models[i].clone(), main.event_loop())
                })
            })
            .unwrap();
        if late_registry {
            create_layer_shell_global(&server, &manager).unwrap();
        }
        Self {
            main,
            _scene: scene,
            dispatcher,
            manager,
            display,
            server,
            outputs,
            models,
            globals,
        }
    }
    fn observation(&self) -> LayerGeometryObservation {
        self.server
            .with_state(|s| s.layer_geometry_observation())
            .unwrap()
            .unwrap()
    }
    fn actual_reflow(&self) {
        let registry = self
            .server
            .with_state(|s| s.layer_shell_globals.values().next().unwrap().clone())
            .unwrap();
        self.dispatcher.mutate(|t| registry.reflow(t)).unwrap();
    }
    fn views(models: &[Output]) -> Vec<OutputView> {
        models
            .iter()
            .map(|m| OutputView {
                id: m.display_id.clone(),
                wayland_name: m.name.clone(),
                bounds: m.logical_bounds(),
                scale: m.scale,
            })
            .collect()
    }
}

#[test]
fn late_empty_owner_equal_install_and_busy_geometry_are_distinct() {
    let f = Fixture::new(true);
    let observation = f.observation();
    let settled = observation
        .current()
        .expect("positively installed late empty layer aggregate");
    assert_eq!(settled.outputs.len(), 2);
    for (row, model) in settled.outputs.iter().zip(&f.models) {
        assert_eq!(row.logical.wayland_name, model.name);
        assert_eq!(row.logical.work_area, model.logical_bounds());
    }
    f.dispatcher
        .mutate(|_| assert!(observation.current().is_none()))
        .unwrap();
    assert_eq!(observation.current(), Some(settled.clone()));

    // Independent equal installation emits no changed-zone notification, but
    // is not the actual registry-owned aggregate that was last observed.
    f.dispatcher
        .mutate(|t| f.manager.set_layer_zones(t, BTreeMap::new()))
        .unwrap();
    assert!(observation.current().is_none());
    f.actual_reflow();
    assert_eq!(observation.current(), Some(settled.clone()));
    f.actual_reflow();
    assert_eq!(observation.current(), Some(settled));
}

#[test]
fn reentrant_equal_install_does_not_become_the_outer_layer_receipt() {
    struct IndependentInstall {
        manager: Rc<WindowManager>,
        ran: Cell<bool>,
    }
    impl WindowManagerObserver for IndependentInstall {
        fn on_exclusive_zones_changed(&self, t: &mut SurfaceHierarchy) {
            if !self.ran.replace(true) {
                // The real layer owner just replaced the injected ordinary
                // margin with its actual empty aggregate. Reinstall that
                // equal aggregate independently before its callback returns.
                self.manager.set_layer_zones(t, BTreeMap::new());
            }
        }
    }
    let f = Fixture::new(false);
    let observation = f.observation();
    let initial = observation.current().unwrap();
    let independent = Rc::new(IndependentInstall {
        manager: f.manager.clone(),
        ran: Cell::new(false),
    });
    let observer: Rc<dyn WindowManagerObserver> = independent.clone();
    let id = f.manager.add_observer(&observer);
    f.dispatcher
        .mutate(|t| {
            f.manager.set_layer_zones(
                t,
                BTreeMap::from([(
                    "settled-B".to_owned(),
                    Margins {
                        bottom: 40,
                        ..Default::default()
                    },
                )]),
            )
        })
        .unwrap();
    assert!(independent.ran.get());
    assert!(
        observation.current().is_none(),
        "the newer equal install is not the outer reflow's receipt"
    );
    f.manager.remove_observer(id);
    f.actual_reflow();
    assert_eq!(observation.current(), Some(initial));
}

#[test]
fn retained_global_metadata_and_actual_same_name_replacement() {
    let mut f = Fixture::new(false);
    let observation = f.observation();
    let initial = observation
        .current()
        .expect("settled empty registry before first layer maps");
    let install = f.manager.layer_zone_install_id();
    let mut old_id = DisplayId::new(&f.models[1].display_id);
    f.display.record_hdr_preference(&old_id, true);
    let after_hdr = observation
        .current()
        .expect("HDR-only revision does not retire geometry");
    assert_eq!(after_hdr.applied_revision, initial.applied_revision + 1);
    assert_eq!(after_hdr.outputs, initial.outputs);
    assert_eq!(f.manager.layer_zone_install_id(), install);

    // The actual Wayland resource is retained even though discovery changes
    // its internal logical/destination identity. The layer inputs are the
    // same; current registry and view metadata must nevertheless agree.
    let mut hardware = f.display.hardware().unwrap();
    let mut applied = f.display.applied().unwrap();
    hardware.topology_generation += 1;
    let retained = DisplayId::new("settled-retained-b");
    hardware
        .displays
        .iter_mut()
        .find(|d| d.session_id == old_id)
        .unwrap()
        .session_id = retained.clone();
    applied.topology_generation = hardware.topology_generation;
    applied.revision = 1;
    applied.physical_displays = hardware.displays.clone();
    let logical = applied
        .logical_displays
        .iter_mut()
        .find(|d| d.id == old_id)
        .unwrap();
    logical.id = retained.clone();
    logical.destinations = vec![retained.clone()];
    applied.placements[0].display = retained.clone();
    f.models[1].display_id = retained.value().into();
    f.dispatcher
        .mutate(|t| {
            assert!(f.display.install_hardware(hardware, None));
            assert!(f.display.install_applied(applied, None));
            assert!(f.outputs.set_display_id(f.globals[1], retained.value()));
            t.set_output_views(Fixture::views(&f.models));
            assert!(observation.current().is_none());
        })
        .unwrap();
    let rebound = observation
        .current()
        .expect("same actual output object with current metadata");
    assert_eq!(rebound.outputs[1].logical.id, retained);
    assert_eq!(rebound.outputs[1].output, f.globals[1]);
    assert_eq!(f.manager.layer_zone_install_id(), install);
    old_id = retained;

    // Same resource, same logical area and legacy inputs, new metadata only.
    let mut rotated = f.display.applied().unwrap();
    rotated.revision += 1;
    rotated.logical_displays[1].rotation = DisplayRotation::Rotate180;
    f.models[1].transform = OutputTransform::Rotate180;
    f.dispatcher
        .mutate(|_| {
            assert!(f.display.install_applied(rotated, None));
            assert!(
                f.outputs
                    .update(&f.server, f.globals[1], f.models[1].clone())
            );
            assert!(observation.current().is_none());
        })
        .unwrap();
    let rotated = observation
        .current()
        .expect("retained global with unchanged layer inputs");
    assert_eq!(
        rotated.outputs[1].logical.rotation,
        DisplayRotation::Rotate180
    );
    assert_eq!(f.manager.layer_zone_install_id(), install);

    // A duplicate active name cannot justify current output membership.
    let duplicate = f
        .outputs
        .create(&f.server.handle(), f.models[1].clone(), f.main.event_loop());
    assert!(observation.current().is_none());
    assert!(f.outputs.remove(&f.server.handle(), duplicate).unwrap());
    assert!(observation.current().is_some());

    let mut hardware = f.display.hardware().unwrap();
    let mut applied = f.display.applied().unwrap();
    hardware.topology_generation += 1;
    let successor = DisplayId::new("settled-new-b");
    let physical = hardware
        .displays
        .iter_mut()
        .find(|d| d.session_id == old_id)
        .unwrap();
    physical.session_id = successor.clone();
    physical.persistent_key = "settled-new-edid".into();
    applied.revision = 1;
    applied.topology_generation = hardware.topology_generation;
    applied.physical_displays = hardware.displays.clone();
    let logical = applied
        .logical_displays
        .iter_mut()
        .find(|d| d.id == old_id)
        .unwrap();
    logical.id = successor.clone();
    logical.destinations = vec![successor.clone()];
    applied.placements[0].display = successor.clone();
    f.models[1].display_id = successor.value().to_owned();
    let old_global = f.globals[1];
    let current_global = f
        .dispatcher
        .mutate(|t| {
            assert!(f.display.install_hardware(hardware, None));
            assert!(f.display.install_applied(applied, None));
            assert!(f.outputs.remove(&f.server.handle(), old_global).unwrap());
            let replacement =
                f.outputs
                    .create(&f.server.handle(), f.models[1].clone(), f.main.event_loop());
            t.set_output_views(Fixture::views(&f.models));
            assert!(observation.current().is_none());
            replacement
        })
        .unwrap();
    let settled = observation
        .current()
        .expect("actual output replacement reflow settled");
    assert_eq!(settled.outputs[1].logical.id, successor);
    assert_eq!(settled.outputs[1].output, current_global);
    assert_ne!(current_global, old_global);
    assert_ne!(f.manager.layer_zone_install_id(), install);
}

#[test]
fn deferred_view_publication_settles_and_mirror_has_one_current_output() {
    let mut f = Fixture::new(false);
    let observation = f.observation();
    assert!(observation.current().is_some());
    let mut applied = f.display.applied().unwrap();
    applied.revision += 1;
    let new_bounds = Rect::new(1000, 16, 600, 800);
    applied.logical_displays[1].bounds = new_bounds;
    applied.logical_displays[1].work_area = new_bounds;
    applied.placements[0].offset = 16;
    assert!(f.display.install_applied(applied, None));
    // The manager has observed the changed layout, but actual views and
    // wl_output metrics have not caught up. Do not return the raw WM area.
    assert!(observation.current().is_none());
    f.models[1].position = new_bounds.top_left();
    f.dispatcher
        .mutate(|t| {
            assert!(
                f.outputs
                    .update(&f.server, f.globals[1], f.models[1].clone())
            );
            t.set_output_views(Fixture::views(&f.models));
            assert!(observation.current().is_none());
        })
        .unwrap();
    let current = observation
        .current()
        .expect("existing view notification drove actual settlement");
    assert_eq!(current.outputs[1].logical.bounds, new_bounds);
    assert_eq!(current.outputs[1].logical.work_area, new_bounds);

    let mut mirrored = f.display.applied().unwrap();
    mirrored.revision += 1;
    let second = mirrored.logical_displays.pop().unwrap();
    mirrored.logical_displays[0]
        .destinations
        .push(second.id.clone());
    mirrored.placements.clear();
    f.dispatcher
        .mutate(|t| {
            assert!(f.display.install_applied(mirrored, None));
            assert!(f.outputs.remove(&f.server.handle(), f.globals[1]).unwrap());
            t.set_output_views(Fixture::views(&f.models[..1]));
        })
        .unwrap();
    let current = observation
        .current()
        .expect("mirror names the one actual current output");
    assert_eq!(current.outputs.len(), 1);
    assert_eq!(current.outputs[0].logical.destinations.len(), 2);
    assert_eq!(current.outputs[0].output, f.globals[0]);
}

#[test]
fn extra_active_globals_and_retained_recovery_globals_are_unknown() {
    let f = Fixture::new(false);
    let observation = f.observation();
    let initial = observation.current().unwrap();
    let mut unrelated = f.models[1].clone();
    unrelated.name = "unrelated-global".into();
    unrelated.display_id = "unrelated-global".into();
    let extra = f
        .outputs
        .create(&f.server.handle(), unrelated, f.main.event_loop());
    assert!(
        observation.current().is_none(),
        "complete projection must not ignore an extra active global"
    );
    assert!(f.outputs.remove(&f.server.handle(), extra).unwrap());
    assert_eq!(observation.current(), Some(initial));

    let mut empty = f.display.applied().unwrap();
    empty.revision += 1;
    empty.logical_displays.clear();
    empty.placements.clear();
    f.dispatcher
        .mutate(|t| {
            assert!(f.display.install_applied(empty, None));
            // Native recovery may retain real globals while the applied views
            // are withdrawn. That is not a positively published empty layout.
            t.set_output_views(Vec::new());
        })
        .unwrap();
    assert!(f.outputs.metrics(f.globals[0]).is_some());
    assert!(f.outputs.metrics(f.globals[1]).is_some());
    assert!(observation.current().is_none());
    for global in f.globals {
        assert!(f.outputs.remove(&f.server.handle(), global).unwrap());
    }
    let empty = observation
        .current()
        .expect("actual zero active globals and settled empty aggregate");
    assert!(empty.outputs.is_empty());
}

#[test]
fn settled_geometry_observes_actual_mapped_layer_reservation() {
    use crate::wayland::protocols::{
        wl_compositor::create_compositor_global, wl_shm::create_shm_global,
    };
    use std::{
        fs::File,
        os::fd::AsFd,
        os::unix::net::UnixStream,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };
    use wayland_client::{
        Connection, Dispatch, Proxy, QueueHandle,
        globals::{GlobalListContents, registry_queue_init},
        protocol::{
            wl_buffer, wl_compositor, wl_output, wl_registry, wl_shm, wl_shm_pool, wl_surface,
        },
    };
    mod client_wire {
        #![allow(
            dead_code,
            non_camel_case_types,
            unused_unsafe,
            unused_variables,
            non_upper_case_globals,
            non_snake_case,
            unused_imports,
            missing_docs,
            clippy::all
        )]
        use wayland_client;
        use wayland_client::protocol::*;
        use wayland_protocols::xdg::shell::client::*;
        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            use wayland_protocols::xdg::shell::client::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/wlr-layer-shell-unstable-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/wlr-layer-shell-unstable-v1.xml");
    }
    use client_wire::{
        zwlr_layer_shell_v1 as client_shell, zwlr_layer_surface_v1 as client_surface,
    };
    #[derive(Default)]
    struct Peer {
        names: BTreeMap<u32, String>,
        configured: Option<(u32, u32, u32)>,
    }
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Peer {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    macro_rules! ignore {
        ($m:ident, $ty:ident) => {
            impl Dispatch<$m::$ty, ()> for Peer {
                fn event(
                    _: &mut Self,
                    _: &$m::$ty,
                    _: $m::Event,
                    _: &(),
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {
                }
            }
        };
    }
    ignore!(wl_compositor, WlCompositor);
    ignore!(wl_surface, WlSurface);
    ignore!(wl_shm, WlShm);
    ignore!(wl_shm_pool, WlShmPool);
    ignore!(wl_buffer, WlBuffer);
    ignore!(client_shell, ZwlrLayerShellV1);
    impl Dispatch<wl_output::WlOutput, ()> for Peer {
        fn event(
            state: &mut Self,
            output: &wl_output::WlOutput,
            event: wl_output::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_output::Event::Name { name } = event {
                state.names.insert(output.id().protocol_id(), name);
            }
        }
    }
    impl Dispatch<client_surface::ZwlrLayerSurfaceV1, ()> for Peer {
        fn event(
            state: &mut Self,
            _: &client_surface::ZwlrLayerSurfaceV1,
            event: client_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let client_surface::Event::Configure {
                serial,
                width,
                height,
            } = event
            {
                state.configured = Some((serial, width, height));
            }
        }
    }

    let f = Fixture::new(false);
    let observation = f.observation();
    let initial = observation.current().unwrap();
    create_compositor_global(&f.server.handle());
    create_shm_global(&f.server.handle());
    let (server_socket, client_socket) = UnixStream::pair().unwrap();
    f.server.insert_client(server_socket).unwrap();
    let (tx, rx) = mpsc::channel();
    let (go, wait) = mpsc::channel();
    let worker = thread::spawn(move || {
        let client = Connection::from_socket(client_socket).unwrap();
        let (globals, mut q) = registry_queue_init::<Peer>(&client).unwrap();
        let qh = q.handle();
        let mut state = Peer::default();
        let co: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let layer: client_shell::ZwlrLayerShellV1 = globals.bind(&qh, 1..=1, ()).unwrap();
        let outputs: Vec<wl_output::WlOutput> = globals
            .contents()
            .clone_list()
            .into_iter()
            .filter(|g| g.interface == "wl_output")
            .map(|g| globals.registry().bind(g.name, 4, &qh, ()))
            .collect();
        q.roundtrip(&mut state).unwrap();
        let output = outputs
            .iter()
            .find(|o| state.names[&o.id().protocol_id()] == "settled-B")
            .unwrap();
        let surface = co.create_surface(&qh, ());
        let role = layer.get_layer_surface(
            &surface,
            Some(output),
            client_shell::Layer::Top,
            "settled-reservation-test".into(),
            &qh,
            (),
        );
        role.set_size(0, 40);
        role.set_anchor(
            client_surface::Anchor::Bottom
                | client_surface::Anchor::Left
                | client_surface::Anchor::Right,
        );
        role.set_exclusive_zone(40);
        role.set_keyboard_interactivity(client_surface::KeyboardInteractivity::None);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        let (serial, width, height) = state.configured.unwrap();
        assert_eq!((width, height), (600, 40));
        tx.send(1).unwrap();
        wait.recv().unwrap();

        role.ack_configure(serial);
        let file = File::from(
            rustix::fs::memfd_create("settled-layer", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
        );
        file.set_len(600 * 40 * 4).unwrap();
        let pool = shm.create_pool(file.as_fd(), 600 * 40 * 4, &qh, ());
        let buffer = pool.create_buffer(0, 600, 40, 600 * 4, wl_shm::Format::Argb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(2).unwrap();
        wait.recv().unwrap();

        surface.attach(None, 0, 0);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(3).unwrap();
        wait.recv().unwrap();
    });
    let receive = || {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match rx.try_recv() {
                Ok(phase) => break phase,
                Err(mpsc::TryRecvError::Disconnected) => panic!("layer peer failed"),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            assert!(Instant::now() < deadline, "layer peer deadline");
            f.server.dispatch(Duration::ZERO).unwrap();
            f.server.flush().unwrap();
            thread::yield_now();
        }
    };
    assert_eq!(receive(), 1);
    assert_eq!(observation.current(), Some(initial.clone()));
    go.send(()).unwrap();
    assert_eq!(receive(), 2);
    let reserved = observation
        .current()
        .expect("actual mapped aggregate settled");
    assert_eq!(reserved.outputs[0], initial.outputs[0]);
    assert_eq!(
        reserved.outputs[1].logical.work_area,
        Rect::new(1000, 0, 600, 760)
    );
    assert_eq!(reserved.outputs[1].output, f.globals[1]);
    assert_eq!(reserved.applied_revision, initial.applied_revision);
    go.send(()).unwrap();
    assert_eq!(receive(), 3);
    assert_eq!(observation.current(), Some(initial));
    go.send(()).unwrap();
    worker.join().unwrap();
}
