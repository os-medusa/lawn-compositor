// Copyright 2026 The Cutefish Authors
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    backend::headless::headless_backend::HeadlessBackend,
    compositor::{fence_watch::SurfaceDispatcher, output::Output, output_scale::OutputScale},
    core::main_loop::MainLoop,
    display::{display_manager::DisplayManager, display_runtime::initialize_virtual},
    input::{input_manager::InputManager, seat::Seat},
    scene::scene::Scene,
    wm::{
        types::ScreenEdge,
        window::WindowHost,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::geometry::{Point, PointF, Rect, Size};
use std::rc::Rc;

#[test]
fn source_multi_output_work_areas_and_windows_follow_display_identity() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(3840, 1080));
    let compositor =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    let input = InputManager::new(seat.clone(), compositor.clone(), main.event_loop().clone());
    let manager = WindowManager::new(compositor.clone(), main.event_loop().clone(), Some(seat));
    let display = Rc::new(DisplayManager::default());
    let backend = HeadlessBackend::new(compositor.clone(), main.event_loop(), 2);
    let mut primary = Output::default();
    let extra = backend.create_outputs(&mut primary);
    let mut models = vec![primary];
    models.extend(extra);
    models[1].position = Point::new(1920, 0);
    compositor
        .mutate(|tree| {
            manager.set_display_manager(tree, Some(&display));
            manager.set_output_bounds(tree, Rect::new(0, 0, 3840, 1080));
            assert!(initialize_virtual(
                &display,
                &mut models,
                "wm-display-test",
                &[],
                tree,
                &input
            ));
            manager.set_exclusive_zone(tree, 1, ScreenEdge::Left, 20, "", false);
            manager.set_exclusive_zone(tree, 2, ScreenEdge::Top, 40, "Cutefish-2", false);
            input.warp_pointer(tree, PointF::new(2200., 200.));
        })
        .unwrap();
    assert_eq!(manager.output_bounds(), Rect::new(0, 0, 3840, 1080));
    assert_eq!(
        manager.output_for_new_window(),
        Rect::new(1920, 0, 1920, 1080)
    );
    assert_eq!(manager.output_areas().len(), 2);
    assert_eq!(
        manager.work_area_for_output(Rect::new(0, 0, 1920, 1080)),
        Rect::new(20, 0, 1900, 1080)
    );
    assert_eq!(
        manager.resting_work_area_for_output(Rect::new(1920, 0, 1920, 1080)),
        Rect::new(1920, 40, 1920, 1040)
    );
    assert_eq!(manager.work_area(), Rect::new(20, 0, 1900, 1080));
    let w = compositor
        .mutate(|tree| {
            let surface = tree.create_surface();
            let w = manager
                .create_window(
                    tree,
                    Some(surface),
                    WindowInit {
                        requested_size: Size::new(300, 200),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(w.bounds().x() >= 1920);
            w.set_bounds(tree, Rect::new(2100, 100, 300, 200));
            w.state().set_restore_bounds(Rect::new(2200, 150, 400, 300));
            w.activate(tree);
            w
        })
        .unwrap();
    assert_eq!(
        manager.output_bounds_for(&w),
        Rect::new(1920, 0, 1920, 1080)
    );
    assert_eq!(
        manager.work_area_for(&w, None),
        Rect::new(1920, 40, 1920, 1040)
    );

    let plain = compositor
        .mutate(|tree| {
            let id = tree.create_surface();
            let plain = manager
                .create_window(
                    tree,
                    Some(id),
                    WindowInit {
                        requested_size: Size::new(200, 160),
                        output: Rect::new(1920, 0, 1920, 1080),
                        ..Default::default()
                    },
                )
                .unwrap();
            plain.set_bounds(tree, Rect::new(2000, 120, 200, 160));
            w.activate(tree);
            plain
        })
        .unwrap();
    let mut applied = display.applied().unwrap();
    let a = applied.logical_displays[0].id.clone();
    let b = applied.logical_displays[1].id.clone();
    applied.revision += 1;
    applied.logical_displays[0].bounds.move_left(1920);
    applied.logical_displays[0].work_area = applied.logical_displays[0].bounds;
    applied.logical_displays[1].bounds.move_left(0);
    applied.logical_displays[1].work_area = applied.logical_displays[1].bounds;
    applied.placements[0].edge = lawn_compositor::display::display_types::LayoutEdge::Left;
    assert!(display.install_applied(applied, None));
    // Same connector identity and dimensions: translate relative position,
    // including the saved normal-state restore rectangle.
    assert_eq!(plain.bounds(), Rect::new(80, 120, 200, 160));
    // The source WorkAreaChanged normal-state handler uses a saved restore
    // rectangle when present, after both rectangles have followed.
    assert_eq!(w.bounds(), Rect::new(280, 150, 400, 300));
    assert_eq!(w.state().restore_bounds(), Rect::new(280, 150, 400, 300));
    assert_eq!(
        manager.work_area_for(&w, None),
        Rect::new(0, 40, 1920, 1040)
    );
    assert_eq!(manager.output_for_new_window(), Rect::new(0, 0, 1920, 1080));

    // Explicit native output name wins over geometry for fullscreen.
    manager.set_window_output(&w, "Cutefish-1".into());
    assert_eq!(
        manager.output_bounds_for(&w),
        Rect::new(1920, 0, 1920, 1080)
    );
    manager.clear_window_output(&w);
    assert_eq!(manager.output_bounds_for(&w), Rect::new(0, 0, 1920, 1080));

    // Remove B and shrink the surviving A; follow source proportional
    // relocation into the new primary, with the original minimum size policy.
    let mut applied = display.applied().unwrap();
    applied.revision += 1;
    applied.logical_displays.retain(|logical| logical.id == a);
    assert!(
        applied
            .logical_displays
            .iter()
            .all(|logical| logical.id != b)
    );
    applied.logical_displays[0].bounds = Rect::new(0, 0, 960, 540);
    applied.logical_displays[0].work_area = applied.logical_displays[0].bounds;
    applied.logical_displays[0].scale = OutputScale::from_numerator(240).unwrap();
    applied.placements.clear();
    assert!(display.install_applied(applied, None));
    assert_eq!(plain.bounds(), Rect::new(40, 60, 200, 160));
    assert_eq!(w.bounds(), Rect::new(140, 75, 400, 300));
    assert_eq!(w.state().restore_bounds(), Rect::new(140, 75, 400, 300));
    assert_eq!(manager.output_bounds(), Rect::new(0, 0, 960, 540));
    assert_eq!(manager.output_areas()[0].scale, 2.0);

    // Removing every applied output must not resurrect the old synthetic
    // geometry, and reconnecting must restore real output identity.
    let mut last = display.applied().unwrap();
    display.clear_applied(last.topology_generation);
    assert!(manager.output_areas().is_empty());
    assert!(manager.output_bounds().is_empty());
    assert!(manager.work_area().is_empty());
    assert!(manager.output_for_new_window().is_empty());
    assert!(manager.output_bounds_for(&w).is_empty());
    last.revision += 1;
    assert!(display.install_applied(last, None));
    assert_eq!(manager.output_bounds(), Rect::new(0, 0, 960, 540));
    assert_eq!(manager.output_areas().len(), 1);
}

#[test]
fn remembered_window_placement_follows_the_monitor_not_its_old_coordinates() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(3840, 1080));
    let compositor =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    let input = InputManager::new(seat.clone(), compositor.clone(), main.event_loop().clone());
    let manager = WindowManager::new(compositor.clone(), main.event_loop().clone(), Some(seat));
    let display = Rc::new(DisplayManager::default());
    let backend = HeadlessBackend::new(compositor.clone(), main.event_loop(), 2);
    let mut primary = Output::default();
    let extra = backend.create_outputs(&mut primary);
    let mut models = vec![primary];
    models.extend(extra);
    models[1].position = Point::new(1920, 0);
    let left = Rect::new(0, 0, 1920, 1080);
    let right = Rect::new(1920, 0, 1920, 1080);
    let open = |tree: &mut lawn_compositor::compositor::sub_surface::SurfaceHierarchy,
                restore_id: &str,
                output: Rect| {
        let surface = tree.create_surface();
        tree.surface_mut(surface)
            .unwrap()
            .set_restore_id(restore_id.into());
        manager
            .create_window(
                tree,
                Some(surface),
                WindowInit {
                    application_id: "placement-test".into(),
                    requested_size: Size::new(300, 200),
                    position_managed: true,
                    output,
                    ..Default::default()
                },
            )
            .unwrap()
    };
    compositor
        .mutate(|tree| {
            manager.set_display_manager(tree, Some(&display));
            manager.set_output_bounds(tree, Rect::new(0, 0, 3840, 1080));
            assert!(initialize_virtual(
                &display,
                &mut models,
                "wm-remember-display",
                &[],
                tree,
                &input
            ));
            for restore_id in ["swap", "disconnected"] {
                let window = open(tree, restore_id, right);
                window.set_bounds(tree, Rect::new(2100, 100, 300, 200));
                manager.destroy_window(tree, &window);
            }
        })
        .unwrap();

    // Swap two same-size outputs. The old geometry is now taken by another
    // monitor. Reopening must find the original connector and translate.
    let mut applied = display.applied().unwrap();
    let original = applied.logical_displays[1].id.clone();
    applied.revision += 1;
    applied.logical_displays[0].bounds = right;
    applied.logical_displays[0].work_area = right;
    applied.logical_displays[1].bounds = left;
    applied.logical_displays[1].work_area = left;
    applied.placements[0].edge = lawn_compositor::display::display_types::LayoutEdge::Left;
    assert!(display.install_applied(applied, None));
    compositor
        .mutate(|tree| {
            let window = open(tree, "swap", right);
            assert_eq!(window.bounds(), Rect::new(180, 100, 300, 200));
            manager.destroy_window(tree, &window);
        })
        .unwrap();

    // Remove the original connector but keep its old coordinates occupied.
    // The record must not override ordinary placement on the remaining output.
    let mut applied = display.applied().unwrap();
    applied.revision += 1;
    applied.logical_displays.retain(|l| l.id != original);
    applied.placements.clear();
    assert!(display.install_applied(applied, None));
    compositor
        .mutate(|tree| {
            let baseline = open(tree, "unremembered", right);
            let expected = baseline.bounds();
            manager.destroy_window(tree, &baseline);
            let window = open(tree, "disconnected", right);
            assert_eq!(window.bounds(), expected);
            assert_ne!(window.bounds(), Rect::new(2100, 100, 300, 200));
        })
        .unwrap();
}
