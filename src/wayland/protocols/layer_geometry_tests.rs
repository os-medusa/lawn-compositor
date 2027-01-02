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
    ipc::{
        display_config_service::{GeometrySnapshot, tests::GeometryPeer},
        display_dbus_types::UsableGeometry,
    },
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

fn assert_geometry_wire(wire: &UsableGeometry, expected: &GeometrySnapshot) {
    assert_eq!(wire.2, expected.revision);
    let Some(ready) = expected.ready.as_ref() else {
        assert!(!wire.5);
        assert!(wire.0.is_empty() && wire.1.is_empty());
        assert_eq!((wire.3, wire.4), (0, 0));
        assert!(wire.6.is_empty());
        return;
    };
    assert!(wire.5, "even a positively settled empty list is available");
    assert_eq!(
        (&wire.0, &wire.1, wire.3, wire.4),
        (
            &ready.instance,
            &ready.seat,
            ready.topology_generation,
            ready.applied_revision
        )
    );
    assert_eq!(wire.6.len(), ready.outputs.len());
    for ((incarnation, logical), row) in wire.6.iter().zip(&ready.outputs) {
        assert_eq!(*incarnation, row.output.incarnation());
        assert!(*incarnation != 0);
        let value = &row.logical;
        assert_eq!(logical.0, value.id.value());
        assert_eq!(logical.1, value.wayland_name);
        assert_eq!(
            logical.2,
            value
                .destinations
                .iter()
                .map(|id| id.value().to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            (logical.3, logical.4, logical.5, logical.6),
            (
                value.bounds.x(),
                value.bounds.y(),
                value.bounds.width(),
                value.bounds.height()
            )
        );
        assert_eq!(
            (logical.7, logical.8, logical.9, logical.10),
            (
                value.work_area.x(),
                value.work_area.y(),
                value.work_area.width(),
                value.work_area.height()
            )
        );
        assert_eq!(
            (logical.11, logical.12, logical.13),
            (value.scale.numerator(), value.rotation.raw(), value.primary)
        );
    }
}

fn attach_publication(f: &Fixture) -> (GeometryPeer, Rc<RefCell<Vec<u64>>>, Subscription) {
    let peer = GeometryPeer::new(f.main.event_loop(), f.display.clone());
    let events = Rc::new(RefCell::new(Vec::new()));
    let received = events.clone();
    let subscription = peer.service.on_geometry_published(move |revision| {
        received.borrow_mut().push(revision);
    });
    let missing = peer.service.geometry_snapshot().unwrap();
    assert!(missing.ready.is_none());
    assert_eq!(peer.prepare_state(), (false, 0));
    let (missing_wire, invalidated, changed) = peer.read_geometry(peer.subscribe());
    assert_geometry_wire(&missing_wire, &missing);
    assert!(invalidated.is_empty() && changed.is_empty());
    assert_eq!(peer.prepare_state(), (false, 0));
    // The peer observes the actual public signal by subscribing before
    // attachment, independently of the in-process observation callback.
    let stream = peer.subscribe();
    peer.service.attach_geometry_observation(f.observation());
    let pending = peer.service.geometry_snapshot().unwrap();
    assert!(pending.ready.is_none());
    assert!(pending.revision > missing.revision);
    assert!(peer.prepare_state().0);
    f.main.event_loop().dispatch().unwrap();
    let ready = peer.service.geometry_snapshot().unwrap();
    assert!(ready.ready.is_some());
    assert!(ready.revision > pending.revision);
    assert_eq!(&*events.borrow(), &[ready.revision]);
    let (wire, invalidated, changed) = peer.read_geometry(stream);
    assert_geometry_wire(&wire, &ready);
    assert_eq!(invalidated, [ready.revision]);
    assert!(changed.is_empty());
    assert_eq!(peer.prepare_state(), (false, 1));
    (peer, events, subscription)
}

#[test]
fn retained_geometry_checks_only_resample_on_source_change() {
    let f = Fixture::new(false);
    let (peer, events, _sub) = attach_publication(&f);
    let revision = events.borrow()[0];
    let owner = f.observation().0.upgrade().unwrap();
    let samples = owner.geometry_samples.get();
    for _ in 0..100 {
        f.main.event_loop().dispatch().unwrap();
        assert!(peer.service.retains_geometry_revision(revision));
    }
    assert_eq!(owner.geometry_samples.get(), samples);
    // During a borrowed tree even a Ready revision cannot attest to an
    // idle owner. A real reservation then invalidates the old receipt.
    f.dispatcher
        .mutate(|t| {
            assert!(!peer.service.retains_geometry_revision(revision));
            f.manager
                .set_exclusive_zone(t, 42, ScreenEdge::Bottom, 20, "settled-B", false);
        })
        .unwrap();
    assert!(!peer.service.retains_geometry_revision(revision));
    f.main.event_loop().dispatch().unwrap();
    let next = *events.borrow().last().unwrap();
    assert!(next > revision);
    assert!(peer.service.retains_geometry_revision(next));
    assert!(!peer.service.retains_geometry_revision(revision));
    assert_eq!(owner.geometry_samples.get(), samples + 1);
    // Returning to exactly the old geometry never revives its revision.
    f.dispatcher
        .mutate(|t| f.manager.clear_exclusive_zone(t, 42))
        .unwrap();
    f.main.event_loop().dispatch().unwrap();
    assert!(!peer.service.retains_geometry_revision(revision));
    assert!(!peer.service.retains_geometry_revision(next));
    assert_eq!(owner.geometry_samples.get(), samples + 2);
    let final_revision = *events.borrow().last().unwrap();
    assert!(peer.service.retains_geometry_revision(final_revision));
    f.outputs.clear();
    assert!(!peer.service.retains_geometry_revision(final_revision));
}

#[test]
fn geometry_publication_is_pure_coalesced_and_retries_only_pending_source() {
    let f = Fixture::new(false);
    let (peer, events, _subscription) = attach_publication(&f);
    let initial = peer.service.geometry_snapshot().unwrap();
    let before_token = f.manager.layer_zone_install_id();

    // A nested read during unrelated tree work is not a contradictory
    // unavailable row at the old Ready revision. Reading posts nothing and
    // does not execute unrelated deferred source work.
    let deferred = Rc::new(Cell::new(false));
    let stream = peer.subscribe();
    f.dispatcher
        .mutate(|_| {
            let deferred_edit = deferred.clone();
            f.dispatcher
                .mutate_when_idle(move |_| deferred_edit.set(true));
            assert!(peer.service.geometry_snapshot().is_err());
            assert!(matches!(
                peer.geometry_reply(),
                Err(zbus::Error::MethodError(name, _, _))
                    if name.as_str() == "org.freedesktop.DBus.Error.Failed"
            ));
            assert!(!deferred.get());
            assert_eq!(peer.prepare_state(), (false, 1));
            assert_eq!(f.manager.layer_zone_install_id(), before_token);
        })
        .unwrap();
    assert!(deferred.get());
    assert_eq!(peer.service.geometry_snapshot().unwrap(), initial);
    // An unrelated busy interval need not emit a hint: a client retry on
    // its own next turn can recover exactly the same ready revision.
    let (retry, invalidated, changed) = peer.read_geometry(stream);
    assert_geometry_wire(&retry, &initial);
    assert!(invalidated.is_empty() && changed.is_empty());

    // The actual owner may renew its equal aggregate and view traversal can
    // reorder without changing logical rows. A pure metric non-geometry
    // update (refresh here) is also not an advisory geometry event.
    f.actual_reflow();
    assert_ne!(f.manager.layer_zone_install_id(), before_token);
    f.dispatcher
        .mutate(|t| {
            let mut views = Fixture::views(&f.models);
            views.reverse();
            assert!(t.set_output_views(views));
        })
        .unwrap();
    let mut unchanged = f.models[1].clone();
    unchanged.refresh_milli_hz += 1;
    assert!(f.outputs.update(&f.server, f.globals[1], unchanged));
    for _ in 0..100 {
        f.main.event_loop().dispatch().unwrap();
        assert_eq!(peer.service.geometry_snapshot().unwrap(), initial);
    }
    assert_eq!(peer.prepare_state(), (false, 1));
    assert_eq!(&*events.borrow(), &[initial.revision]);
    let (unchanged_wire, invalidated, changed) = peer.read_geometry(peer.subscribe());
    assert_geometry_wire(&unchanged_wire, &initial);
    assert!(invalidated.is_empty() && changed.is_empty());
    assert_eq!(peer.prepare_state(), (false, 1));

    // An independent equal install invalidates even though old WM changed
    // signals were silent. A nested prepare during the actual borrow must
    // not consume that source request or emit a false-ready publication.
    f.dispatcher
        .mutate(|t| {
            f.manager.set_layer_zones(t, BTreeMap::new());
            let pending = peer.service.geometry_snapshot().unwrap();
            assert!(pending.ready.is_none());
            assert!(pending.revision > initial.revision);
            assert!(peer.prepare_state().0);
            f.main.event_loop().dispatch().unwrap();
            assert!(peer.prepare_state().0);
            assert_eq!(peer.service.geometry_snapshot().unwrap(), pending);
            assert_eq!(&*events.borrow(), &[initial.revision]);
        })
        .unwrap();
    f.main.event_loop().dispatch().unwrap();
    let unavailable = peer.service.geometry_snapshot().unwrap();
    assert!(unavailable.ready.is_none());
    assert!(unavailable.revision > initial.revision);
    assert!(!peer.prepare_state().0);
    assert_eq!(&*events.borrow(), &[initial.revision, unavailable.revision]);

    // The actual owner makes a fresh equal installation. Availability, not
    // just changed rectangles or a new applied revision, must be published.
    f.actual_reflow();
    assert!(peer.service.geometry_snapshot().unwrap().ready.is_none());
    f.main.event_loop().dispatch().unwrap();
    let recovered = peer.service.geometry_snapshot().unwrap();
    assert_eq!(recovered.ready, initial.ready);
    assert!(recovered.revision > unavailable.revision);
    assert_eq!(
        &*events.borrow(),
        &[initial.revision, unavailable.revision, recovered.revision]
    );

    // Actual mapping ABA in a single source burst: an extra active global
    // appears, making the complete observation unknown, and is withdrawn.
    // Final bytes are identical; the real invalidation epoch still advances
    // and only one settled publication is emitted.
    let mut extra = f.models[1].clone();
    extra.name = "temporary-output".into();
    extra.display_id = "temporary-output".into();
    let extra = f
        .outputs
        .create(&f.server.handle(), extra, f.main.event_loop());
    let pending = peer.service.geometry_snapshot().unwrap();
    assert!(pending.ready.is_none());
    assert!(pending.revision > recovered.revision);
    assert!(f.outputs.remove(&f.server.handle(), extra).unwrap());
    assert_eq!(peer.service.geometry_snapshot().unwrap(), pending);
    assert_eq!(events.borrow().len(), 3);
    let calls = peer.prepare_state().1;
    f.main.event_loop().dispatch().unwrap();
    let restored = peer.service.geometry_snapshot().unwrap();
    assert_eq!(restored.ready, initial.ready);
    assert!(restored.revision > pending.revision);
    assert_eq!(events.borrow().len(), 4);
    assert_eq!(peer.prepare_state(), (false, calls + 1));

    // Real display publication may itself dispatch the loop while the
    // manager's publishing guard is held. No final sample until it unwinds.
    let observed = Rc::new(Cell::new(false));
    let observed_cb = observed.clone();
    let service = peer.service.clone();
    let display = f.display.clone();
    let event_loop = f.main.event_loop().clone();
    let event_count = events.clone();
    let callback = f.display.displays_changed.connect(move |_| {
        assert!(display.is_publishing());
        let pending = service.geometry_snapshot().unwrap();
        assert!(pending.ready.is_none());
        event_loop.dispatch().unwrap();
        assert_eq!(service.geometry_snapshot().unwrap(), pending);
        assert_eq!(event_count.borrow().len(), 4);
        observed_cb.set(true);
    });
    let mut applied = f.display.applied().unwrap();
    applied.revision += 1;
    assert!(f.display.install_applied(applied, None));
    assert!(observed.get());
    drop(callback);
    assert!(peer.prepare_state().0);
    f.main.event_loop().dispatch().unwrap();
    let final_state = peer.service.geometry_snapshot().unwrap();
    assert!(final_state.revision > restored.revision);
    assert_eq!(
        final_state.ready.as_ref().unwrap().outputs,
        initial.ready.unwrap().outputs
    );
    assert_eq!(events.borrow().len(), 5);
    assert!(!peer.prepare_state().0);
    let calls = peer.prepare_state().1;
    for _ in 0..100 {
        assert_eq!(peer.service.geometry_snapshot().unwrap(), final_state);
        f.main.event_loop().dispatch().unwrap();
    }
    assert_eq!(peer.prepare_state(), (false, calls));
    assert_eq!(events.borrow().len(), 5);
}

#[test]
fn geometry_publication_first_known_empty_requires_actual_applied_and_layer_install() {
    // Real existing initial-display path with zero native output models. A
    // registry already registered before initial publication and a registry
    // registered afterwards must prove the same *empty* actual aggregate.
    for late_registry in [false, true] {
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
        dispatcher
            .mutate(|t| manager.set_display_manager(t, Some(&display)))
            .unwrap();
        let peer = GeometryPeer::new(main.event_loop(), display.clone());
        let events = Rc::new(RefCell::new(Vec::new()));
        let received = events.clone();
        let _subscription = peer.service.on_geometry_published(move |revision| {
            received.borrow_mut().push(revision);
        });
        if !late_registry {
            create_layer_shell_global(&server, &manager).unwrap();
            peer.service.attach_geometry_observation(
                server
                    .with_state(|s| s.layer_geometry_observation())
                    .unwrap()
                    .unwrap(),
            );
            main.event_loop().dispatch().unwrap();
            assert!(peer.service.geometry_snapshot().unwrap().ready.is_none());
            assert!(manager.layer_zone_install_id().is_none());
        }
        assert!(!dispatcher.read(SurfaceHierarchy::have_output_views));
        let initial_geometry_stream = peer.subscribe();
        let mut models: [Output; 0] = [];
        dispatcher
            .mutate(|t| {
                assert!(initialize_virtual(
                    &display,
                    &mut models,
                    "actual-empty-view",
                    &[],
                    t,
                    &input,
                ));
                assert!(t.have_output_views());
                assert!(t.output_views().is_empty());
            })
            .unwrap();
        assert!(display.applied().unwrap().logical_displays.is_empty());
        assert_eq!(
            server
                .with_state(|s| s.outputs.active_output_count())
                .unwrap(),
            0
        );
        if late_registry {
            create_layer_shell_global(&server, &manager).unwrap();
            peer.service.attach_geometry_observation(
                server
                    .with_state(|s| s.layer_geometry_observation())
                    .unwrap()
                    .unwrap(),
            );
        }
        main.event_loop().dispatch().unwrap();
        let empty = peer.service.geometry_snapshot().unwrap();
        assert!(
            empty
                .ready
                .as_ref()
                .is_some_and(|value| value.outputs.is_empty()),
            "first known empty views must permit actual owner settlement (late registry={late_registry})"
        );
        assert!(manager.layer_zone_install_id().is_some());
        let (empty_wire, geometry_hints, state_changes) =
            peer.read_geometry(initial_geometry_stream);
        assert_geometry_wire(&empty_wire, &empty);
        assert!(empty_wire.5 && empty_wire.6.is_empty());
        assert_eq!(geometry_hints, [empty.revision]);
        assert_eq!(state_changes.len(), 2);
        assert_eq!(events.borrow().last().copied(), Some(empty.revision));
        assert!(!peer.prepare_state().0);
        let calls = peer.prepare_state().1;
        dispatcher
            .mutate(|t| assert!(!t.set_output_views(Vec::new())))
            .unwrap();
        main.event_loop().dispatch().unwrap();
        assert_eq!(peer.service.geometry_snapshot().unwrap(), empty);
        assert_eq!(peer.prepare_state(), (false, calls));
    }

    // Native zero-head discovery can intentionally have no applied
    // configuration. Known empty views/globals are not an applied receipt.
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(dispatcher.clone(), main.event_loop().clone(), None);
    let display = Rc::new(DisplayManager::default());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    dispatcher
        .mutate(|t| manager.set_display_manager(t, Some(&display)))
        .unwrap();
    create_layer_shell_global(&server, &manager).unwrap();
    let peer = GeometryPeer::new(main.event_loop(), display.clone());
    let hardware_only_stream = peer.subscribe();
    peer.service.attach_geometry_observation(
        server
            .with_state(|s| s.layer_geometry_observation())
            .unwrap()
            .unwrap(),
    );
    assert!(display.install_hardware(
        crate::display::display_types::HardwareSnapshot {
            compositor_instance_id: "no-applied-zero-head".into(),
            seat_id: "seat0".into(),
            topology_generation: 1,
            displays: Vec::new(),
        },
        None,
    ));
    let legacy_calls = Rc::new(Cell::new(0));
    let proof_calls = Rc::new(Cell::new(0));
    let repaint_calls = Rc::new(Cell::new(0));
    let visibility_calls = Rc::new(Cell::new(0));
    let own = legacy_calls.clone();
    let legacy: Rc<OutputViewsObserver> = Rc::new(move |_| own.set(own.get() + 1));
    let own = proof_calls.clone();
    let proof: Rc<OutputViewsObserver> = Rc::new(move |_| own.set(own.get() + 1));
    let own = repaint_calls.clone();
    let repaint =
        dispatcher.read(|tree| tree.repaint_needed.connect(move |_| own.set(own.get() + 1)));
    let own = visibility_calls.clone();
    let visibility = dispatcher.read(|tree| {
        tree.output_visibility_changed
            .connect(move |_| own.set(own.get() + 1))
    });
    dispatcher
        .mutate(|t| {
            t.observe_output_views(&legacy);
            t.observe_output_view_knowledge(&proof);
            let scale = t.output_scale();
            assert!(!t.set_output_views(Vec::new()));
            assert!(t.have_output_views());
            assert!(!t.set_output_views(Vec::new()));
            assert_eq!(t.output_scale(), scale);
        })
        .unwrap();
    assert_eq!(
        legacy_calls.get(),
        0,
        "legacy preview/geometry observer is unchanged"
    );
    assert_eq!(proof_calls.get(), 1, "only first knowledge was announced");
    assert_eq!(repaint_calls.get(), 0);
    assert_eq!(visibility_calls.get(), 0);
    drop((repaint, visibility));
    main.event_loop().dispatch().unwrap();
    assert!(display.applied().is_none());
    let unknown = peer.service.geometry_snapshot().unwrap();
    assert!(unknown.ready.is_none());
    let (unknown_wire, geometry_hints, state_changes) = peer.read_geometry(hardware_only_stream);
    assert_geometry_wire(&unknown_wire, &unknown);
    assert_eq!(geometry_hints, [unknown.revision]);
    assert_eq!(state_changes.len(), 1);
    assert!(manager.layer_zone_install_id().is_none());
    assert!(!peer.prepare_state().0);
}

#[test]
fn geometry_publication_restores_retained_receipt_after_view_only_mismatch() {
    let f = Fixture::new(false);
    let (peer, events, _subscription) = attach_publication(&f);
    let initial = peer.service.geometry_snapshot().unwrap();
    let install = f.manager.layer_zone_install_id();
    let actual_views = Fixture::views(&f.models);
    let mut mismatched = actual_views.clone();
    // Neither the actual wl_output registry nor the applied state changed.
    // The hierarchy view alone temporarily loses its exact name proof.
    mismatched[1].wayland_name = "wrong-view-name".into();
    let mismatch_stream = peer.subscribe();
    f.dispatcher
        .mutate(|t| assert!(t.set_output_views(mismatched)))
        .unwrap();
    assert!(peer.service.geometry_snapshot().unwrap().ready.is_none());
    f.main.event_loop().dispatch().unwrap();
    let unavailable = peer.service.geometry_snapshot().unwrap();
    assert!(unavailable.ready.is_none());
    assert!(unavailable.revision > initial.revision);
    assert_eq!(f.manager.layer_zone_install_id(), install);
    let (unavailable_wire, geometry_hints, state_changes) = peer.read_geometry(mismatch_stream);
    assert_geometry_wire(&unavailable_wire, &unavailable);
    assert_eq!(geometry_hints, [unavailable.revision]);
    assert!(state_changes.is_empty());
    assert!(!peer.prepare_state().0);
    let restore_stream = peer.subscribe();

    // This is not a new output or changed reservation. The live coherent
    // view proves the still-retained actual layer installation again.
    f.dispatcher
        .mutate(|t| assert!(t.set_output_views(actual_views.clone())))
        .unwrap();
    assert_eq!(f.observation().current(), initial.ready);
    assert_eq!(f.manager.layer_zone_install_id(), install);
    let pending = peer.service.geometry_snapshot().unwrap();
    assert!(pending.ready.is_none());
    assert!(pending.revision > unavailable.revision);
    assert!(peer.prepare_state().0);
    f.main.event_loop().dispatch().unwrap();
    let restored = peer.service.geometry_snapshot().unwrap();
    assert_eq!(restored.ready, initial.ready);
    assert!(restored.revision > pending.revision);
    assert_eq!(f.manager.layer_zone_install_id(), install);
    let (restored_wire, geometry_hints, state_changes) = peer.read_geometry(restore_stream);
    assert_geometry_wire(&restored_wire, &restored);
    assert_eq!(geometry_hints, [restored.revision]);
    assert!(state_changes.is_empty());
    assert_eq!(
        &*events.borrow(),
        &[initial.revision, unavailable.revision, restored.revision]
    );
    let calls = peer.prepare_state().1;
    f.dispatcher
        .mutate(|t| {
            let mut reordered = actual_views;
            reordered.reverse();
            assert!(t.set_output_views(reordered));
        })
        .unwrap();
    f.main.event_loop().dispatch().unwrap();
    assert_eq!(peer.service.geometry_snapshot().unwrap(), restored);
    assert_eq!(peer.prepare_state(), (false, calls));
    assert_eq!(events.borrow().len(), 3);
}

#[test]
fn geometry_publication_legacy_base_and_equal_name_incarnation_are_current() {
    let f = Fixture::new(false);
    let (peer, events, _subscription) = attach_publication(&f);
    let initial = peer.service.geometry_snapshot().unwrap();
    f.dispatcher
        .mutate(|t| {
            f.manager
                .set_exclusive_zone(t, 42, ScreenEdge::Bottom, 20, "settled-B", false);
        })
        .unwrap();
    assert!(peer.service.geometry_snapshot().unwrap().ready.is_none());
    f.main.event_loop().dispatch().unwrap();
    let legacy = peer.service.geometry_snapshot().unwrap();
    assert!(legacy.revision > initial.revision);
    let rows = &legacy.ready.as_ref().unwrap().outputs;
    assert_eq!(rows[0], initial.ready.as_ref().unwrap().outputs[0]);
    assert_eq!(rows[1].logical.work_area, Rect::new(1000, 0, 600, 780));
    assert_eq!(events.borrow().len(), 2);
    f.dispatcher
        .mutate(|t| {
            f.manager
                .set_exclusive_zone(t, 42, ScreenEdge::Bottom, 20, "settled-B", false);
        })
        .unwrap();
    f.main.event_loop().dispatch().unwrap();
    assert_eq!(peer.service.geometry_snapshot().unwrap(), legacy);
    assert_eq!(events.borrow().len(), 2);
    f.dispatcher
        .mutate(|t| f.manager.clear_exclusive_zone(t, 42))
        .unwrap();
    f.main.event_loop().dispatch().unwrap();
    let restored = peer.service.geometry_snapshot().unwrap();
    assert_eq!(restored.ready, initial.ready);
    assert!(restored.revision > legacy.revision);

    // Same names, logical IDs and rectangles alone cannot certify another
    // output resource. Replace only the real global, without forging a new
    // applied revision. The service must withdraw until actual layer-owner
    // reflow has installed the new source basis.
    assert!(f.outputs.remove(&f.server.handle(), f.globals[1]).unwrap());
    let replacement =
        f.outputs
            .create(&f.server.handle(), f.models[1].clone(), f.main.event_loop());
    assert_ne!(replacement, f.globals[1]);
    assert!(peer.service.geometry_snapshot().unwrap().ready.is_none());
    f.main.event_loop().dispatch().unwrap();
    let unknown = peer.service.geometry_snapshot().unwrap();
    assert!(unknown.ready.is_none());
    assert!(unknown.revision > restored.revision);
    assert!(!peer.prepare_state().0);
    // Explicit real owner reflow in this artificial registry-only case,
    // not a claim that native topology with unchanged views triggers one.
    let successor_stream = peer.subscribe();
    f.actual_reflow();
    f.main.event_loop().dispatch().unwrap();
    let successor = peer.service.geometry_snapshot().unwrap();
    assert!(successor.revision > unknown.revision);
    let (successor_wire, geometry_hints, state_changes) = peer.read_geometry(successor_stream);
    assert_geometry_wire(&successor_wire, &successor);
    assert_eq!(geometry_hints, [successor.revision]);
    assert!(state_changes.is_empty());
    assert_eq!(successor_wire.6[1].0, replacement.incarnation());
    assert_ne!(successor_wire.6[1].0, f.globals[1].incarnation());
    let successor = successor.ready.unwrap();
    let original = initial.ready.unwrap();
    assert_eq!(successor.applied_revision, original.applied_revision);
    assert_eq!(successor.outputs[0], original.outputs[0]);
    assert_eq!(successor.outputs[1].logical, original.outputs[1].logical);
    assert_eq!(successor.outputs[1].output, replacement);
}

#[test]
fn geometry_publication_uses_exact_display_and_weak_layer_owner() {
    let f = Fixture::new(true);
    let (peer, events, _subscription) = attach_publication(&f);
    let initial = peer.service.geometry_snapshot().unwrap();
    let other_display = Rc::new(DisplayManager::default());
    let unrelated = GeometryPeer::new(f.main.event_loop(), other_display.clone());
    unrelated
        .service
        .attach_geometry_observation(f.observation());
    f.main.event_loop().dispatch().unwrap();
    assert!(
        unrelated
            .service
            .geometry_snapshot()
            .unwrap()
            .ready
            .is_none()
    );
    assert!(!unrelated.prepare_state().0);

    f.dispatcher
        .mutate(|t| {
            f.manager.set_display_manager(t, Some(&other_display));
        })
        .unwrap();
    assert!(peer.service.geometry_snapshot().unwrap().ready.is_none());
    f.main.event_loop().dispatch().unwrap();
    let lost = peer.service.geometry_snapshot().unwrap();
    assert!(lost.ready.is_none());
    assert!(lost.revision > initial.revision);
    assert!(!peer.prepare_state().0);
    f.dispatcher
        .mutate(|t| {
            f.manager.set_display_manager(t, Some(&f.display));
        })
        .unwrap();
    f.actual_reflow();
    f.main.event_loop().dispatch().unwrap();
    assert_eq!(
        peer.service.geometry_snapshot().unwrap().ready,
        initial.ready
    );

    // Drop the actual source owner (not a fake null snapshot), keeping the
    // existing DisplayConfig service and loop alive for observation.
    let ev = f.main.event_loop().clone();
    let old = peer.service.geometry_snapshot().unwrap().revision;
    let withdrawal_stream = peer.subscribe();
    drop(f);
    assert!(peer.service.geometry_snapshot().unwrap().ready.is_none());
    ev.dispatch().unwrap();
    let withdrawn = peer.service.geometry_snapshot().unwrap();
    assert!(withdrawn.ready.is_none());
    assert!(withdrawn.revision > old);
    assert_eq!(events.borrow().last().copied(), Some(withdrawn.revision));
    let (withdrawn_wire, geometry_hints, state_changes) = peer.read_geometry(withdrawal_stream);
    assert_geometry_wire(&withdrawn_wire, &withdrawn);
    assert_eq!(geometry_hints, [withdrawn.revision]);
    assert!(state_changes.is_empty());
    assert!(!peer.prepare_state().0);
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
    let (peer, geometry_events, _subscription) = attach_publication(&f);
    let original_publication = peer.service.geometry_snapshot().unwrap();
    let initial = observation
        .current()
        .expect("settled empty registry before first layer maps");
    let install = f.manager.layer_zone_install_id();
    let mut old_id = DisplayId::new(&f.models[1].display_id);
    let hdr_stream = peer.subscribe();
    let hdr_geometry_stream = peer.subscribe();
    f.display.record_hdr_preference(&old_id, true);
    let after_hdr = observation
        .current()
        .expect("HDR-only revision does not retire geometry");
    assert_eq!(after_hdr.applied_revision, initial.applied_revision + 1);
    assert_eq!(after_hdr.outputs, initial.outputs);
    assert_eq!(f.manager.layer_zone_install_id(), install);
    let (_, state_changes) = peer.read_state(hdr_stream);
    assert_eq!(state_changes.len(), 1);
    let hdr_publication = peer.service.geometry_snapshot().unwrap();
    assert_eq!(hdr_publication.revision, original_publication.revision);
    assert_eq!(hdr_publication.ready, Some(after_hdr.clone()));
    let (hdr_wire, geometry_hints, wire_state_changes) = peer.read_geometry(hdr_geometry_stream);
    assert_geometry_wire(&hdr_wire, &hdr_publication);
    assert!(geometry_hints.is_empty());
    assert_eq!(wire_state_changes, state_changes);
    assert_eq!(&*geometry_events.borrow(), &[original_publication.revision]);
    assert_eq!(peer.prepare_state(), (false, 1));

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
    assert!(peer.service.geometry_snapshot().unwrap().ready.is_none());
    f.main.event_loop().dispatch().unwrap();
    let rebound_publication = peer.service.geometry_snapshot().unwrap();
    assert!(rebound_publication.revision > hdr_publication.revision);
    assert_eq!(rebound_publication.ready, Some(rebound));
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
    f.main.event_loop().dispatch().unwrap();
    let rotation_publication = peer.service.geometry_snapshot().unwrap();
    assert!(rotation_publication.revision > rebound_publication.revision);
    assert_eq!(rotation_publication.ready, Some(rotated));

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
    let replacement_stream = peer.subscribe();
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
    assert!(peer.service.geometry_snapshot().unwrap().ready.is_none());
    f.main.event_loop().dispatch().unwrap();
    let replacement = peer.service.geometry_snapshot().unwrap();
    assert!(replacement.revision > rotation_publication.revision);
    assert_eq!(replacement.ready, Some(settled));
    let (replacement_wire, invalidated, state_changes) = peer.read_geometry(replacement_stream);
    assert_geometry_wire(&replacement_wire, &replacement);
    assert_eq!(replacement_wire.6[1].0, current_global.incarnation());
    assert_ne!(replacement_wire.6[1].0, old_global.incarnation());
    assert_eq!(invalidated, [replacement.revision]);
    assert_eq!(state_changes.len(), 2);
    assert_eq!(
        geometry_events.borrow().last().copied(),
        Some(replacement.revision)
    );
    assert!(!peer.prepare_state().0);
}

#[test]
fn deferred_view_publication_settles_and_mirror_has_one_current_output() {
    let mut f = Fixture::new(false);
    let observation = f.observation();
    let (peer, _events, _subscription) = attach_publication(&f);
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
    f.main.event_loop().dispatch().unwrap();
    let independent = peer.service.geometry_snapshot().unwrap();
    assert_eq!(independent.ready, Some(current));
    let mirror_stream = peer.subscribe();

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
    f.main.event_loop().dispatch().unwrap();
    let mirrored = peer.service.geometry_snapshot().unwrap();
    assert!(mirrored.revision > independent.revision);
    assert_eq!(mirrored.ready, Some(current));
    let (mirror_wire, geometry_hints, state_changes) = peer.read_geometry(mirror_stream);
    assert_geometry_wire(&mirror_wire, &mirrored);
    assert_eq!(mirror_wire.6.len(), 1);
    assert_eq!(mirror_wire.6[0].1.2.len(), 2);
    assert_eq!(mirror_wire.6[0].0, f.globals[0].incarnation());
    assert_eq!(geometry_hints, [mirrored.revision]);
    assert_eq!(state_changes.len(), 1);
}

#[test]
fn extra_active_globals_and_retained_recovery_globals_are_unknown() {
    let f = Fixture::new(false);
    let observation = f.observation();
    let (peer, events, _subscription) = attach_publication(&f);
    let initial = observation.current().unwrap();
    let original_epoch = peer.service.geometry_snapshot().unwrap().revision;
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
    f.main.event_loop().dispatch().unwrap();
    let extra_unknown = peer.service.geometry_snapshot().unwrap();
    assert!(extra_unknown.ready.is_none());
    assert!(extra_unknown.revision > original_epoch);
    assert!(!peer.prepare_state().0);
    assert!(f.outputs.remove(&f.server.handle(), extra).unwrap());
    assert_eq!(observation.current(), Some(initial.clone()));
    f.main.event_loop().dispatch().unwrap();
    let recovered = peer.service.geometry_snapshot().unwrap();
    assert_eq!(recovered.ready, Some(initial));
    assert!(recovered.revision > extra_unknown.revision);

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
    f.main.event_loop().dispatch().unwrap();
    let recovery_unknown = peer.service.geometry_snapshot().unwrap();
    assert!(recovery_unknown.ready.is_none());
    assert!(recovery_unknown.revision > recovered.revision);
    let (unknown_wire, invalidated, _) = peer.read_geometry(peer.subscribe());
    assert_geometry_wire(&unknown_wire, &recovery_unknown);
    assert!(invalidated.is_empty());
    assert!(!peer.prepare_state().0);
    let empty_stream = peer.subscribe();
    for global in f.globals {
        assert!(f.outputs.remove(&f.server.handle(), global).unwrap());
    }
    let empty = observation
        .current()
        .expect("actual zero active globals and settled empty aggregate");
    assert!(empty.outputs.is_empty());
    f.main.event_loop().dispatch().unwrap();
    let settled_empty = peer.service.geometry_snapshot().unwrap();
    assert_eq!(settled_empty.ready, Some(empty));
    assert!(settled_empty.revision > recovery_unknown.revision);
    let (empty_wire, invalidated, state_changes) = peer.read_geometry(empty_stream);
    assert_geometry_wire(&empty_wire, &settled_empty);
    assert!(empty_wire.5 && empty_wire.6.is_empty());
    assert_eq!(invalidated, [settled_empty.revision]);
    assert!(state_changes.is_empty());
    assert_eq!(
        events.borrow().last().copied(),
        Some(settled_empty.revision)
    );
    assert!(!peer.prepare_state().0);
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
    let (peer, publish_events, _subscription) = attach_publication(&f);
    let initial = observation.current().unwrap();
    let initial_publication = peer.service.geometry_snapshot().unwrap();
    let (old_state, old_events) = peer.read_state(peer.subscribe());
    assert!(old_events.is_empty());
    let configure_stream = peer.subscribe();
    let configure_geometry_stream = peer.subscribe();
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
    assert_eq!(
        peer.service.geometry_snapshot().unwrap(),
        initial_publication
    );
    let (configured_state, configured_events) = peer.read_state(configure_stream);
    assert_eq!(configured_state, old_state);
    assert!(configured_events.is_empty());
    let (configured_wire, configured_hints, configured_changes) =
        peer.read_geometry(configure_geometry_stream);
    assert_geometry_wire(&configured_wire, &initial_publication);
    assert!(configured_hints.is_empty() && configured_changes.is_empty());
    assert_eq!(&*publish_events.borrow(), &[initial_publication.revision]);
    let map_stream = peer.subscribe();
    let mapped_geometry_stream = peer.subscribe();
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
    let pending_map = peer.service.geometry_snapshot().unwrap();
    assert!(pending_map.ready.is_none());
    assert!(pending_map.revision > initial_publication.revision);
    // Hold an unrelated source-tree borrow while dispatching the real peer
    // method. The pending revision is explicitly unavailable, never the old
    // settled rows. No new geometry publication from this getter.
    let pending_stream = peer.subscribe();
    f.dispatcher
        .mutate(|_| {
            let (pending_wire, hints, changed) = peer.read_geometry(pending_stream);
            assert_geometry_wire(&pending_wire, &pending_map);
            assert!(hints.is_empty() && changed.is_empty());
            assert_eq!(&*publish_events.borrow(), &[initial_publication.revision]);
            assert!(peer.prepare_state().0);
        })
        .unwrap();
    f.main.event_loop().dispatch().unwrap();
    let (mapped_state, mapped_events) = peer.read_state(map_stream);
    assert_eq!(mapped_state, old_state);
    assert!(mapped_events.is_empty());
    let mapped = peer.service.geometry_snapshot().unwrap();
    assert!(mapped.revision > pending_map.revision);
    assert_eq!(mapped.ready, Some(reserved));
    let (mapped_wire, hints, changes) = peer.read_geometry(mapped_geometry_stream);
    assert_geometry_wire(&mapped_wire, &mapped);
    assert_eq!(hints, [mapped.revision]);
    assert!(changes.is_empty());
    assert_eq!(
        (
            mapped_wire.6[1].1.7,
            mapped_wire.6[1].1.8,
            mapped_wire.6[1].1.9,
            mapped_wire.6[1].1.10
        ),
        (1000, 0, 600, 760)
    );
    assert_eq!(mapped_wire.6[1].1.11, 180);
    assert_eq!(
        &*publish_events.borrow(),
        &[initial_publication.revision, mapped.revision]
    );
    let unmap_stream = peer.subscribe();
    let unmapped_geometry_stream = peer.subscribe();
    go.send(()).unwrap();
    assert_eq!(receive(), 3);
    assert_eq!(observation.current(), Some(initial.clone()));
    let pending_unmap = peer.service.geometry_snapshot().unwrap();
    assert!(pending_unmap.ready.is_none());
    assert!(pending_unmap.revision > mapped.revision);
    f.main.event_loop().dispatch().unwrap();
    let (unmapped_state, unmapped_events) = peer.read_state(unmap_stream);
    assert_eq!(unmapped_state, old_state);
    assert!(unmapped_events.is_empty());
    let unmapped = peer.service.geometry_snapshot().unwrap();
    assert!(unmapped.revision > pending_unmap.revision);
    assert_eq!(unmapped.ready, Some(initial));
    let (unmapped_wire, hints, changes) = peer.read_geometry(unmapped_geometry_stream);
    assert_geometry_wire(&unmapped_wire, &unmapped);
    assert_eq!(hints, [unmapped.revision]);
    assert!(changes.is_empty());
    assert_eq!(unmapped_wire.6[1].0, mapped_wire.6[1].0);
    assert_eq!(
        &*publish_events.borrow(),
        &[
            initial_publication.revision,
            mapped.revision,
            unmapped.revision
        ]
    );
    assert!(!peer.prepare_state().0);
    go.send(()).unwrap();
    worker.join().unwrap();
}

#[test]
fn data_role_keeps_exact_identity_and_retires_once_without_root_authority() {
    use super::unified_shell_role::protocol::{
        lawn_dock_role_v1::LawnDockRoleV1, lawn_panel_role_v1::LawnPanelRoleV1,
    };
    use std::os::unix::net::UnixStream;

    // Real distinct Wayland server resources, but no protocol peer traffic
    // or admitted root. A resource identity by itself supplies no authority.
    let f = Fixture::new(false);
    let (server_socket, _client_socket) = UnixStream::pair().unwrap();
    let client = f.server.insert_client(server_socket).unwrap();
    let panel = client
        .create_resource::<LawnPanelRoleV1, (), ProtocolState>(&f.server.handle(), 1, ())
        .unwrap();
    let dock = client
        .create_resource::<LawnDockRoleV1, (), ProtocolState>(&f.server.handle(), 1, ())
        .unwrap();
    let role = ShellDataRole {
        root: Weak::new(),
        wire: RoleWire::Panel(panel.downgrade()),
        retired: Cell::new(false),
        role_retired: Signal::default(),
    };
    assert!(role.matches(&panel.id(), DataScope::PanelObservations));
    assert!(!role.matches(&dock.id(), DataScope::PanelObservations));
    assert!(!role.matches(&panel.id(), DataScope::DockInventory));
    assert!(
        role.current_root(&client, DataScope::PanelObservations)
            .is_none()
    );

    let events = Rc::new(Cell::new(0));
    let counted = events.clone();
    let _subscription = role.on_role_retired(move |()| counted.set(counted.get() + 1));
    role.retire();
    role.retire();
    assert_eq!(events.get(), 1);
    assert!(!role.matches(&panel.id(), DataScope::PanelObservations));
    assert!(role.panel_appearance_geometry().is_none());
}
