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

#[test]
fn source_shell_popup_role_grab_reposition_nested_hide_and_parent_teardown() {
    use lawn_compositor::wm::shell_surface::PopupGrabClient;
    use lawn_toolkit::{
        base::geometry::Size,
        ui::{
            geometry::{PointF, RectF},
            popup_placement::{PopupAnchor, PopupPlacement},
        },
    };
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    let placement = |x, y| PopupPlacement {
        anchor_rect: RectF {
            x,
            y,
            width: 1.,
            height: 1.,
        },
        anchor: PopupAnchor::BottomRight,
        gravity: PopupAnchor::BottomRight,
        offset: PointF::default(),
        slide: false,
        flip_x: false,
        flip_y: false,
        resize: false,
    };
    let bitmap = |w, h| -> Rc<dyn SurfaceBuffer> {
        ShellBitmapBuffer::new(Bitmap::new(w, h, Format::Argb32Premultiplied))
    };
    let (mut parent, mut popup, mut nested) = dispatcher
        .mutate(|t| {
            manager.set_output_bounds(t, Rect::new(0, 0, 1000, 800));
            let mut parent = ShellWindowSurface::new(
                t,
                dispatcher.clone(),
                manager.clone(),
                1,
                WindowRole::Normal,
            )
            .unwrap();
            parent.set_geometry(t, Rect::new(100, 100, 300, 200));
            parent.set_buffer(t, bitmap(300, 200), &Region::default());
            parent.show(t);
            let mut popup = ShellWindowSurface::new_popup(
                t,
                &parent,
                2,
                placement(10., 20.),
                Size::new(80, 60),
                true,
            )
            .unwrap();
            assert!(popup.is_popup());
            assert!(manager.shell_metadata(popup.surface()).is_none());
            popup.set_buffer(t, bitmap(80, 60), &Region::default());
            popup.show(t);
            assert_eq!(popup.popup_bounds(), Rect::new(11, 21, 80, 60));
            assert_eq!(
                popup.window().unwrap().bounds(),
                Rect::new(111, 121, 80, 60)
            );
            assert_eq!(popup.shell_surface().grab_client(), PopupGrabClient::Shell);
            assert_eq!(manager.popup_grabs().len(), 1);
            let mut nested = ShellWindowSurface::new_popup(
                t,
                &popup,
                3,
                placement(5., 7.),
                Size::new(44, 30),
                false,
            )
            .unwrap();
            nested.set_buffer(t, bitmap(44, 30), &Region::default());
            nested.show(t);
            assert_eq!(
                nested.window().unwrap().bounds(),
                Rect::new(117, 129, 44, 30)
            );
            popup.set_position(t, lawn_toolkit::base::geometry::Point::new(500, 500));
            popup.set_size(t, Size::new(100, 100));
            popup.set_dialog(t, true);
            assert_eq!(popup.popup_bounds(), Rect::new(11, 21, 80, 60));
            assert_eq!(
                popup.place(t, placement(30., 40.), Size::new(80, 60)),
                Some(Rect::new(31, 41, 80, 60))
            );
            assert_eq!(
                popup.window().unwrap().bounds(),
                Rect::new(131, 141, 80, 60)
            );
            assert_eq!(
                nested.window().unwrap().bounds(),
                Rect::new(137, 149, 44, 30)
            );
            popup.set_accepts_input(t, false);
            assert_eq!(
                t.surface(popup.surface()).unwrap().input_region(),
                Some(&Region::default())
            );
            popup.set_accepts_input(t, true);
            assert!(t.surface(popup.surface()).unwrap().input_region().is_none());
            assert_eq!(manager.popup_grabs().len(), 1);
            (parent, popup, nested)
        })
        .unwrap();
    dispatcher
        .mutate(|t| {
            parent.hide(t);
            assert!(!popup.shown() && !nested.shown());
            assert!(popup.window().is_none() && nested.window().is_none());
            assert!(t.surface(popup.surface()).unwrap().buffer().is_none());
            assert!(t.surface(nested.surface()).unwrap().buffer().is_none());
            assert!(manager.popup_grabs().is_empty());
            parent.show(t);
            popup.show(t);
            nested.show(t);
            assert!(popup.window().is_some() && nested.window().is_some());
        })
        .unwrap();
    drop(parent);
    dispatcher
        .mutate(|t| {
            assert!(!popup.shown() && !nested.shown());
            popup.show(t);
            assert!(!popup.shown());
            assert!(
                popup
                    .place(t, placement(0., 0.), Size::new(80, 60))
                    .is_none()
            );
            assert!(manager.popup_grabs().is_empty());
            assert!(nested.window().is_none());
        })
        .unwrap();
}
