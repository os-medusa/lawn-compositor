// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::main_loop::MainLoop,
    display::{
        callback_native_display_delegate::CallbackNativeDisplayDelegate,
        display_configuration_controller::DisplayConfigurationController,
        display_manager::DisplayManager, display_preferences::DisplayPreferences,
        display_topology_coordinator::DisplayTopologyCoordinator, display_types::*,
        native_display_delegate::PowerState,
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
    rc::Rc,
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
        let native = CallbackNativeDisplayDelegate::new(
            main.event_loop(),
            hardware.clone(),
            Some(Rc::new(|_, _| ConfigurationResult {
                succeeded: true,
                ..Default::default()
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
