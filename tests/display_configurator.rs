// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/display/manager/configure_displays_task_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_compositor::{
    core::main_loop::MainLoop,
    display::{
        callback_native_display_delegate::CallbackNativeDisplayDelegate,
        display_configurator::DisplayConfigurator, display_types::*, native_display_delegate::*,
    },
};
use lawn_toolkit::base::geometry::Size;
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    thread,
    time::{Duration, Instant},
};
fn hardware() -> HardwareSnapshot {
    let mode = |size: Size| DisplayMode {
        pixel_size: size,
        refresh_millihz: 60000,
        pixel_clock_khz: 148500,
        horizontal_total: size.width + 100,
        vertical_total: size.height + 50,
        name: "mode".into(),
        ..Default::default()
    };
    HardwareSnapshot {
        compositor_instance_id: "instance".into(),
        seat_id: "seat0".into(),
        topology_generation: 3,
        displays: vec![DisplaySnapshot {
            session_id: DisplayId::new("panel"),
            persistent_key: "edid-panel".into(),
            port_key: "port-panel".into(),
            connector_name: "eDP-1".into(),
            device_path: "/dev/dri/card0".into(),
            physical_size_mm: Size::new(300, 200),
            modes: vec![mode(Size::new(1920, 1080)), mode(Size::new(1280, 720))],
            ..Default::default()
        }],
    }
}
fn configuration(hardware: &HardwareSnapshot) -> DisplayConfiguration {
    let panel = hardware.displays[0].session_id.clone();
    DisplayConfiguration {
        base: DisplayConfigurationBase {
            compositor_instance_id: hardware.compositor_instance_id.clone(),
            topology_generation: hardware.topology_generation,
            applied_revision: 7,
        },
        primary: panel.clone(),
        displays: vec![DisplayRequest {
            display: panel,
            mode: hardware.displays[0].modes[0].clone(),
            ..Default::default()
        }],
        ..Default::default()
    }
}
fn wait(main: &MainLoop, condition: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !condition() {
        main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < end);
        thread::sleep(Duration::from_millis(1));
    }
}
fn record(result: &Rc<RefCell<Option<ConfigurationResult>>>) -> ConfigureCallback {
    let result = result.clone();
    Box::new(move |value| {
        result.replace(Some(value));
    })
}
#[test]
fn source_test_commit_order_busy_and_native_power_contract() {
    let main = MainLoop::new().unwrap();
    let hardware = hardware();
    let request = configuration(&hardware);
    let calls = Rc::new(RefCell::new(vec![]));
    let power_calls = Rc::new(RefCell::new(vec![]));
    let native = CallbackNativeDisplayDelegate::new(
        main.event_loop(),
        hardware.clone(),
        None,
        Some(Rc::new({
            let calls = calls.clone();
            move |request, mode, _| {
                calls.borrow_mut().push((mode, request.clone()));
                ConfigurationResult {
                    succeeded: true,
                    ..Default::default()
                }
            }
        })),
        Some(Rc::new({
            let power_calls = power_calls.clone();
            move |ids, state| {
                power_calls.borrow_mut().push((ids.to_vec(), state));
                ConfigurationResult {
                    succeeded: true,
                    ..Default::default()
                }
            }
        })),
    );
    let control = Rc::new(Cell::new(false));
    native.take_display_control(Box::new({
        let control = control.clone();
        move |value| control.set(value)
    }));
    assert!(control.get());
    let queried = Rc::new(RefCell::new(None));
    native.query_hardware(Box::new({
        let queried = queried.clone();
        move |snapshot, error| {
            assert_eq!(error.code, DisplayErrorCode::None);
            queried.replace(snapshot);
        }
    }));
    assert_eq!(*queried.borrow(), Some(hardware.clone()));
    let configurator = DisplayConfigurator::new(native.clone());
    let tested = Rc::new(RefCell::new(None));
    configurator.test(&hardware, 7, &request, record(&tested));
    assert!(calls.borrow().is_empty());
    let busy = Rc::new(RefCell::new(None));
    configurator.apply(&hardware, 7, &request, record(&busy));
    assert_eq!(
        busy.borrow().as_ref().unwrap().error.code,
        DisplayErrorCode::Busy
    );
    wait(&main, || tested.borrow().is_some());
    assert!(tested.borrow().as_ref().unwrap().succeeded);
    assert_eq!(
        calls.borrow().iter().map(|x| x.0).collect::<Vec<_>>(),
        vec![ConfigureMode::TestOnly]
    );
    let applied = Rc::new(RefCell::new(None));
    configurator.apply(&hardware, 7, &request, record(&applied));
    wait(&main, || applied.borrow().is_some());
    assert!(applied.borrow().as_ref().unwrap().succeeded);
    assert_eq!(
        calls.borrow().iter().map(|x| x.0).collect::<Vec<_>>(),
        vec![
            ConfigureMode::TestOnly,
            ConfigureMode::TestOnly,
            ConfigureMode::Commit
        ]
    );
    assert!(!calls.borrow()[2].1.allow_mode_fallback);
    let power = Rc::new(RefCell::new(None));
    native.set_display_power(
        &[request.primary.clone()],
        PowerState::Suspend,
        record(&power),
    );
    wait(&main, || power.borrow().is_some());
    assert_eq!(
        *power_calls.borrow(),
        vec![(vec![request.primary], PowerState::Suspend)]
    );
}
#[test]
fn source_snapshot_invalidation_during_test_prevents_commit_and_during_commit_reports_stale() {
    let main = MainLoop::new().unwrap();
    let hardware = hardware();
    let request = configuration(&hardware);
    let native_slot: Rc<RefCell<Weak<CallbackNativeDisplayDelegate>>> =
        Rc::new(RefCell::new(Weak::new()));
    let calls = Rc::new(RefCell::new(vec![]));
    let invalidate = Rc::new(Cell::new(Some(ConfigureMode::TestOnly)));
    let native = CallbackNativeDisplayDelegate::new(
        main.event_loop(),
        hardware.clone(),
        None,
        Some(Rc::new({
            let slot = native_slot.clone();
            let calls = calls.clone();
            let invalidate = invalidate.clone();
            move |_, mode, _| {
                calls.borrow_mut().push(mode);
                if invalidate.get() == Some(mode) {
                    slot.borrow().upgrade().unwrap().invalidate_snapshots();
                }
                ConfigurationResult {
                    succeeded: true,
                    ..Default::default()
                }
            }
        })),
        None,
    );
    native_slot.replace(Rc::downgrade(&native));
    let configurator = DisplayConfigurator::new(native.clone());
    let result = Rc::new(RefCell::new(None));
    configurator.apply(&hardware, 7, &request, record(&result));
    wait(&main, || result.borrow().is_some());
    assert_eq!(
        result.borrow().as_ref().unwrap().error.code,
        DisplayErrorCode::StaleConfiguration
    );
    assert_eq!(*calls.borrow(), vec![ConfigureMode::TestOnly]);
    invalidate.set(Some(ConfigureMode::Commit));
    calls.borrow_mut().clear();
    result.borrow_mut().take();
    configurator.apply(&hardware, 7, &request, record(&result));
    wait(&main, || result.borrow().is_some());
    assert_eq!(
        result.borrow().as_ref().unwrap().error.code,
        DisplayErrorCode::StaleConfiguration
    );
    assert_eq!(
        *calls.borrow(),
        vec![ConfigureMode::TestOnly, ConfigureMode::Commit]
    );
    invalidate.set(None);
    calls.borrow_mut().clear();
    result.borrow_mut().take();
    configurator.apply(&hardware, 7, &request, record(&result));
    native.invalidate_snapshots(); // queued test must never reach native handler
    wait(&main, || result.borrow().is_some());
    assert_eq!(
        result.borrow().as_ref().unwrap().error.code,
        DisplayErrorCode::StaleConfiguration
    );
    assert!(calls.borrow().is_empty());
}
#[test]
fn source_native_selected_fallback_must_be_authorized_and_revalidated() {
    let main = MainLoop::new().unwrap();
    let hardware = hardware();
    let mut request = configuration(&hardware);
    let calls = Rc::new(RefCell::new(vec![]));
    let invalid = Rc::new(Cell::new(false));
    let second = hardware.displays[0].modes[1].clone();
    let native = CallbackNativeDisplayDelegate::new(
        main.event_loop(),
        hardware.clone(),
        None,
        Some(Rc::new({
            let calls = calls.clone();
            let invalid = invalid.clone();
            let second = second.clone();
            move |request, mode, _| {
                calls.borrow_mut().push((mode, request.clone()));
                if mode == ConfigureMode::TestOnly {
                    let mut selected = request.clone();
                    selected.displays[0].mode = second.clone();
                    if invalid.get() {
                        selected.displays[0].mode.refresh_millihz = 59940;
                    }
                    ConfigurationResult {
                        succeeded: true,
                        degraded: true,
                        selected: Some(selected),
                        ..Default::default()
                    }
                } else {
                    ConfigurationResult {
                        succeeded: true,
                        ..Default::default()
                    }
                }
            }
        })),
        None,
    );
    let configurator = DisplayConfigurator::new(native);
    let result = Rc::new(RefCell::new(None));
    configurator.apply(&hardware, 7, &request, record(&result));
    wait(&main, || result.borrow().is_some());
    assert_eq!(
        result.borrow().as_ref().unwrap().error.code,
        DisplayErrorCode::TestFailed
    );
    assert_eq!(calls.borrow().len(), 1);
    calls.borrow_mut().clear();
    result.borrow_mut().take();
    request.allow_mode_fallback = true;
    invalid.set(true);
    configurator.apply(&hardware, 7, &request, record(&result));
    wait(&main, || result.borrow().is_some());
    assert_eq!(
        result.borrow().as_ref().unwrap().error.code,
        DisplayErrorCode::TestFailed
    );
    assert_eq!(calls.borrow().len(), 1);
    calls.borrow_mut().clear();
    result.borrow_mut().take();
    invalid.set(false);
    configurator.apply(&hardware, 7, &request, record(&result));
    wait(&main, || result.borrow().is_some());
    let applied = result.borrow();
    let applied = applied.as_ref().unwrap();
    assert!(applied.succeeded && applied.degraded);
    assert_eq!(applied.selected.as_ref().unwrap().displays[0].mode, second);
    assert_eq!(calls.borrow().len(), 2);
    assert!(!calls.borrow()[1].1.allow_mode_fallback);
}
#[test]
fn source_async_delegate_lifetime_and_unsupported_power() {
    let main = MainLoop::new().unwrap();
    let hardware = hardware();
    let request = configuration(&hardware);
    let native =
        CallbackNativeDisplayDelegate::new(main.event_loop(), hardware.clone(), None, None, None);
    let result = Rc::new(RefCell::new(None));
    native.set_display_power(&[request.primary.clone()], PowerState::Off, record(&result));
    wait(&main, || result.borrow().is_some());
    assert_eq!(
        result.borrow().as_ref().unwrap().error.code,
        DisplayErrorCode::UnsupportedProperty
    );
    result.borrow_mut().take();
    native.configure(
        &request,
        ConfigureMode::TestOnly,
        native.begin_configuration(),
        record(&result),
    );
    drop(native);
    for _ in 0..3 {
        main.event_loop().dispatch().unwrap();
    }
    assert!(result.borrow().is_none());
    let native =
        CallbackNativeDisplayDelegate::new(main.event_loop(), hardware.clone(), None, None, None);
    let configurator = DisplayConfigurator::new(native.clone());
    configurator.apply(&hardware, 7, &request, record(&result));
    drop(configurator);
    for _ in 0..3 {
        main.event_loop().dispatch().unwrap();
    }
    assert!(result.borrow().is_none());
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum LifecycleEdge {
    BeforeTest,
    AfterTest,
    AfterCommit,
    RouteOnly,
    None,
}

fn posted_lifecycle_contract(edge: LifecycleEdge) {
    use lawn_compositor::session::{
        session_controller::SessionController, session_state::SessionState,
    };
    let main = MainLoop::new().unwrap();
    let hardware = hardware();
    let request = configuration(&hardware);
    let session = SessionController::new(None, None, SessionState::Active);
    let calls = Rc::new(RefCell::new(Vec::new()));
    let native = CallbackNativeDisplayDelegate::new(
        main.event_loop(),
        hardware.clone(),
        Some(&session),
        Some(Rc::new({
            let calls = calls.clone();
            let session = session.clone();
            let ev = main.event_loop().clone();
            move |_, mode, _| {
                calls.borrow_mut().push(mode);
                if mode == ConfigureMode::TestOnly && edge == LifecycleEdge::AfterTest {
                    let s = session.clone();
                    // Runs after this TEST receipt, before the posted COMMIT.
                    ev.post(move |_| {
                        s.set_sleeping(true);
                        s.set_sleeping(false);
                    });
                }
                if mode == ConfigureMode::Commit && edge == LifecycleEdge::AfterCommit {
                    // The recorded native effect already happened: never rewrite its receipt.
                    session.set_sleeping(true);
                }
                if mode == ConfigureMode::TestOnly && edge == LifecycleEdge::RouteOnly {
                    session.withdraw_route_presentations();
                }
                ConfigurationResult {
                    succeeded: true,
                    ..Default::default()
                }
            }
        })),
        None,
    );
    let configurator = DisplayConfigurator::new(native);
    let result = Rc::new(RefCell::new(None));
    if edge == LifecycleEdge::None {
        session.set_sleeping(true);
    }
    configurator.apply(&hardware, 7, &request, record(&result));
    if edge == LifecycleEdge::BeforeTest {
        session.set_sleeping(true);
        session.set_sleeping(false);
    }
    wait(&main, || result.borrow().is_some());
    let receipt = result.borrow_mut().take().unwrap();
    match edge {
        LifecycleEdge::BeforeTest | LifecycleEdge::AfterTest => {
            assert_eq!(receipt.error.code, DisplayErrorCode::StaleConfiguration);
            assert_eq!(
                calls.borrow().as_slice(),
                if edge == LifecycleEdge::BeforeTest {
                    &[][..]
                } else {
                    &[ConfigureMode::TestOnly][..]
                }
            );
        }
        _ => {
            assert!(receipt.succeeded);
            assert_eq!(
                calls.borrow().as_slice(),
                &[ConfigureMode::TestOnly, ConfigureMode::Commit]
            );
        }
    }
}
#[test]
fn lifecycle_aba_before_posted_test() {
    posted_lifecycle_contract(LifecycleEdge::BeforeTest);
}
#[test]
fn lifecycle_aba_between_successful_test_and_commit() {
    posted_lifecycle_contract(LifecycleEdge::AfterTest);
}
#[test]
fn lifecycle_change_after_accepted_commit_preserves_receipt() {
    posted_lifecycle_contract(LifecycleEdge::AfterCommit);
}
#[test]
fn lifecycle_presentation_only_withdrawal_keeps_commit() {
    posted_lifecycle_contract(LifecycleEdge::RouteOnly);
}
#[test]
fn lifecycle_fresh_request_in_sleeping_phase() {
    posted_lifecycle_contract(LifecycleEdge::None);
}

#[test]
fn callback_delegate_rejects_foreign_missing_or_dropped_lifecycle_owner() {
    use lawn_compositor::session::{
        session_controller::SessionController, session_state::SessionState,
    };
    let main = MainLoop::new().unwrap();
    let hardware = hardware();
    let request = configuration(&hardware);
    let owner = SessionController::new(None, None, SessionState::Active);
    let other = SessionController::new(None, None, SessionState::Active);
    let delegate = |owner| {
        CallbackNativeDisplayDelegate::new(
            main.event_loop(),
            hardware.clone(),
            owner,
            Some(Rc::new(|_, _, _| {
                panic!("foreign/dead operation reached native handler")
            })),
            None,
        )
    };
    let target = delegate(Some(&owner));
    let other_op = delegate(Some(&other)).begin_configuration();
    let missing = delegate(None).begin_configuration();
    let dead = target.begin_configuration();
    for op in [missing, other_op] {
        let result = Rc::new(RefCell::new(None));
        target.configure(&request, ConfigureMode::TestOnly, op, record(&result));
        wait(&main, || result.borrow().is_some());
        assert_eq!(
            result.take().unwrap().error.code,
            DisplayErrorCode::StaleConfiguration
        );
    }
    drop(owner);
    let result = Rc::new(RefCell::new(None));
    target.configure(&request, ConfigureMode::Commit, dead, record(&result));
    wait(&main, || result.borrow().is_some());
    assert_eq!(
        result.take().unwrap().error.code,
        DisplayErrorCode::StaleConfiguration
    );
}
