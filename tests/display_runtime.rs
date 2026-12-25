// Copyright 2026 The Cutefish Authors
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    backend::headless::headless_backend::HeadlessBackend,
    compositor::{fence_watch::SurfaceDispatcher, output::Output, output_scale::OutputScale},
    core::main_loop::MainLoop,
    display::{
        display_identity::DisplayIdentity,
        display_manager::DisplayManager,
        display_runtime::{discover_virtual, initialize_virtual},
        display_types::{DisplayCapability, DisplayConnectionType, LayoutEdge},
    },
    input::{input_manager::InputManager, seat::Seat},
};
use lawn_toolkit::base::geometry::{Point, Rect, Size};

#[test]
fn source_virtual_discovery_modes_and_stable_identity() {
    let main = MainLoop::new().unwrap();
    let backend = HeadlessBackend::new(
        SurfaceDispatcher::new(main.event_loop().clone()),
        main.event_loop(),
        2,
    );
    let mut primary = Output::default();
    let extra = backend.create_outputs(&mut primary);
    let mut models = vec![primary];
    models.extend(extra);
    let mut identity = DisplayIdentity::default();
    let first = discover_virtual(&mut models, "headless-instance", 1, &mut identity);
    assert!(first.is_valid());
    assert_eq!(first.seat_id, "seat0");
    for (index, display) in first.displays.iter().enumerate() {
        assert_eq!(display.session_id.value(), models[index].display_id);
        assert_eq!(
            display.persistent_key,
            format!("virtual:virtual/Cutefish-{}", index + 1)
        );
        assert_eq!(
            display.path_topology,
            ["Cutefish", &(index + 1).to_string()]
        );
        assert_eq!(display.device_path, "virtual");
        assert_eq!(display.connection_type, DisplayConnectionType::Virtual);
        assert_eq!(display.capabilities.to_int(), 15);
        assert!(
            !display
                .capabilities
                .test_flag(DisplayCapability::ColorTransform)
        );
        let mode = display.current_mode.as_ref().unwrap();
        assert_eq!(mode.pixel_clock_khz, 124416);
        assert_eq!(mode.name, "1920x1080@60000");
        assert!(mode.preferred);
        assert_eq!(display.native_mode.as_ref(), Some(mode));
        assert_eq!(display.modes[1].name, "1600x900@60000");
        assert_eq!(display.modes[2].name, "1280x720@60000");
        assert!(!display.modes[1].preferred);
    }
    models.reverse();
    let again = discover_virtual(&mut models, "headless-instance", 2, &mut identity);
    assert_eq!(first.displays, again.displays);
    assert_eq!(models[0].display_id, again.displays[1].session_id.value());

    models[0].pixel_size = Size::new(1600, 900);
    let changed = discover_virtual(&mut models, "headless-instance", 3, &mut identity);
    assert_eq!(changed.displays[1].modes.len(), 2);
    assert_eq!(changed.displays[1].session_id, first.displays[1].session_id);
}
#[test]
fn source_initial_virtual_topology_publishes_same_logical_output_views_and_pointer_bounds() {
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let backend = HeadlessBackend::new(dispatcher.clone(), main.event_loop(), 2);
    let mut primary = Output::default();
    let additional = backend.create_outputs(&mut primary);
    let mut models = vec![primary];
    models.extend(additional);
    let scale = OutputScale::from_numerator(180).unwrap();
    for (index, model) in models.iter_mut().enumerate() {
        model.scale = scale;
        model.position = Point::new(index as i32 * 1280, 0);
    }
    let manager = DisplayManager::default();
    let input = InputManager::new(Seat::new(), dispatcher.clone(), main.event_loop().clone());
    assert!(
        dispatcher
            .mutate(|tree| initialize_virtual(
                &manager,
                &mut models,
                "headless-instance",
                &[],
                tree,
                &input,
            ))
            .unwrap()
    );
    let applied = manager.applied().unwrap();
    assert_eq!(applied.revision, 1);
    assert_eq!(applied.topology_generation, 1);
    assert_eq!(applied.logical_displays.len(), 2);
    assert!(applied.logical_displays[0].primary);
    assert!(!applied.logical_displays[1].primary);
    assert_eq!(
        applied.placements[0].display,
        applied.logical_displays[1].id
    );
    assert_eq!(applied.placements[0].parent, applied.logical_displays[0].id);
    assert_eq!(applied.placements[0].edge, LayoutEdge::Right);
    assert_eq!(applied.placements[0].offset, 0);
    let topology = vec![Rect::new(0, 0, 1280, 720), Rect::new(1280, 0, 1280, 720)];
    assert_eq!(input.topology(), topology);
    assert_eq!(input.bounds(), Size::new(2560, 720));
    dispatcher.read(|tree| {
        for (i, view) in tree.output_views().iter().enumerate() {
            assert_eq!(view.id, models[i].display_id);
            assert_eq!(view.bounds, topology[i]);
            assert_eq!(view.scale, scale);
            assert_eq!(applied.logical_displays[i].bounds, view.bounds);
            assert_eq!(applied.logical_displays[i].work_area, view.bounds);
        }
    });
}
