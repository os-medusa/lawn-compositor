// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/display/manager/display_manager_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_compositor::{
    compositor::output_scale::OutputScale,
    display::{display_manager::DisplayManager, display_types::*},
};
use lawn_toolkit::base::geometry::{PointF, Rect, Size};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
fn id(name: &str) -> DisplayId {
    DisplayId::new(name)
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
fn physical(name: &str, size: Size) -> DisplaySnapshot {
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
        ..Default::default()
    }
}
fn logical(name: &str, bounds: Rect, primary: bool) -> LogicalDisplay {
    LogicalDisplay {
        id: id(name),
        destinations: vec![id(name)],
        wayland_name: format!("Cutefish-{name}"),
        bounds,
        work_area: Rect::new(
            bounds.x(),
            bounds.y() + 24,
            bounds.width(),
            bounds.height() - 24,
        ),
        primary,
        ..Default::default()
    }
}
fn hardware(displays: Vec<DisplaySnapshot>) -> HardwareSnapshot {
    HardwareSnapshot {
        compositor_instance_id: "instance".into(),
        seat_id: "seat0".into(),
        topology_generation: 1,
        displays,
    }
}
fn applied(
    revision: u64,
    physical_displays: Vec<DisplaySnapshot>,
    logical_displays: Vec<LogicalDisplay>,
) -> AppliedConfiguration {
    AppliedConfiguration {
        compositor_instance_id: "instance".into(),
        topology_generation: 1,
        revision,
        physical_displays,
        logical_displays,
        ..Default::default()
    }
}
fn near(a: f64, b: f64, tol: f64) {
    assert!((a - b).abs() < tol, "{a} != {b}");
}
#[test]
fn source_manager_publishes_coherent_batches_and_rejects_stale_state() {
    let manager = Rc::new(DisplayManager::default());
    let events = Rc::new(RefCell::new(vec![]));
    let _started = manager.display_change_started.connect({
        let events = events.clone();
        move |_| events.borrow_mut().push("started")
    });
    manager.set_publisher(Some(Rc::new({
        let events = events.clone();
        let weak = Rc::downgrade(&manager);
        move || {
            let manager = weak.upgrade().unwrap();
            assert!(manager.is_publishing());
            let mut error = DisplayError::default();
            assert!(!manager.install_hardware(hardware(vec![]), Some(&mut error)));
            assert_eq!(error.code, DisplayErrorCode::Busy);
            events.borrow_mut().push("publisher");
        }
    })));
    let _changed = manager.displays_changed.connect({
        let events = events.clone();
        let weak = Rc::downgrade(&manager);
        move |(generation, revision)| {
            let manager = weak.upgrade().unwrap();
            assert!(manager.is_publishing());
            assert_eq!(manager.hardware().unwrap().topology_generation, generation);
            assert_eq!(
                manager.applied().map_or(0, |applied| applied.revision),
                revision
            );
            events.borrow_mut().push("changed");
        }
    });
    assert!(manager.install_hardware(
        hardware(vec![
            physical("a", Size::new(100, 100)),
            physical("b", Size::new(120, 80))
        ]),
        None
    ));
    assert!(manager.install_applied(
        applied(
            1,
            vec![],
            vec![
                logical("a", Rect::new(0, 0, 100, 100), true),
                logical("b", Rect::new(100, 20, 120, 80), false)
            ]
        ),
        None
    ));
    assert_eq!(
        *events.borrow(),
        vec![
            "started",
            "publisher",
            "changed",
            "started",
            "publisher",
            "changed"
        ]
    );
    assert_eq!(manager.desktop_bounds(), Rect::new(0, 0, 220, 100));
    assert!(!manager.is_publishing());
    let mut error = DisplayError::default();
    assert!(!manager.install_applied(applied(1, vec![], vec![]), Some(&mut error)));
    assert_eq!(error.code, DisplayErrorCode::StaleConfiguration);
}
#[test]
fn source_manager_selects_displays_across_edges_gaps_and_spanning_windows() {
    let manager = DisplayManager::default();
    assert!(manager.install_hardware(
        hardware(vec![
            physical("a", Size::new(100, 100)),
            physical("b", Size::new(100, 100))
        ]),
        None
    ));
    assert!(manager.install_applied(
        applied(
            1,
            vec![],
            vec![
                logical("a", Rect::new(-100, 0, 100, 100), false),
                logical("b", Rect::new(20, 0, 100, 100), true)
            ]
        ),
        None
    ));
    assert_eq!(
        manager.display_at(PointF::new(-0.001, 20.)).unwrap().id,
        id("a")
    );
    assert_eq!(
        manager.display_at(PointF::new(20., 20.)).unwrap().id,
        id("b")
    );
    assert!(manager.display_at(PointF::new(10., 20.)).is_none());
    assert_eq!(
        manager.nearest_display(PointF::new(18., 20.)).unwrap().id,
        id("b")
    );
    assert_eq!(
        manager
            .display_for_rect(Rect::new(-30, 10, 80, 40))
            .unwrap()
            .id,
        id("b")
    );
    assert_eq!(manager.primary_display().unwrap().id, id("b"));
}
#[test]
fn source_manager_builds_shared_transform_from_logical_and_physical_state() {
    let manager = DisplayManager::default();
    let output = physical("a", Size::new(1920, 1080));
    assert!(manager.install_hardware(hardware(vec![output.clone()]), None));
    let mut logical = logical("a", Rect::new(-720, 40, 720, 1280), true);
    logical.scale = OutputScale::from_numerator(180).unwrap();
    logical.rotation = DisplayRotation::Rotate90;
    logical.work_area = logical.bounds;
    assert!(manager.install_applied(applied(1, vec![output], vec![logical.clone()]), None));
    let transform = manager.transform_for(&id("a")).unwrap();
    assert_eq!(transform.logical_bounds(), logical.bounds);
    let point = PointF::new(-500., 400.);
    let roundtrip = transform.native_to_global(transform.global_to_native(point));
    near(roundtrip.x, point.x, 0.001);
    near(roundtrip.y, point.y, 0.001);
}
#[test]
fn source_touchscreen_follows_internal_panel() {
    let manager = DisplayManager::default();
    let external = physical("a", Size::new(1920, 1080));
    let mut panel = physical("e", Size::new(2160, 1440));
    panel.connection_type = DisplayConnectionType::Internal;
    assert!(manager.install_hardware(hardware(vec![external.clone(), panel.clone()]), None));
    let primary = logical("a", Rect::new(0, 0, 1920, 1080), true);
    let mut internal = logical("e", Rect::new(1920, 0, 1440, 960), false);
    internal.scale = OutputScale::from_numerator(180).unwrap();
    assert!(manager.install_applied(
        applied(
            1,
            vec![external.clone(), panel.clone()],
            vec![primary.clone(), internal.clone()]
        ),
        None
    ));
    let corner = manager.touchscreen_to_global(PointF::new(0., 0.)).unwrap();
    near(corner.x, 1920., 0.01);
    near(corner.y, 0., 0.01);
    let middle = manager
        .touchscreen_to_global(PointF::new(0.5, 0.5))
        .unwrap();
    near(middle.x, 2640., 0.01);
    near(middle.y, 480., 0.01);
    assert!(manager.touchscreen_to_global(PointF::new(1., 1.)).is_some());
    internal.rotation = DisplayRotation::Rotate90;
    internal.bounds = Rect::new(1920, 0, 960, 1440);
    internal.work_area = internal.bounds;
    assert!(manager.install_applied(
        applied(
            2,
            vec![external.clone(), panel.clone()],
            vec![primary.clone(), internal.clone()]
        ),
        None
    ));
    let transform = manager.mapping_for(&id("e")).unwrap().transform();
    for normal in [PointF::new(0.1, 0.2), PointF::new(0.8, 0.3)] {
        let global = manager.touchscreen_to_global(normal).unwrap();
        assert!(internal.bounds.contains(global.to_point()));
        let native = transform.logical_to_native(global);
        near(native.x, normal.x * 2160., 0.5);
        near(native.y, normal.y * 1440., 0.5);
    }
    panel.connection_type = DisplayConnectionType::External;
    internal.rotation = DisplayRotation::Normal;
    internal.bounds = Rect::new(1920, 0, 1440, 960);
    internal.work_area = internal.bounds;
    assert!(manager.install_applied(
        applied(3, vec![external, panel], vec![primary, internal]),
        None
    ));
    let on_primary = manager
        .touchscreen_to_global(PointF::new(0.5, 0.5))
        .unwrap();
    near(on_primary.x, 960., 0.01);
    near(on_primary.y, 540., 0.01);
}
#[test]
fn source_touchscreen_follows_panel_fitter() {
    let manager = DisplayManager::default();
    let mut panel = physical("e", Size::new(2160, 1440));
    panel.connection_type = DisplayConnectionType::Internal;
    panel.modes.push(mode(Size::new(1920, 1080)));
    panel.modes.push(mode(Size::new(1600, 1200)));
    panel.native_mode = Some(panel.modes[0].clone());
    panel.current_mode = Some(panel.modes[1].clone());
    assert!(manager.install_hardware(hardware(vec![panel.clone()]), None));
    let mut internal = logical("e", Rect::new(0, 0, 1920, 1080), true);
    assert!(manager.install_applied(
        applied(1, vec![panel.clone()], vec![internal.clone()]),
        None
    ));
    let middle = manager
        .touchscreen_to_global(PointF::new(0.5, 0.5))
        .unwrap();
    near(middle.x, 960., 0.01);
    near(middle.y, 540., 0.01);
    let near_bottom = manager
        .touchscreen_to_global(PointF::new(0.25, (112.5 + 1215. * 0.9) / 1440.))
        .unwrap();
    near(near_bottom.x, 480., 0.01);
    near(near_bottom.y, 972., 0.01);
    near(
        manager
            .touchscreen_to_global(PointF::new(0.5, 0.02))
            .unwrap()
            .y,
        0.,
        0.01,
    );
    panel.current_mode = Some(panel.modes[2].clone());
    internal.bounds = Rect::new(0, 0, 1600, 1200);
    internal.work_area = internal.bounds;
    assert!(manager.install_applied(applied(2, vec![panel], vec![internal]), None));
    let left = manager
        .touchscreen_to_global(PointF::new((120. + 1920. * 0.1) / 2160., 0.5))
        .unwrap();
    near(left.x, 160., 0.01);
    near(left.y, 600., 0.01);
}
#[test]
fn source_mirror_mapping_and_generation_change_retire_applied_state() {
    let manager = DisplayManager::default();
    let a = physical("a", Size::new(1600, 900));
    let b = physical("b", Size::new(1920, 1200));
    let mut snapshot = hardware(vec![a.clone(), b.clone()]);
    assert!(manager.install_hardware(snapshot.clone(), None));
    let mut mirror = logical("a", Rect::new(0, 0, 1600, 900), true);
    mirror.destinations.push(id("b"));
    assert!(manager.install_applied(applied(1, vec![a, b], vec![mirror]), None));
    let mapping = manager.mapping_for(&id("b")).unwrap();
    assert_eq!(mapping.native_content, Rect::new(0, 60, 1920, 1080));
    near(mapping.render_scale, 1.2, 1e-6);
    assert!(
        mapping
            .transform()
            .native_to_logical(PointF::new(10., 20.))
            .is_none()
    );
    let generation = Rc::new(Cell::new(0));
    let _sub = manager.displays_changed.connect({
        let generation = generation.clone();
        move |(generation_id, _)| generation.set(generation_id)
    });
    snapshot.topology_generation = 2;
    assert!(manager.install_hardware(snapshot, None));
    assert!(manager.applied().is_none());
    assert_eq!(generation.get(), 2);
}

#[test]
fn source_native_input_uses_published_display_manager_for_pointer_and_internal_touch() {
    use lawn_compositor::{
        compositor::fence_watch::SurfaceDispatcher,
        core::main_loop::MainLoop,
        input::{
            event_sink::EventSink,
            input_manager::{DisplayInput, InputManager},
            seat::Seat,
            types::Timestamp,
        },
    };
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let input = InputManager::new(Seat::new(), dispatcher.clone(), main.event_loop().clone());
    let manager = Rc::new(DisplayManager::default());
    let display: Rc<dyn DisplayInput> = manager.clone();
    input.set_display_manager(Some(&display));
    let a = physical("a", Size::new(1920, 1080));
    let mut panel = physical("e", Size::new(2160, 1440));
    panel.connection_type = DisplayConnectionType::Internal;
    let primary = logical("a", Rect::new(0, 0, 1920, 1080), true);
    let mut internal = logical("e", Rect::new(1920, 0, 1440, 960), false);
    internal.scale = OutputScale::from_numerator(180).unwrap();
    assert!(manager.install_hardware(hardware(vec![a.clone(), panel.clone()]), None));
    assert!(manager.install_applied(
        applied(
            1,
            vec![a.clone(), panel.clone()],
            vec![primary.clone(), internal.clone()]
        ),
        None
    ));
    #[derive(Default)]
    struct Recorder(RefCell<Vec<PointF>>);
    impl EventSink for Recorder {
        fn on_touch_down(&self, _: Timestamp, _: i32, location: PointF) -> bool {
            self.0.borrow_mut().push(location);
            true
        }
    }
    let recorder = Rc::new(Recorder::default());
    let sink: Rc<dyn EventSink> = recorder.clone();
    input.set_event_sink(Some(&sink));
    dispatcher
        .mutate(|t| {
            input.set_topology(t, &[primary.bounds, internal.bounds], primary.bounds);
            input.on_pointer_motion_normalized(t, 1, PointF::new(0.25, 0.5));
            assert_eq!(input.pointer_position(), PointF::new(840., 540.));
            input.on_touch_down(t, 2, 1, PointF::new(0.5, 0.5));
        })
        .unwrap();
    let points = recorder.0.borrow();
    assert_eq!(points.len(), 1);
    near(points[0].x, 2640., 0.01);
    near(points[0].y, 480., 0.01);
    drop(points);
    let old = input.pointer_position();
    manager.set_publisher(Some(Rc::new({
        let input = input.clone();
        let dispatcher = dispatcher.clone();
        move || {
            dispatcher
                .mutate(|t| input.on_pointer_motion_normalized(t, 3, PointF::new(0.7, 0.2)))
                .unwrap();
        }
    })));
    assert!(manager.install_applied(applied(2, vec![a, panel], vec![primary, internal]), None));
    assert_eq!(input.pointer_position(), old); // publication blocks normalized input
}
