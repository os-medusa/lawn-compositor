// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/display/resolution_notification_controller_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_compositor::{
    compositor::output_scale::OutputScale,
    core::main_loop::MainLoop,
    display::{
        display_configuration_controller::DisplayConfigurationController,
        display_manager::DisplayManager, display_preferences::DisplayPreferences, display_types::*,
        native_display_delegate::*,
    },
};
use lawn_toolkit::base::{
    geometry::{Rect, Size},
    signal::Signal,
    uuid::Uuid,
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    fs,
    path::PathBuf,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};
fn id(value: &str) -> DisplayId {
    DisplayId::new(value)
}
fn mode(size: Size) -> DisplayMode {
    DisplayMode {
        pixel_size: size,
        refresh_millihz: 60000,
        pixel_clock_khz: 148500,
        horizontal_total: size.width + 100,
        vertical_total: size.height + 50,
        flags: 0,
        name: "mode".into(),
        preferred: true,
    }
}
fn output(name: &str, size: Size) -> DisplaySnapshot {
    let mode = mode(size);
    DisplaySnapshot {
        session_id: id(name),
        persistent_key: format!("edid-{name}"),
        port_key: format!("port-{name}"),
        connector_name: name.into(),
        device_path: "/dev/dri/card0".into(),
        physical_size_mm: Size::new(600, 340),
        modes: vec![mode.clone()],
        current_mode: Some(mode),
        capabilities: DisplayCapability::Scale
            | DisplayCapability::Rotation
            | DisplayCapability::Power,
        ..Default::default()
    }
}
fn hardware() -> HardwareSnapshot {
    HardwareSnapshot {
        compositor_instance_id: "instance".into(),
        seat_id: "seat0".into(),
        topology_generation: 3,
        displays: vec![
            output("internal", Size::new(1920, 1080)),
            output("external", Size::new(2560, 1440)),
        ],
    }
}
fn logical(name: &str, wayland: &str, bounds: Rect, primary: bool) -> LogicalDisplay {
    LogicalDisplay {
        id: id(name),
        destinations: vec![id(name)],
        wayland_name: wayland.into(),
        bounds,
        work_area: bounds,
        primary,
        ..Default::default()
    }
}
fn applied(state: &HardwareSnapshot) -> AppliedConfiguration {
    AppliedConfiguration {
        compositor_instance_id: state.compositor_instance_id.clone(),
        topology_generation: state.topology_generation,
        revision: 7,
        physical_displays: state.displays.clone(),
        logical_displays: vec![
            logical("internal", "eDP-1", Rect::new(0, 0, 1920, 1080), true),
            logical("external", "DP-1", Rect::new(1920, 0, 2560, 1440), false),
        ],
        placements: vec![DisplayPlacement {
            display: id("external"),
            parent: id("internal"),
            edge: LayoutEdge::Right,
            offset: 0,
        }],
    }
}
fn request(state: &HardwareSnapshot) -> DisplayConfiguration {
    DisplayConfiguration {
        base: DisplayConfigurationBase {
            compositor_instance_id: state.compositor_instance_id.clone(),
            topology_generation: state.topology_generation,
            applied_revision: 7,
        },
        displays: vec![
            DisplayRequest {
                display: id("internal"),
                mode: state.displays[0].modes[0].clone(),
                ..Default::default()
            },
            DisplayRequest {
                display: id("external"),
                mode: state.displays[1].modes[0].clone(),
                scale: OutputScale::from_numerator(150).unwrap(),
                ..Default::default()
            },
        ],
        primary: id("external"),
        placements: vec![DisplayPlacement {
            display: id("internal"),
            parent: id("external"),
            edge: LayoutEdge::Left,
            offset: 0,
        }],
        ..Default::default()
    }
}
#[derive(Default)]
struct FakeDelegate {
    deferred: Cell<bool>,
    pending: RefCell<VecDeque<ConfigureCallback>>,
    calls: RefCell<Vec<(DisplayConfiguration, ConfigureMode)>>,
    power: RefCell<Vec<(Vec<DisplayId>, PowerState)>>,
    invalidated: Signal<u64>,
}
impl FakeDelegate {
    fn complete(&self) {
        let callback = self.pending.borrow_mut().pop_front().unwrap();
        callback(ConfigurationResult {
            succeeded: true,
            ..Default::default()
        });
    }
    fn invalidate(&self, generation: u64) {
        self.invalidated.emit(generation);
    }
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
        request: &DisplayConfiguration,
        mode: ConfigureMode,
        _: ConfigureOperation,
        callback: ConfigureCallback,
    ) {
        self.calls.borrow_mut().push((request.clone(), mode));
        if self.deferred.get() {
            self.pending.borrow_mut().push_back(callback);
        } else {
            callback(ConfigurationResult {
                succeeded: true,
                ..Default::default()
            });
        }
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
struct Fixture {
    main: MainLoop,
    directory: PathBuf,
    snapshot: HardwareSnapshot,
    manager: Rc<DisplayManager>,
    delegate: Rc<FakeDelegate>,
    controller: Rc<DisplayConfigurationController>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let directory =
            std::env::temp_dir().join(format!("lawn-display-controller-{}", Uuid::generate()));
        fs::create_dir_all(&directory).unwrap();
        let snapshot = hardware();
        let manager = Rc::new(DisplayManager::default());
        assert!(manager.install_hardware(snapshot.clone(), None));
        assert!(manager.install_applied(applied(&snapshot), None));
        let delegate = Rc::new(FakeDelegate::default());
        let controller = DisplayConfigurationController::new(
            main.event_loop(),
            manager.clone(),
            delegate.clone(),
            DisplayPreferences::new(directory.join("display.json")),
        );
        Self {
            main,
            directory,
            snapshot,
            manager,
            delegate,
            controller,
        }
    }
    fn path(&self) -> PathBuf {
        self.directory.join("display.json")
    }
    fn wait(&self, condition: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(3);
        while !condition() {
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(1));
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}
#[test]
fn source_applies_only_after_test_and_persists_only_on_confirm() {
    let f = Fixture::new();
    let op = f.controller.apply(&request(&f.snapshot), ":1.20", 1000);
    assert!(op.starts_with("apply-"));
    assert_eq!(f.delegate.calls.borrow().len(), 2);
    assert_eq!(f.manager.applied().unwrap().revision, 8);
    assert!(!f.controller.preview_token().is_empty() && !f.path().exists());
    f.controller.confirm(&f.controller.preview_token(), ":1.20");
    assert!(f.path().exists());
    assert_eq!(
        DisplayPreferences::new(f.path())
            .restore(&f.snapshot, 8, None)
            .unwrap()
            .primary,
        id("external")
    );
}
#[test]
fn source_rejected_concurrent_requests_do_not_release_active_transaction() {
    let f = Fixture::new();
    f.delegate.deferred.set(true);
    f.controller.apply(&request(&f.snapshot), "owner", 1000);
    assert!(f.controller.busy());
    f.controller.test(&request(&f.snapshot));
    assert!(f.controller.busy());
    f.controller.set_power(&[], PowerState::Off);
    assert!(f.controller.busy());
    f.controller.confirm("foreign", "other");
    assert!(f.controller.busy());
    f.delegate.complete();
    assert_eq!(f.delegate.pending.borrow().len(), 1);
    f.delegate.complete();
    assert!(!f.controller.busy());
    assert_eq!(f.manager.applied().unwrap().revision, 8);
}
#[test]
fn source_confirming_preview_being_reverted_keeps_revert() {
    let f = Fixture::new();
    f.delegate.deferred.set(true);
    f.controller.apply(&request(&f.snapshot), "owner", 1000);
    f.delegate.complete();
    f.delegate.complete();
    let preview = f.controller.preview_token();
    assert!(!preview.is_empty() && !f.controller.busy());
    f.controller.revert(&preview, "owner");
    assert!(f.controller.busy());
    let confirmed = Rc::new(Cell::new(true));
    let _sub = f.controller.operation_finished.connect({
        let confirmed = confirmed.clone();
        move |(token, result)| {
            if token.starts_with("confirm-") {
                confirmed.set(result.succeeded);
            }
        }
    });
    f.controller.confirm(&preview, "owner");
    assert!(!confirmed.get() && f.controller.busy());
    f.delegate.complete();
    f.delegate.complete();
    assert!(!f.controller.busy() && f.controller.preview_token().is_empty());
    assert_eq!(f.manager.primary_display().unwrap().id, id("internal"));
    assert!(!f.path().exists());
}
#[test]
fn source_snapshot_invalidation_during_test_prevents_commit() {
    let f = Fixture::new();
    f.delegate.deferred.set(true);
    let error = Rc::new(Cell::new(DisplayErrorCode::None));
    let _sub = f.controller.operation_finished.connect({
        let error = error.clone();
        move |(_, result)| error.set(result.error.code)
    });
    f.controller.apply(&request(&f.snapshot), "owner", 1000);
    f.delegate.invalidate(f.snapshot.topology_generation + 1);
    f.delegate.complete();
    assert!(!f.controller.busy());
    assert_eq!(error.get(), DisplayErrorCode::StaleConfiguration);
    assert_eq!(f.delegate.calls.borrow().len(), 1);
    assert_eq!(f.manager.applied().unwrap().revision, 7);
}
#[test]
fn source_timeout_and_owner_loss_restore_previous_configuration() {
    let f = Fixture::new();
    f.controller.apply(&request(&f.snapshot), ":1.20", 10);
    f.wait(|| f.controller.preview_token().is_empty());
    assert_eq!(f.manager.applied().unwrap().revision, 9);
    assert_eq!(f.manager.primary_display().unwrap().id, id("internal"));
    assert_eq!(f.delegate.calls.borrow().len(), 4);
    let mut next = request(&f.snapshot);
    next.base.applied_revision = 9;
    f.controller.apply(&next, ":1.21", 1000);
    assert!(!f.controller.preview_token().is_empty());
    f.controller.owner_disconnected(":1.21");
    assert!(f.controller.preview_token().is_empty());
    assert_eq!(f.manager.primary_display().unwrap().id, id("internal"));
}
#[test]
fn source_rejects_stale_and_foreign_preview_tokens() {
    let f = Fixture::new();
    let failures = Rc::new(Cell::new(0));
    let _sub = f.controller.operation_finished.connect({
        let failures = failures.clone();
        move |(_, result)| {
            if !result.succeeded {
                failures.set(failures.get() + 1);
            }
        }
    });
    let mut stale = request(&f.snapshot);
    stale.base.applied_revision = 6;
    f.controller.apply(&stale, ":1.20", 1000);
    assert_eq!(f.delegate.calls.borrow().len(), 0);
    assert_eq!(failures.get(), 1);
    f.controller.apply(&request(&f.snapshot), ":1.20", 1000);
    f.controller.confirm(&f.controller.preview_token(), ":1.99");
    assert!(!f.controller.preview_token().is_empty());
    assert_eq!(failures.get(), 2);
}
#[test]
fn source_immediate_change_persists_without_preview_or_owner_lifetime() {
    let f = Fixture::new();
    f.controller.apply(&request(&f.snapshot), ":1.20", 0);
    assert!(f.controller.preview_token().is_empty() && f.path().exists());
    assert_eq!(f.manager.applied().unwrap().revision, 8);
    f.controller.owner_disconnected(":1.20");
    assert_eq!(f.manager.applied().unwrap().revision, 8);
}
#[test]
fn source_mode_changes_publish_selected_mode_and_revert_previous_selection() {
    let mut f = Fixture::new();
    f.snapshot.topology_generation += 1;
    f.snapshot.displays[1]
        .modes
        .push(mode(Size::new(1920, 1080)));
    f.delegate.invalidate(f.snapshot.topology_generation);
    assert!(f.manager.install_hardware(f.snapshot.clone(), None));
    assert!(f.manager.install_applied(applied(&f.snapshot), None));
    let mut first = request(&f.snapshot);
    first.displays[1].mode = f.snapshot.displays[1].modes[1].clone();
    f.controller.apply(&first, ":1.20", 0);
    assert_eq!(f.manager.applied().unwrap().revision, 8);
    assert_eq!(
        f.manager.applied().unwrap().physical_displays[1]
            .current_mode
            .as_ref()
            .unwrap()
            .pixel_size,
        Size::new(1920, 1080)
    );
    let mut second = request(&f.snapshot);
    second.base.applied_revision = 8;
    f.controller.apply(&second, ":1.20", 1000);
    assert_eq!(
        f.manager.applied().unwrap().physical_displays[1]
            .current_mode
            .as_ref()
            .unwrap()
            .pixel_size,
        Size::new(2560, 1440)
    );
    f.controller.revert(&f.controller.preview_token(), ":1.20");
    assert_eq!(
        f.manager.applied().unwrap().physical_displays[1]
            .current_mode
            .as_ref()
            .unwrap()
            .pixel_size,
        Size::new(1920, 1080)
    );
    assert_eq!(
        f.delegate.calls.borrow().last().unwrap().0.displays[1]
            .mode
            .pixel_size,
        Size::new(1920, 1080)
    );
}
#[test]
fn source_persistence_failure_completes_only_after_asynchronous_rollback() {
    let f = Fixture::new();
    f.delegate.deferred.set(true);
    let controller = DisplayConfigurationController::new(
        f.main.event_loop(),
        f.manager.clone(),
        f.delegate.clone(),
        DisplayPreferences::new(f.directory.clone()),
    );
    let completed = Rc::new(RefCell::new(None));
    let _sub = controller.operation_finished.connect({
        let completed = completed.clone();
        move |finished| {
            completed.replace(Some(finished));
        }
    });
    let token = controller.apply(&request(&f.snapshot), ":1.20", 0);
    f.delegate.complete();
    f.delegate.complete();
    assert!(controller.busy() && completed.borrow().is_none());
    f.delegate.complete();
    assert!(controller.busy());
    f.delegate.complete();
    assert!(!controller.busy());
    let completed = completed.borrow().clone().unwrap();
    assert_eq!(completed.0, token);
    assert!(!completed.1.succeeded);
    assert_eq!(completed.1.error.code, DisplayErrorCode::PersistenceFailed);
    assert_eq!(f.manager.primary_display().unwrap().id, id("internal"));
}
#[test]
fn source_mirror_rollback_keeps_source_as_primary() {
    let mut f = Fixture::new();
    f.snapshot.topology_generation += 1;
    for physical in &mut f.snapshot.displays {
        physical.capabilities = physical.capabilities | DisplayCapability::SoftwareMirror;
    }
    let mut mirrored = applied(&f.snapshot);
    mirrored.logical_displays.pop();
    mirrored.logical_displays[0]
        .destinations
        .push(id("external"));
    mirrored.placements.clear();
    assert!(f.manager.install_hardware(f.snapshot.clone(), None));
    assert!(f.manager.install_applied(mirrored, None));
    f.controller.apply(&request(&f.snapshot), ":1.20", 1000);
    assert!(!f.controller.preview_token().is_empty());
    f.controller.revert(&f.controller.preview_token(), ":1.20");
    assert_eq!(
        f.delegate.calls.borrow().last().unwrap().0.primary,
        id("internal")
    );
    assert_eq!(f.manager.applied().unwrap().logical_displays.len(), 1);
}
#[test]
fn source_color_preview_rolls_back_both_destinations_and_legacy_layout_inherits_color() {
    let f = Fixture::new();
    let mut both = request(&f.snapshot);
    both.displays[0].color = Some(OutputColorSettings {
        hdr: false,
        reference_white: 105,
    });
    both.displays[1].color = Some(OutputColorSettings {
        hdr: true,
        reference_white: 240,
    });
    f.controller.apply(&both, "settings", 1000);
    let state = f.controller.current_request().unwrap();
    assert_eq!(state.displays[0].color, both.displays[0].color);
    assert_eq!(state.displays[1].color, both.displays[1].color);
    f.controller.owner_disconnected("settings");
    let state = f.controller.current_request().unwrap();
    assert_eq!(
        state.displays[0].color,
        Some(OutputColorSettings::default())
    );
    assert_eq!(
        state.displays[1].color,
        Some(OutputColorSettings::default())
    );
    both.base.applied_revision = f.manager.applied().unwrap().revision;
    f.controller.apply(&both, "settings", 1000);
    f.controller
        .confirm(&f.controller.preview_token(), "settings");
    let mut old = request(&f.snapshot);
    old.base.applied_revision = f.manager.applied().unwrap().revision;
    f.controller.apply(&old, "legacy", 1000);
    let state = f.controller.current_request().unwrap();
    assert_eq!(state.displays[0].color, both.displays[0].color);
    assert_eq!(state.displays[1].color, both.displays[1].color);
}
#[test]
fn source_rejects_out_of_range_white_before_native_work() {
    let f = Fixture::new();
    for white in [0, 79, 401, 10000] {
        let mut req = request(&f.snapshot);
        req.displays[0].color = Some(OutputColorSettings {
            hdr: true,
            reference_white: white,
        });
        f.controller.apply(&req, "settings", 1000);
    }
    assert!(f.delegate.calls.borrow().is_empty());
}
#[test]
fn source_immediate_persistence_failure_restores_previous_configuration() {
    let f = Fixture::new();
    let controller = DisplayConfigurationController::new(
        f.main.event_loop(),
        f.manager.clone(),
        f.delegate.clone(),
        DisplayPreferences::new(f.directory.clone()),
    );
    let failed = Rc::new(Cell::new(false));
    let _sub = controller.operation_finished.connect({
        let failed = failed.clone();
        move |(_, result)| {
            if !result.succeeded && result.error.code == DisplayErrorCode::PersistenceFailed {
                failed.set(true);
            }
        }
    });
    controller.apply(&request(&f.snapshot), ":1.20", 0);
    assert!(failed.get() && controller.preview_token().is_empty());
    assert_eq!(f.manager.primary_display().unwrap().id, id("internal"));
    assert_eq!(f.delegate.calls.borrow().len(), 4);
}
#[test]
fn source_deliberate_global_display_power_reaches_delegate_unchanged() {
    let f = Fixture::new();
    let completed = Rc::new(RefCell::new(None));
    let _sub = f.controller.operation_finished.connect({
        let completed = completed.clone();
        move |result| {
            completed.replace(Some(result));
        }
    });
    let token = f.controller.set_power(&[], PowerState::Off);
    assert_eq!(*f.delegate.power.borrow(), vec![(vec![], PowerState::Off)]);
    assert_eq!(completed.borrow().as_ref().unwrap().0, token);
    assert!(completed.borrow().as_ref().unwrap().1.succeeded);
    f.controller.set_topology_pending(true);
    assert!(!f.controller.can_change_output_color_mode());
    f.controller.set_power(&[], PowerState::On);
    assert_eq!(f.delegate.power.borrow().len(), 1);
    assert_eq!(
        completed.borrow().as_ref().unwrap().1.error.code,
        DisplayErrorCode::Busy
    );
}

#[test]
fn lifecycle_preview_revert_captures_a_new_operation_and_stale_revert_stays_failed() {
    use lawn_compositor::{
        display::callback_native_display_delegate::CallbackNativeDisplayDelegate,
        session::{session_controller::SessionController, session_state::SessionState},
    };
    for stale_after_revert in [false, true] {
        let f = Fixture::new();
        let session = SessionController::new(None, None, SessionState::Active);
        let calls = Rc::new(RefCell::new(vec![]));
        let native = CallbackNativeDisplayDelegate::new(
            f.main.event_loop(),
            f.snapshot.clone(),
            Some(&session),
            Some(Rc::new({
                let calls = calls.clone();
                move |_, mode, _| {
                    calls.borrow_mut().push(mode);
                    ConfigurationResult {
                        succeeded: true,
                        ..Default::default()
                    }
                }
            })),
            None,
        );
        let c = DisplayConfigurationController::new(
            f.main.event_loop(),
            f.manager.clone(),
            native,
            DisplayPreferences::new(f.path()),
        );
        let result = Rc::new(RefCell::new(None));
        let _sub = c.operation_finished.connect({
            let result = result.clone();
            move |(_, r)| {
                result.replace(Some(r));
            }
        });
        c.apply(&request(&f.snapshot), "owner", 5_000);
        f.wait(|| !c.busy());
        assert!(result.take().unwrap().succeeded);
        let preview = c.preview_token();
        assert!(!preview.is_empty() && !f.path().exists());
        assert_eq!(f.manager.applied().unwrap().revision, 8);
        session.set_sleeping(true);
        c.revert(&preview, "owner");
        if stale_after_revert {
            session.set_sleeping(false);
        }
        f.wait(|| !c.busy());
        let receipt = result.take().unwrap();
        if stale_after_revert {
            assert_eq!(receipt.error.code, DisplayErrorCode::RevertFailed);
            assert_eq!(calls.borrow().len(), 2);
            assert_eq!(f.manager.applied().unwrap().revision, 8);
        } else {
            assert!(receipt.succeeded);
            assert_eq!(calls.borrow().len(), 4);
            assert_eq!(f.manager.applied().unwrap().revision, 9);
        }
        assert!(c.preview_token().is_empty() && !f.path().exists());
    }
}
