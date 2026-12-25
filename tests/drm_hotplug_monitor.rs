// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/host/drm_display_host_manager_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_compositor::{
    backend::drm::drm_hotplug_monitor::DrmHotplugMonitor, core::main_loop::MainLoop,
};
use std::{
    cell::Cell,
    ffi::OsStr,
    path::Path,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};
fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}
fn run_for(main: &MainLoop, duration: Duration) {
    let end = Instant::now() + duration;
    while Instant::now() < end {
        main.event_loop().dispatch().unwrap();
        thread::sleep(ms(1));
    }
}
fn wait(main: &MainLoop, duration: Duration, condition: impl Fn() -> bool) {
    let end = Instant::now() + duration;
    while !condition() {
        main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < end);
        thread::sleep(ms(1));
    }
}
fn count(
    signal: &lawn_toolkit::base::signal::Signal<()>,
) -> (Rc<Cell<usize>>, lawn_toolkit::base::signal::Subscription) {
    let count = Rc::new(Cell::new(0));
    let value = count.clone();
    let subscription = signal.connect(move |_| value.set(value.get() + 1));
    (count, subscription)
}
fn notify(monitor: &DrmHotplugMonitor, node: Option<&str>, property: Option<&str>) {
    monitor.notify_for_test(node.map(Path::new), property.map(OsStr::new));
}
#[test]
fn source_coalesces_event_burst() {
    let main = MainLoop::new().unwrap();
    let monitor = DrmHotplugMonitor::new(main.event_loop());
    let (requested, _r) = count(&monitor.reprobe_requested);
    let (invalidated, _i) = count(&monitor.snapshots_invalidated);
    for _ in 0..3 {
        notify(&monitor, None, None);
    }
    assert_eq!(invalidated.get(), 3);
    wait(&main, ms(500), || requested.get() > 0);
    run_for(&main, ms(800));
    assert_eq!(requested.get(), 1);
}
#[test]
fn source_hdcp_change_never_invalidates_or_reprobes() {
    let main = MainLoop::new().unwrap();
    let monitor = DrmHotplugMonitor::new(main.event_loop());
    let resolved = Rc::new(Cell::new(0));
    let value = resolved.clone();
    monitor.set_content_protection_resolver(Some(Rc::new(move |node, property| {
        value.set(value.get() + 1);
        assert_eq!(node, Path::new("/dev/dri/card1"));
        assert_eq!(property, 829);
        true
    })));
    let (requested, _r) = count(&monitor.reprobe_requested);
    let (invalidated, _i) = count(&monitor.snapshots_invalidated);
    notify(&monitor, Some("/dev/dri/card1"), Some("829"));
    run_for(&main, ms(800));
    assert_eq!(resolved.get(), 1);
    assert_eq!(invalidated.get(), 0);
    assert_eq!(requested.get(), 0);
}
#[test]
fn source_unresolved_events_invalidate_and_reprobe() {
    let main = MainLoop::new().unwrap();
    for (node, property, resolves) in [
        (Some("/dev/dri/card1"), None, false),
        (Some("/dev/dri/card1"), Some(""), false),
        (Some("/dev/dri/card1"), Some("not-a-number"), false),
        (Some("/dev/dri/card1"), Some("829junk"), false),
        (Some("/dev/dri/card1"), Some("-1"), false),
        (Some("/dev/dri/card1"), Some("4294967296"), false),
        (Some("/dev/dri/card1"), Some("999"), true),
        (Some("/dev/dri/card9"), Some("829"), true),
        (None, Some("829"), false),
        (Some(""), Some("829"), false),
        (Some("/dev/dri/card1"), Some("+829"), false),
        (Some("/dev/dri/card1"), Some(" 829"), false),
        (Some("/dev/dri/card1"), Some("4294967295"), true),
    ] {
        let monitor = DrmHotplugMonitor::new(main.event_loop());
        let resolved = Rc::new(Cell::new(0));
        let value = resolved.clone();
        monitor.set_content_protection_resolver(Some(Rc::new(move |_, _| {
            value.set(value.get() + 1);
            false
        })));
        let (requested, _r) = count(&monitor.reprobe_requested);
        let (invalidated, _i) = count(&monitor.snapshots_invalidated);
        notify(&monitor, node, property);
        assert_eq!(
            resolved.get(),
            usize::from(resolves),
            "{node:?} {property:?}"
        );
        assert_eq!(invalidated.get(), 1);
        wait(&main, ms(500), || requested.get() == 1);
    }
}
#[test]
fn source_missing_resolver_still_reprobes() {
    let main = MainLoop::new().unwrap();
    let monitor = DrmHotplugMonitor::new(main.event_loop());
    let (requested, _r) = count(&monitor.reprobe_requested);
    notify(&monitor, Some("/dev/dri/card1"), Some("829"));
    wait(&main, ms(500), || requested.get() == 1);
}
#[test]
fn source_hdcp_does_not_cancel_pending_topology() {
    let main = MainLoop::new().unwrap();
    let monitor = DrmHotplugMonitor::new(main.event_loop());
    monitor.set_content_protection_resolver(Some(Rc::new(|_, _| true)));
    let (requested, _r) = count(&monitor.reprobe_requested);
    let (invalidated, _i) = count(&monitor.snapshots_invalidated);
    notify(&monitor, None, None);
    notify(&monitor, Some("/dev/dri/card1"), Some("829"));
    wait(&main, ms(500), || requested.get() == 1);
    assert_eq!(invalidated.get(), 1);
}
#[test]
fn source_continuous_burst_hits_deadline_and_drop_cancels() {
    let main = MainLoop::new().unwrap();
    let monitor = DrmHotplugMonitor::new(main.event_loop());
    let (requested, _r) = count(&monitor.reprobe_requested);
    let start = Instant::now();
    while start.elapsed() < ms(650) {
        notify(&monitor, None, None);
        run_for(&main, ms(50));
        assert_eq!(requested.get(), 0);
    }
    notify(&monitor, None, None);
    run_for(&main, ms(50));
    notify(&monitor, None, None);
    wait(&main, ms(300), || requested.get() == 1);
    assert!(start.elapsed() < ms(1000));
    notify(&monitor, None, None);
    drop(monitor);
    run_for(&main, ms(200));
    assert_eq!(requested.get(), 1);
}
#[test]
fn native_monitor_start_is_idempotent_or_cleans_up_failure() {
    let main = MainLoop::new().unwrap();
    let monitor = DrmHotplugMonitor::new(main.event_loop());
    let started = monitor.start();
    assert_eq!(monitor.is_started(), started);
    let repeated = monitor.start();
    assert_eq!(monitor.is_started(), repeated);
    if started {
        assert!(repeated);
    }
}
