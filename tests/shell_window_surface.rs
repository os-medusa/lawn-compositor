// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher, shell_buffer::ShellBitmapBuffer, surface::SurfaceBuffer,
    },
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::scene::Scene,
    shell::{shell_data::fishui_glass, shell_window_surface::ShellWindowSurface},
    wm::{
        types::{FocusPolicy, ScreenEdge, WindowRole},
        window_manager::WindowManager,
    },
};
use lawn_toolkit::{
    base::{geometry::Rect, region::Region},
    ui::bitmap::{Bitmap, Format},
};
use std::rc::Rc;
#[test]
fn source_shell_window_native_metadata_buffer_mapping_and_teardown() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    let mut shell = dispatcher
        .mutate(|t| {
            manager.set_output_bounds(t, Rect::new(0, 0, 1440, 960));
            ShellWindowSurface::new(t, dispatcher.clone(), manager.clone(), 91, WindowRole::Dock)
                .unwrap()
        })
        .unwrap();
    let id = shell.surface();
    dispatcher
        .mutate(|t| {
            shell.set_focus_policy(t, FocusPolicy::NoFocus);
            shell.set_geometry(t, Rect::new(5, 866, 1430, 94));
            shell.set_edge_reach(t, 94);
            shell.set_exclusive_zone(t, ScreenEdge::Bottom, 92, false);
            assert_eq!(manager.work_area(), Rect::new(0, 0, 1440, 868));
            let input = Region::from(Rect::new(555, 3, 320, 91));
            shell.set_input_region(t, Some(&input));
            shell.set_background_blur(
                t,
                Rect::new(555, 3, 320, 86),
                28,
                fishui_glass(),
                Default::default(),
            );
            let buffer: Rc<dyn SurfaceBuffer> =
                ShellBitmapBuffer::new(Bitmap::new(1430, 94, Format::Argb32Premultiplied));
            shell.set_buffer(t, buffer, &Region::default());
            shell.show(t);
            assert!(shell.shown());
            let w = shell.window().unwrap();
            assert_eq!(w.role(), WindowRole::Dock);
            assert_eq!(w.focus_policy(), FocusPolicy::NoFocus);
            assert_eq!(w.bounds(), Rect::new(5, 866, 1430, 94));
            assert_eq!(w.edge_reach(), 94);
            assert_eq!(shell.drawn_bounds(), w.bounds());
            assert_eq!(t.surface(id).unwrap().input_region(), Some(&input));
            assert_eq!(t.surface(id).unwrap().background_blur_radius(), 28);
            shell.hide(t);
            assert!(!shell.shown());
            assert!(shell.window().is_none());
            shell.show(t);
            assert!(shell.window().is_some());
        })
        .unwrap();
    drop(shell);
    dispatcher
        .mutate(|t| {
            assert!(t.surface(id).is_none());
            assert!(manager.shell_metadata(id).is_none());
            assert_eq!(manager.work_area(), Rect::new(0, 0, 1440, 960));
        })
        .unwrap();
}
