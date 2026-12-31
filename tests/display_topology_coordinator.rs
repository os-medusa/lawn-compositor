use lawn_compositor::{
    core::main_loop::MainLoop,
    display::{
        callback_native_display_delegate::CallbackNativeDisplayDelegate,
        display_configuration_controller::DisplayConfigurationController,
        display_manager::DisplayManager,
        display_preferences::DisplayPreferences,
        display_topology_coordinator::DisplayTopologyCoordinator,
        display_types::*,
        native_display_delegate::{ConfigureMode, NativeDisplayDelegate, PowerState},
    },
};
use lawn_toolkit::base::{
    geometry::{Rect, Size},
    uuid::Uuid,
};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::PathBuf,
    rc::{Rc, Weak},
    thread,
    time::{Duration, Instant},
};
fn id(s: &str) -> DisplayId {
    DisplayId::new(s)
}
fn physical(name: &str) -> DisplaySnapshot {
    let mode = DisplayMode {
        pixel_size: Size::new(1920, 1080),
        refresh_millihz: 60000,
        pixel_clock_khz: 148500,
        horizontal_total: 2020,
        vertical_total: 1130,
        name: "mode".into(),
        preferred: true,
        flags: 0,
    };
    DisplaySnapshot {
        session_id: id(name),
        persistent_key: format!("edid-{name}"),
        port_key: format!("port-{name}"),
        connector_name: name.into(),
        device_path: "/dev/dri/card0".into(),
        physical_size_mm: Size::new(600, 340),
        connection_type: DisplayConnectionType::External,
        capabilities: DisplayCapability::Scale
            | DisplayCapability::Rotation
            | DisplayCapability::SoftwareMirror
            | DisplayCapability::Power,
        modes: vec![mode.clone()],
        current_mode: Some(mode.clone()),
        native_mode: Some(mode),
        ..Default::default()
    }
}
fn logical(name: &str, x: i32, primary: bool) -> LogicalDisplay {
    let bounds = Rect::new(x, 0, 1920, 1080);
    LogicalDisplay {
        id: id(name),
        destinations: vec![id(name)],
        wayland_name: name.into(),
        bounds,
        work_area: bounds,
        primary,
        ..Default::default()
    }
}
struct Fixture {
    main: MainLoop,
    dir: PathBuf,
    hardware: HardwareSnapshot,
    manager: Rc<DisplayManager>,
    native: Rc<CallbackNativeDisplayDelegate>,
    configured: Rc<RefCell<Vec<(u64, ConfigureMode)>>>,
    degrade: Rc<Cell<bool>>,
    controller: Rc<DisplayConfigurationController>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let dir = std::env::temp_dir().join(format!("lawn-display-topology-{}", Uuid::generate()));
        fs::create_dir_all(&dir).unwrap();
        let hardware = HardwareSnapshot {
            compositor_instance_id: "instance".into(),
            seat_id: "seat0".into(),
            topology_generation: 1,
            displays: vec![physical("a"), physical("b")],
        };
        let manager = Rc::new(DisplayManager::default());
        assert!(manager.install_hardware(hardware.clone(), None));
        assert!(manager.install_applied(
            AppliedConfiguration {
                compositor_instance_id: "instance".into(),
                topology_generation: 1,
                revision: 1,
                physical_displays: hardware.displays.clone(),
                logical_displays: vec![logical("a", 0, true), logical("b", 1920, false)],
                placements: vec![DisplayPlacement {
                    display: id("b"),
                    parent: id("a"),
                    edge: LayoutEdge::Right,
                    offset: 0
                }],
            },
            None
        ));
        let configured = Rc::new(RefCell::new(Vec::new()));
        let calls = configured.clone();
        let degrade = Rc::new(Cell::new(false));
        let do_degrade = degrade.clone();
        let snapshot = hardware.clone();
        let native = CallbackNativeDisplayDelegate::new(
            main.event_loop(),
            hardware.clone(),
            None,
            Some(Rc::new(move |request, mode, _| {
                calls
                    .borrow_mut()
                    .push((request.base.topology_generation, mode));
                if do_degrade.get()
                    && mode == ConfigureMode::TestOnly
                    && request.allow_mode_fallback
                {
                    let mut h = snapshot.clone();
                    h.topology_generation = request.base.topology_generation;
                    return lawn_compositor::display::native_fallback_configuration::configure_with_fallback(
                        &h, request.base.applied_revision, request, mode,
                        |candidate, _| {
                            if candidate.displays.iter().filter(|d|d.enabled).count() > 1 {
                                ConfigurationResult {error: DisplayError {code:DisplayErrorCode::TestFailed, message:"fixture failed two enabled outputs".into(), ..Default::default()}, ..Default::default()}
                            } else { ConfigurationResult { succeeded:true,..Default::default() } }
                        },
                        || true, || false,
                    );
                }
                ConfigurationResult {
                    succeeded: true,
                    ..Default::default()
                }
            })),
            Some(Rc::new(|_, _| ConfigurationResult {
                succeeded: true,
                ..Default::default()
            })),
        );
        let controller = DisplayConfigurationController::new(
            main.event_loop(),
            manager.clone(),
            native.clone(),
            DisplayPreferences::new(dir.join("display.json")),
        );
        Self {
            main,
            dir,
            hardware,
            manager,
            native,
            configured,
            degrade,
            controller,
        }
    }
    fn path(&self) -> PathBuf {
        self.dir.join("display.json")
    }
    fn coordinator(
        &self,
        probe: Rc<dyn Fn() -> Option<HardwareSnapshot>>,
    ) -> Rc<DisplayTopologyCoordinator> {
        DisplayTopologyCoordinator::new(
            self.main.event_loop(),
            self.manager.clone(),
            self.native.clone(),
            self.controller.clone(),
            probe,
            DisplayPreferences::new(self.path()),
        )
    }
    fn wait(&self, condition: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(3);
        while !condition() {
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(2));
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}
fn record(
    coordinator: &DisplayTopologyCoordinator,
) -> (
    Rc<RefCell<Vec<bool>>>,
    lawn_toolkit::base::signal::Subscription,
) {
    let results = Rc::new(RefCell::new(vec![]));
    let sub = coordinator.reconciled.connect({
        let results = results.clone();
        move |ok| results.borrow_mut().push(ok)
    });
    (results, sub)
}
#[test]
fn source_topology_waits_for_active_operation_and_retries_failed_probe() {
    let f = Fixture::new();
    let calls = Rc::new(Cell::new(0));
    let coordinator = f.coordinator(Rc::new({
        let manager = f.manager.clone();
        let controller = f.controller.clone();
        let calls = calls.clone();
        let hardware = f.hardware.clone();
        move || {
            assert!(!controller.busy());
            assert!(manager.applied().is_some());
            calls.set(calls.get() + 1);
            if calls.get() == 1 {
                return None;
            }
            let mut hardware = hardware.clone();
            hardware.topology_generation = manager.hardware().unwrap().topology_generation + 1;
            Some(hardware)
        }
    }));
    let (results, _sub) = record(&coordinator);
    let operations = Rc::new(RefCell::new(vec![]));
    let _operations = f.controller.operation_finished.connect({
        let operations = operations.clone();
        move |(_, result)| operations.borrow_mut().push(result)
    });
    let request = f.controller.current_request().unwrap();
    f.controller.apply(&request, "internal", 0);
    coordinator.invalidate();
    f.wait(|| !results.borrow().is_empty());
    assert_eq!(*results.borrow(), vec![true]);
    assert_eq!(calls.get(), 2);
    assert!(!operations.borrow()[0].succeeded);
    assert!(!f.controller.busy());
    assert_eq!(f.manager.hardware().unwrap().topology_generation, 2);
}
#[test]
fn source_start_gives_unsaved_displays_recommended_scale() {
    let f = Fixture::new();
    let mut hardware = f.hardware.clone();
    for physical in &mut hardware.displays {
        physical.connection_type = DisplayConnectionType::Internal;
        physical.physical_size_mm = Size::new(294, 165);
    }
    let coordinator = f.coordinator(Rc::new({
        let manager = f.manager.clone();
        move || {
            let mut next = hardware.clone();
            next.topology_generation = manager.hardware().unwrap().topology_generation + 1;
            Some(next)
        }
    }));
    let (results, _sub) = record(&coordinator);
    coordinator.start();
    f.wait(|| !results.borrow().is_empty());
    assert_eq!(*results.borrow(), vec![true]);
    assert_eq!(f.manager.applied().unwrap().logical_displays.len(), 2);
    assert!(
        f.manager
            .applied()
            .unwrap()
            .logical_displays
            .iter()
            .all(|logical| logical.scale.value() == 1.25)
    );
    assert!(!f.path().exists());
}
#[test]
fn source_hotplug_restores_saved_mirror_after_primary_removal_and_zero_outputs() {
    let f = Fixture::new();
    let mut request = f.controller.current_request().unwrap();
    request.primary = id("b");
    request.placements.clear();
    request.mirror_groups = vec![vec![id("b"), id("a")]];
    f.controller.apply(&request, "internal", 0);
    f.wait(|| !f.controller.busy());
    assert!(f.path().exists());
    let bytes = fs::read(f.path()).unwrap();
    let source = Rc::new(RefCell::new(f.hardware.displays.clone()));
    let coordinator = f.coordinator(Rc::new({
        let manager = f.manager.clone();
        let source = source.clone();
        let hardware = f.hardware.clone();
        move || {
            Some(HardwareSnapshot {
                topology_generation: manager.hardware().unwrap().topology_generation + 1,
                displays: source.borrow().clone(),
                ..hardware.clone()
            })
        }
    }));
    let (results, _sub) = record(&coordinator);
    let change = || {
        let before = results.borrow().len();
        coordinator.invalidate();
        f.wait(|| results.borrow().len() > before);
        assert_eq!(results.borrow().last(), Some(&true));
    };
    source.borrow_mut().pop();
    change();
    assert_eq!(f.manager.applied().unwrap().logical_displays.len(), 1);
    assert_eq!(f.manager.primary_display().unwrap().id, id("a"));
    source.borrow_mut().clear();
    change();
    assert!(f.manager.applied().unwrap().logical_displays.is_empty());
    let mut restored = f.hardware.displays.clone();
    restored.reverse();
    source.replace(restored);
    change();
    let primary = f.manager.primary_display().unwrap();
    assert_eq!(primary.id, id("b"));
    assert_eq!(primary.destinations, vec![id("b"), id("a")]);
    assert_eq!(fs::read(f.path()).unwrap(), bytes);
}
#[test]
fn source_hotplug_insertion_reorder_preserves_ids_and_rejects_concurrent_power() {
    let f = Fixture::new();
    let rejected = Rc::new(Cell::new(false));
    let coordinator = f.coordinator(Rc::new({
        let main_loop = f.main.event_loop().clone();
        let manager = f.manager.clone();
        let controller = Rc::downgrade(&f.controller);
        let hardware = f.hardware.clone();
        let rejected = rejected.clone();
        move || {
            let controller = controller.upgrade().unwrap();
            let rejected = rejected.clone();
            main_loop.post(move |_| {
                let _sub = controller.operation_finished.connect(move |(_, result)| {
                    rejected.set(result.error.code == DisplayErrorCode::Busy);
                });
                controller.set_power(&[], PowerState::Off);
            });
            Some(HardwareSnapshot {
                topology_generation: manager.hardware().unwrap().topology_generation + 1,
                displays: vec![
                    hardware.displays[1].clone(),
                    physical("injected-third"),
                    hardware.displays[0].clone(),
                ],
                ..hardware.clone()
            })
        }
    }));
    let (results, _sub) = record(&coordinator);
    coordinator.invalidate();
    f.wait(|| !results.borrow().is_empty());
    assert_eq!(*results.borrow(), vec![true]);
    assert!(rejected.get());
    assert_eq!(f.manager.applied().unwrap().logical_displays.len(), 3);
    for name in ["a", "b", "injected-third"] {
        assert!(f.manager.display(&id(name)).is_some());
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InvalidateDuring {
    Probe,
    Hardware,
    DelegateSnapshot,
    EmptyBaseline,
    Applied,
}

// Use actual manager/delegate callbacks: a new invalidation is not a request to
// undo a published hardware receipt, but an old plan must not be issued as new.
fn invalidation_scenario(point: InvalidateDuring, unplug: bool) {
    use ConfigureMode::{Commit, TestOnly};
    let f = Fixture::new();
    let hook = Rc::new(RefCell::new(Weak::<DisplayTopologyCoordinator>::new()));
    let probes = Rc::new(Cell::new(0));
    let coordinator = f.coordinator(Rc::new({
        let hook = hook.clone();
        let probes = probes.clone();
        let hardware = f.hardware.clone();
        let manager = f.manager.clone();
        let controller = f.controller.clone();
        let ev = f.main.event_loop().clone();
        move || {
            assert!(
                !controller.can_change_output_color_mode(),
                "gate between generations"
            );
            let before = probes.get();
            probes.set(before + 1);
            if before == 0 && point == InvalidateDuring::Probe {
                hook.borrow().upgrade().unwrap().invalidate();
                // A rejected unrelated operation wakes a blocked coordinator.
                // Pump it inside the probe; it must not recursively probe.
                controller.set_power(&[], PowerState::Off);
                ev.dispatch().unwrap();
                ev.dispatch().unwrap();
                assert_eq!(probes.get(), 1, "nested probe");
            }
            let mut next = hardware.clone();
            next.topology_generation = manager.hardware().unwrap().topology_generation + 1;
            if before == 0 && unplug {
                next.displays.clear();
            }
            Some(next)
        }
    }));
    hook.replace(Rc::downgrade(&coordinator));
    let publications = Rc::new(RefCell::new(Vec::new()));
    let _changes = f.manager.displays_changed.connect({
        let publications = publications.clone();
        let coordinator = coordinator.clone();
        move |receipt| {
            publications.borrow_mut().push(receipt);
            if matches!(
                (point, receipt),
                (InvalidateDuring::Hardware, (2, 0))
                    | (InvalidateDuring::EmptyBaseline, (2, 2))
                    | (InvalidateDuring::Applied, (2, 3))
            ) {
                coordinator.invalidate();
            }
        }
    });
    let _delegate = f.native.hardware_invalidated().connect({
        let coordinator = coordinator.clone();
        let manager = f.manager.clone();
        move |generation| {
            // The initial invalidate also says "2", but hardware is still 1 then.
            if point == InvalidateDuring::DelegateSnapshot
                && generation == 2
                && manager.hardware().unwrap().topology_generation == 2
            {
                coordinator.invalidate();
            }
        }
    });
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let _operation = f.controller.operation_finished.connect({
        let outcomes = outcomes.clone();
        move |(token, result)| {
            if token.starts_with("apply-") {
                outcomes.borrow_mut().push(result);
            }
        }
    });
    let (ready, _ready) = record(&coordinator);
    coordinator.invalidate();
    f.wait(|| !ready.borrow().is_empty());
    assert_eq!(*ready.borrow(), [true]);
    assert_eq!(probes.get(), 2);
    let changes = publications.borrow();
    assert_eq!(
        changes.first(),
        Some(&(2, 0)),
        "accepted hardware still published"
    );
    assert_eq!(
        changes.contains(&(2, 2)),
        matches!(
            point,
            InvalidateDuring::EmptyBaseline | InvalidateDuring::Applied
        )
    );
    let mut configured = vec![];
    if point == InvalidateDuring::Applied {
        configured.extend([(2, TestOnly), (2, Commit)]);
        // This physical apply had already committed. Keep the controller's
        // actual stale-publication receipt, but not a reconciliation for it.
        assert_eq!(outcomes.borrow().len(), 2);
        assert_eq!(
            outcomes.borrow()[0].error.code,
            DisplayErrorCode::StaleConfiguration
        );
        assert!(outcomes.borrow()[0].applied.is_some());
    } else {
        assert_eq!(outcomes.borrow().len(), 1);
    }
    configured.extend([(3, TestOnly), (3, Commit)]);
    assert_eq!(*f.configured.borrow(), configured);
    let latest = f.manager.applied().unwrap();
    assert_eq!(latest.topology_generation, 3);
    assert_eq!(latest.logical_displays.len(), 2);
    assert!(f.controller.can_change_output_color_mode());
}

#[test]
fn invalidate_inside_probe_preserves_accepted_hardware_and_has_one_probe_owner() {
    invalidation_scenario(InvalidateDuring::Probe, false);
}

#[test]
fn invalidate_during_hardware_publication_skips_old_baseline_and_apply() {
    invalidation_scenario(InvalidateDuring::Hardware, false);
}

#[test]
fn invalidate_during_delegate_snapshot_skips_old_baseline_and_apply() {
    invalidation_scenario(InvalidateDuring::DelegateSnapshot, false);
}

#[test]
fn invalidate_during_empty_baseline_skips_old_apply() {
    invalidation_scenario(InvalidateDuring::EmptyBaseline, false);
}

#[test]
fn invalidate_during_last_output_removal_never_announces_stale_empty_ready() {
    invalidation_scenario(InvalidateDuring::EmptyBaseline, true);
}

#[test]
fn invalidate_during_recovery_commit_preserves_receipt_without_stale_reconciled() {
    invalidation_scenario(InvalidateDuring::Applied, false);
}

#[test]
fn stale_failed_probe_does_not_spend_one_of_three_fresh_attempts() {
    let f = Fixture::new();
    let hook = Rc::new(RefCell::new(Weak::<DisplayTopologyCoordinator>::new()));
    let probes = Rc::new(Cell::new(0));
    let coordinator = f.coordinator(Rc::new({
        let hook = hook.clone();
        let probes = probes.clone();
        move || {
            probes.set(probes.get() + 1);
            if probes.get() == 1 {
                hook.borrow().upgrade().unwrap().invalidate();
            }
            None
        }
    }));
    hook.replace(Rc::downgrade(&coordinator));
    let (ready, _ready) = record(&coordinator);
    coordinator.invalidate();
    f.wait(|| !ready.borrow().is_empty());
    assert_eq!(*ready.borrow(), [false]);
    assert_eq!(
        probes.get(),
        4,
        "one stale failure, then three current failures"
    );
    assert!(f.configured.borrow().is_empty());
    assert_eq!(f.manager.applied().unwrap().topology_generation, 1);
    assert!(f.controller.can_change_output_color_mode());
}

#[test]
fn synchronous_apply_failure_survives_nested_dispatch_before_apply_returns() {
    let f = Fixture::new();
    let mut hardware = f.hardware.clone();
    hardware.topology_generation = 2;
    // A valid hardware snapshot, but its request exceeds the layout limit;
    // apply reports an ordinary validation failure before returning its token.
    hardware.displays = (0..=lawn_compositor::display::display_layout::MAXIMUM_DISPLAY_COUNT)
        .map(|i| physical(&format!("p{i}")))
        .collect();
    assert!(hardware.is_valid());
    let coordinator = f.coordinator(Rc::new(move || Some(hardware.clone())));
    let (ready, _ready) = record(&coordinator);
    let observed = Rc::new(Cell::new(false));
    let _op = f.controller.operation_finished.connect({
        let ev = f.main.event_loop().clone();
        let observed = observed.clone();
        move |(_, result)| {
            assert_eq!(result.error.code, DisplayErrorCode::InvalidLayout);
            ev.dispatch().unwrap();
            observed.set(true);
        }
    });
    coordinator.invalidate();
    f.wait(|| observed.get());
    assert_eq!(*ready.borrow(), [false]);
    assert!(f.configured.borrow().is_empty());
    assert!(f.controller.can_change_output_color_mode());
}

#[test]
fn preference_changed_by_hardware_publication_is_sampled_on_the_next_run() {
    let f = Fixture::new();
    let mut saved = f.controller.current_request().unwrap();
    saved.primary = id("b");
    saved.placements.clear();
    saved.mirror_groups = vec![vec![id("b"), id("a")]];
    let _changes = f.manager.displays_changed.connect({
        let hardware = f.hardware.clone();
        let path = f.path();
        move |receipt| {
            if receipt == (2, 0) {
                assert!(DisplayPreferences::new(path.clone()).save(&hardware, &saved, None));
            }
        }
    });
    let coordinator = f.coordinator(Rc::new({
        let hardware = f.hardware.clone();
        let manager = f.manager.clone();
        move || {
            Some(HardwareSnapshot {
                topology_generation: manager.hardware().unwrap().topology_generation + 1,
                ..hardware.clone()
            })
        }
    }));
    let (ready, _ready) = record(&coordinator);
    coordinator.start();
    f.wait(|| ready.borrow().len() == 1);
    assert_eq!(f.manager.primary_display().unwrap().id, id("a"));
    coordinator.invalidate();
    f.wait(|| ready.borrow().len() == 2);
    assert_eq!(f.manager.primary_display().unwrap().id, id("b"));
    assert_eq!(*ready.borrow(), [true, true]);
}

fn changing_topology(f: &Fixture, variant: Rc<Cell<u32>>) -> Rc<DisplayTopologyCoordinator> {
    f.coordinator(Rc::new({
        let hardware = f.hardware.clone();
        let manager = f.manager.clone();
        move || {
            let mut h = hardware.clone();
            h.topology_generation = manager.hardware().unwrap().topology_generation + 1;
            match variant.get() {
                1 => {
                    h.displays.retain(|d| d.session_id == id("a"));
                }
                2 => {
                    h.displays[1].persistent_key = "unrelated-b".into();
                }
                3 => {
                    let b = &mut h.displays[1];
                    let mut mode = b.modes[0].clone();
                    mode.refresh_millihz = 50_000;
                    mode.pixel_clock_khz = 123_750;
                    b.modes = vec![mode.clone()];
                    b.native_mode = Some(mode.clone());
                    b.current_mode = Some(mode);
                }
                4 => {
                    h.displays = vec![physical("unrelated")];
                }
                _ => {}
            }
            Some(h)
        }
    }))
}
fn establish_temporary_rescue(
    f: &Fixture,
    c: &Rc<DisplayTopologyCoordinator>,
    ready: &Rc<RefCell<Vec<bool>>>,
) {
    // A real normalized user layout, not the default topology. Nothing is saved.
    let mut applied = f.manager.applied().unwrap();
    applied.revision += 1;
    applied.placements[0].edge = LayoutEdge::Left;
    applied.logical_displays[1].bounds = Rect::new(-1920, 0, 1920, 1080);
    applied.logical_displays[1].work_area = applied.logical_displays[1].bounds;
    assert!(f.manager.install_applied(applied, None));
    f.degrade.set(true);
    c.invalidate();
    f.wait(|| ready.borrow().len() == 1);
    assert_eq!(*ready.borrow(), [true]);
    assert_eq!(f.manager.applied().unwrap().logical_displays.len(), 1);
    assert!(
        !f.path().exists(),
        "automatic rescue must not persist layout"
    );
    f.degrade.set(false);
}
fn restored_two(f: &Fixture) {
    let applied = f.manager.applied().unwrap();
    assert_eq!(applied.logical_displays.len(), 2);
    assert_eq!(applied.placements[0].edge, LayoutEdge::Left);
    assert_eq!(applied.placements[0].display, id("b"));
}
#[test]
fn recovery_intent_restores_original_enabled_destinations_and_placement() {
    let f = Fixture::new();
    let c = changing_topology(&f, Rc::new(Cell::new(0)));
    let (ready, _sub) = record(&c);
    establish_temporary_rescue(&f, &c, &ready);
    c.invalidate();
    f.wait(|| ready.borrow().len() == 2);
    restored_two(&f);
    assert!(!f.path().exists());
}
#[test]
fn recovery_intent_survives_temporarily_absent_destination_and_fresh_identity() {
    let f = Fixture::new();
    let variant = Rc::new(Cell::new(0));
    let c = changing_topology(&f, variant.clone());
    let (ready, _sub) = record(&c);
    establish_temporary_rescue(&f, &c, &ready);
    variant.set(1);
    c.invalidate();
    f.wait(|| ready.borrow().len() == 2);
    assert_eq!(f.manager.applied().unwrap().logical_displays.len(), 1);
    variant.set(0);
    c.invalidate();
    f.wait(|| ready.borrow().len() == 3);
    restored_two(&f);
}
#[test]
fn recovery_intent_reverted_preview_does_not_replace_desired_layout() {
    let f = Fixture::new();
    let c = changing_topology(&f, Rc::new(Cell::new(0)));
    let (ready, _sub) = record(&c);
    establish_temporary_rescue(&f, &c, &ready);
    let request = f.controller.current_request().unwrap();
    f.controller.apply(&request, "owner", 5000);
    f.wait(|| !f.controller.busy());
    let token = f.controller.preview_token();
    assert!(!token.is_empty());
    f.controller.revert(&token, "owner");
    f.wait(|| !f.controller.busy());
    c.invalidate();
    f.wait(|| ready.borrow().len() == 2);
    restored_two(&f);
}
#[test]
fn recovery_intent_explicit_confirm_takes_precedence() {
    let f = Fixture::new();
    let c = changing_topology(&f, Rc::new(Cell::new(0)));
    let (ready, _sub) = record(&c);
    establish_temporary_rescue(&f, &c, &ready);
    let request = f.controller.current_request().unwrap();
    f.controller.apply(&request, "owner", 5000);
    f.wait(|| !f.controller.busy());
    assert!(!f.controller.preview_token().is_empty());
    f.controller.confirm(&f.controller.preview_token(), "owner");
    assert!(f.path().exists());
    c.invalidate();
    f.wait(|| ready.borrow().len() == 2);
    assert_eq!(f.manager.applied().unwrap().logical_displays.len(), 1);
    // Confirmed A-only must also clear dormant intent, not only rely on saved precedence.
    fs::remove_file(f.path()).unwrap();
    c.invalidate();
    f.wait(|| ready.borrow().len() == 3);
    assert_eq!(f.manager.applied().unwrap().logical_displays.len(), 1);
}

fn confirm_color(f: &Fixture, id: DisplayId, white: i32) {
    let current = f.controller.current_request().unwrap();
    let color = OutputColorSettings {
        hdr: false,
        reference_white: white,
    };
    f.controller
        .preview_color(&current.base, "owner", id, color)
        .unwrap();
    f.wait(|| !f.controller.busy());
    let token = f.controller.preview_token();
    assert!(!token.is_empty());
    f.controller.confirm(&token, "owner");
    assert!(f.controller.preview_token().is_empty());
}
#[test]
fn recovery_intent_color_only_confirmation_saves_no_false_layout() {
    for absent in [false, true] {
        let f = Fixture::new();
        let variant = Rc::new(Cell::new(0));
        let c = changing_topology(&f, variant.clone());
        let (ready, _sub) = record(&c);
        establish_temporary_rescue(&f, &c, &ready);
        if absent {
            variant.set(1);
            c.invalidate();
            f.wait(|| ready.borrow().len() == 2);
        }
        confirm_color(&f, id("a"), 250);
        let hw = f.manager.hardware().unwrap();
        let revision = f.manager.applied().unwrap().revision;
        let prefs = DisplayPreferences::new(f.path());
        assert!(
            prefs.restore(&hw, revision, None).is_none(),
            "color is not layout confirmation"
        );
        let mut request = f.controller.current_request().unwrap();
        request.displays.iter_mut().for_each(|d| d.color = None);
        prefs.restore_known_colors(&hw, &mut request);
        assert_eq!(request.displays[0].color.unwrap().reference_white, 250);
        let expected = ready.borrow().len() + 1;
        variant.set(0);
        c.invalidate();
        f.wait(|| ready.borrow().len() == expected);
        restored_two(&f);
        assert_eq!(
            f.manager
                .applied()
                .unwrap()
                .physical_displays
                .iter()
                .find(|d| d.session_id == id("a"))
                .unwrap()
                .color
                .reference_white,
            250
        );
    }
}
#[test]
fn recovery_intent_color_only_confirmation_preserves_saved_full_layout() {
    let f = Fixture::new();
    let c = changing_topology(&f, Rc::new(Cell::new(0)));
    let (ready, _sub) = record(&c);
    establish_temporary_rescue(&f, &c, &ready);
    // Valid external saved profile supersedes retained intent; color changes
    // must not rewrite its geometry while only A is actually lit.
    let mut saved = f.controller.current_request().unwrap();
    saved.displays.iter_mut().for_each(|d| d.enabled = true);
    saved.placements = vec![DisplayPlacement {
        display: id("b"),
        parent: id("a"),
        edge: LayoutEdge::Top,
        offset: 0,
    }];
    let prefs = DisplayPreferences::new(f.path());
    let hw = f.manager.hardware().unwrap();
    assert!(prefs.save(&hw, &saved, None));
    let rev = f.manager.applied().unwrap().revision;
    let before = prefs.restore(&hw, rev, None).unwrap();
    confirm_color(&f, id("a"), 270);
    let after = prefs.restore(&hw, rev, None).unwrap();
    let mut expected = before.clone();
    expected
        .displays
        .iter_mut()
        .find(|d| d.display == id("a"))
        .unwrap()
        .color = Some(OutputColorSettings {
        hdr: false,
        reference_white: 270,
    });
    assert_eq!(after, expected);
    c.invalidate();
    f.wait(|| ready.borrow().len() == 2);
    let applied = f.manager.applied().unwrap();
    assert_eq!(applied.placements[0].edge, LayoutEdge::Top);
    fs::remove_file(f.path()).unwrap();
    c.invalidate();
    f.wait(|| ready.borrow().len() == 3);
    assert_eq!(
        f.manager.applied().unwrap().placements[0].edge,
        LayoutEdge::Top
    );
}
#[test]
fn recovery_intent_failed_save_and_revert_keep_original() {
    let f = Fixture::new();
    let c = changing_topology(&f, Rc::new(Cell::new(0)));
    let (ready, _sub) = record(&c);
    establish_temporary_rescue(&f, &c, &ready);
    fs::create_dir(f.path()).unwrap();
    f.controller
        .apply(&f.controller.current_request().unwrap(), "owner", 5000);
    f.wait(|| !f.controller.busy());
    let token = f.controller.preview_token();
    assert!(!token.is_empty());
    f.controller.confirm(&token, "owner");
    assert_eq!(f.controller.preview_token(), token);
    f.controller.revert(&token, "owner");
    f.wait(|| !f.controller.busy());
    fs::remove_dir(f.path()).unwrap();
    c.invalidate();
    f.wait(|| ready.borrow().len() == 2);
    restored_two(&f);
}
#[test]
fn recovery_intent_wrong_identity_or_unavailable_mode_does_not_consume_it() {
    for wrong in [2, 3] {
        let f = Fixture::new();
        let variant = Rc::new(Cell::new(0));
        let c = changing_topology(&f, variant.clone());
        let (ready, _sub) = record(&c);
        establish_temporary_rescue(&f, &c, &ready);
        variant.set(wrong);
        c.invalidate();
        f.wait(|| ready.borrow().len() == 2);
        assert_eq!(
            f.manager.applied().unwrap().logical_displays.len(),
            1,
            "must not apply saved intent against a different identity or unavailable timing"
        );
        variant.set(0);
        c.invalidate();
        f.wait(|| ready.borrow().len() == 3);
        restored_two(&f);
    }
}
#[test]
fn recovery_intent_is_owned_before_reentrant_recovery_publication() {
    let f = Fixture::new();
    let c = changing_topology(&f, Rc::new(Cell::new(0)));
    let (ready, _sub) = record(&c);
    let recorded = Rc::new(Cell::new(false));
    let _sub = f.manager.displays_changed.connect({
        let c = c.clone();
        let f_manager = f.manager.clone();
        let degrade = f.degrade.clone();
        let recorded = recorded.clone();
        move |(generation, _)| {
            if generation == 2
                && f_manager
                    .applied()
                    .is_some_and(|a| a.logical_displays.len() == 1)
            {
                recorded.set(true);
                degrade.set(false);
                c.invalidate();
            }
        }
    });
    let mut actual = f.manager.applied().unwrap();
    actual.revision += 1;
    actual.placements[0].edge = LayoutEdge::Left;
    actual.logical_displays[1].bounds = Rect::new(-1920, 0, 1920, 1080);
    actual.logical_displays[1].work_area = actual.logical_displays[1].bounds;
    assert!(f.manager.install_applied(actual, None));
    f.degrade.set(true);
    c.invalidate();
    f.wait(|| !ready.borrow().is_empty());
    assert!(recorded.get());
    assert_eq!(*ready.borrow(), [true]);
    restored_two(&f);
    assert!(!f.path().exists());
}

#[test]
fn recovery_intent_full_layout_choice_in_connected_subset_supersedes_dormant_layout() {
    for immediate in [false, true] {
        let f = Fixture::new();
        let variant = Rc::new(Cell::new(0));
        let c = changing_topology(&f, variant.clone());
        let (ready, _sub) = record(&c);
        establish_temporary_rescue(&f, &c, &ready);
        variant.set(1);
        c.invalidate();
        f.wait(|| ready.borrow().len() == 2);
        let mut request = f.controller.current_request().unwrap();
        request.displays[0].scale =
            lawn_compositor::compositor::output_scale::OutputScale::from_numerator(150).unwrap();
        f.controller
            .apply(&request, "owner", if immediate { 0 } else { 5000 });
        f.wait(|| !f.controller.busy());
        if !immediate {
            let token = f.controller.preview_token();
            assert!(!token.is_empty());
            f.controller.confirm(&token, "owner");
        }
        assert!(f.path().exists() && f.controller.preview_token().is_empty());
        variant.set(0);
        c.invalidate();
        f.wait(|| ready.borrow().len() == 3);
        let applied = f.manager.applied().unwrap();
        assert_eq!(applied.logical_displays.len(), 2);
        assert_eq!(
            applied
                .logical_displays
                .iter()
                .find(|l| l.id == id("a"))
                .unwrap()
                .scale
                .numerator(),
            150
        );
    }
}
#[test]
fn recovery_intent_full_layout_choice_on_unrelated_identity_does_not_clear() {
    let f = Fixture::new();
    let variant = Rc::new(Cell::new(0));
    let c = changing_topology(&f, variant.clone());
    let (ready, _sub) = record(&c);
    establish_temporary_rescue(&f, &c, &ready);
    variant.set(4);
    c.invalidate();
    f.wait(|| ready.borrow().len() == 2);
    f.controller
        .apply(&f.controller.current_request().unwrap(), "owner", 0);
    f.wait(|| !f.controller.busy());
    assert!(f.path().exists());
    variant.set(0);
    c.invalidate();
    f.wait(|| ready.borrow().len() == 3);
    restored_two(&f);
}
#[test]
fn recovery_intent_full_restoration_reentrant_publication_does_not_erase_intent() {
    let f = Fixture::new();
    let c = changing_topology(&f, Rc::new(Cell::new(0)));
    let (ready, _sub) = record(&c);
    establish_temporary_rescue(&f, &c, &ready);
    let saw = Rc::new(Cell::new(false));
    let _sub = f.manager.displays_changed.connect({
        let c = c.clone();
        let manager = f.manager.clone();
        let saw = saw.clone();
        move |(g, _)| {
            if g == 3
                && manager
                    .applied()
                    .is_some_and(|a| a.logical_displays.len() == 2)
            {
                saw.set(true);
                c.invalidate();
            }
        }
    });
    c.invalidate();
    f.wait(|| ready.borrow().len() == 2);
    assert!(saw.get());
    assert_eq!(f.manager.applied().unwrap().topology_generation, 4);
    restored_two(&f);
}
