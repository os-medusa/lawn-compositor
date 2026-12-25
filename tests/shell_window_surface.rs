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
            // Bounds are source logical geometry throughout the entry slide;
            // drawn_bounds includes its actual presentation offset.
            manager.dock_layout().advance(t, 1000.);
            manager.dock_layout().advance(
                t,
                1000. + f64::from(lawn_compositor::wm::dock_layout_manager::SLIDE_DURATION_MS),
            );
            assert_eq!(
                w.presentation_offset(),
                lawn_toolkit::base::geometry::Point::default()
            );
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

#[test]
fn source_shell_embedded_window_geometry_scale_and_activation_observation() {
    use lawn_compositor::compositor::output_scale::OutputScale;
    use lawn_toolkit::ui::{
        embedded_window::EmbeddedWindow,
        geometry::{PointF, RectF, SizeF},
        popup_placement::{PopupAnchor, PopupPlacement},
    };
    use std::cell::RefCell;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    let (mut parent, mut popup, borrowed) = dispatcher
        .mutate(|t| {
            manager.set_output_bounds(t, Rect::new(0, 0, 800, 600));
            manager.set_output_scale(t, OutputScale::from_numerator(180).unwrap());
            let mut parent = ShellWindowSurface::new(
                t,
                dispatcher.clone(),
                manager.clone(),
                10,
                WindowRole::Normal,
            )
            .unwrap();
            parent.set_output(t, "unknown-output-falls-back-to-first".into());
            parent.set_geometry(t, Rect::new(100, 100, 200, 100));
            assert_eq!(
                parent.embedded_window().borrow().size(),
                SizeF {
                    width: 200.,
                    height: 100.
                }
            );
            assert_eq!(parent.embedded_window().borrow().scale(), 1.5);
            assert_eq!(parent.embedded_window().borrow().pixel_width(), 300);
            assert_eq!(parent.embedded_window().borrow().pixel_height(), 150);
            let buf: Rc<dyn SurfaceBuffer> =
                ShellBitmapBuffer::new(Bitmap::new(300, 150, Format::Argb32Premultiplied));
            parent.set_buffer(t, buf, &Region::default());
            parent.show(t);
            parent.activate(t);
            assert!(parent.embedded_window().borrow().is_active());
            manager.activation().activate(t, None);
            assert!(!parent.embedded_window().borrow().is_active());
            parent.activate(t);
            assert!(parent.embedded_window().borrow().is_active());
            let placement = PopupPlacement {
                anchor_rect: RectF {
                    x: 10.4,
                    y: 20.4,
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
            let borrowed = Rc::new(RefCell::new(EmbeddedWindow::popup(20, 10, placement, true)));
            borrowed.borrow_mut().set_size(SizeF {
                width: 80.4,
                height: 60.6,
            });
            let mut popup =
                ShellWindowSurface::new_embedded_popup(t, &parent, 20, borrowed.clone()).unwrap();
            assert!(Rc::ptr_eq(popup.embedded_window(), &borrowed));
            assert_eq!(
                borrowed.borrow().popup_geometry(),
                RectF {
                    x: 11.,
                    y: 21.,
                    width: 80.,
                    height: 61.
                }
            );
            assert_eq!(borrowed.borrow().scale(), 1.5);
            assert_eq!(borrowed.borrow().pixel_width(), 120);
            let buf: Rc<dyn SurfaceBuffer> =
                ShellBitmapBuffer::new(Bitmap::new(120, 92, Format::Argb32Premultiplied));
            popup.set_buffer(t, buf, &Region::default());
            popup.show(t);
            assert!(popup.window().is_some());
            (parent, popup, borrowed)
        })
        .unwrap();
    dispatcher
        .mutate(|t| {
            manager.set_output_scale(t, OutputScale::from_numerator(240).unwrap());
            assert_eq!(parent.embedded_window().borrow().scale(), 2.);
            assert_eq!(borrowed.borrow().scale(), 2.);
            assert_eq!(borrowed.borrow().pixel_width(), 160);
            borrowed.borrow_mut().set_size(SizeF {
                width: 50.6,
                height: 39.4,
            });
            assert_eq!(popup.place_embedded(t), Some(Rect::new(11, 21, 51, 39)));
            assert_eq!(
                borrowed.borrow().size(),
                SizeF {
                    width: 51.,
                    height: 39.
                }
            );
            assert_eq!(borrowed.borrow().pixel_width(), 102);
            parent.hide(t);
            assert!(!parent.embedded_window().borrow().is_active());
            assert!(!popup.shown());
            parent.show(t);
            parent.activate(t);
            assert!(parent.embedded_window().borrow().is_active());
        })
        .unwrap();
}

#[test]
fn source_shell_host_popup_blur_tracks_actual_toolkit_geometry_and_theme() {
    use lawn_compositor::shell::shell_data::popup_glass;
    use lawn_toolkit::ui::{
        embedded_host::NoHost,
        embedded_window::EmbeddedWindow,
        geometry::{PointF, RectF, SizeF},
        path::Path,
        popup_placement::PopupPlacement,
        theme::Theme,
    };
    use std::cell::RefCell;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    dispatcher
        .mutate(|t| {
            manager.set_output_bounds(t, Rect::new(0, 0, 800, 600));
            let mut parent = ShellWindowSurface::new(
                t,
                dispatcher.clone(),
                manager.clone(),
                1,
                WindowRole::Dock,
            )
            .unwrap();
            parent.set_geometry(t, Rect::new(100, 100, 200, 100));
            parent.set_background_blur(
                t,
                Rect::new(0, 0, 200, 100),
                7,
                fishui_glass(),
                Path::new(),
            );
            parent.show(t);
            parent.toolkit_frame_starting(t, &Theme::dark());
            assert_eq!(
                t.surface(parent.surface()).unwrap().glass(),
                &fishui_glass()
            );
            let window = Rc::new(RefCell::new(EmbeddedWindow::popup(
                2,
                1,
                PopupPlacement::default(),
                false,
            )));
            let mut shape = Path::new();
            shape.add_rect(RectF {
                x: 12.,
                y: 24.,
                width: 8.,
                height: 10.,
            });
            {
                let mut window = window.borrow_mut();
                window.set_size(SizeF {
                    width: 100.,
                    height: 80.,
                });
                window.set_blur(
                    &mut NoHost,
                    RectF {
                        x: 10.4,
                        y: 20.6,
                        width: 20.4,
                        height: 30.2,
                    },
                    8.6,
                );
                window.set_blur_shape(&mut NoHost, shape);
            }
            let mut popup =
                ShellWindowSurface::new_embedded_popup(t, &parent, 2, window.clone()).unwrap();
            popup.show_embedded_popup(t, &Theme::light());
            let id = popup.surface();
            assert!(popup.window().is_some());
            assert_eq!(
                t.surface(id).unwrap().background_blur_rect(),
                Rect::new(10, 21, 21, 30)
            );
            assert_eq!(t.surface(id).unwrap().background_blur_radius(), 9);
            assert_eq!(
                t.surface(id).unwrap().glass(),
                &popup_glass(1., 1., 1., 0.6)
            );
            assert!(
                t.surface(id)
                    .unwrap()
                    .background_blur_shape()
                    .contains(PointF { x: 15., y: 28. })
            );
            popup.toolkit_frame_starting(t, &Theme::dark());
            assert_eq!(
                t.surface(id).unwrap().glass(),
                &popup_glass(0.17, 0.17, 0.19, 0.6)
            );
            assert_eq!(
                t.surface(id).unwrap().background_blur_rect(),
                Rect::new(10, 21, 21, 30)
            );
            window
                .borrow_mut()
                .set_blur(&mut NoHost, RectF::default(), 0.);
            popup.sync_toolkit_blur(t, &Theme::dark());
            assert_eq!(
                t.surface(id).unwrap().background_blur_rect(),
                Rect::default()
            );
            assert_eq!(t.surface(id).unwrap().background_blur_radius(), 0);
            assert_eq!(
                t.surface(id).unwrap().glass(),
                &popup_glass(0.17, 0.17, 0.19, 0.6)
            );
        })
        .unwrap();
}
