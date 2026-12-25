// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher, shell_buffer::ShellBitmapBuffer, sub_surface::SurfaceId,
        surface::SurfaceBuffer,
    },
    core::main_loop::MainLoop,
    input::{
        cursor_shape::CursorShape,
        pointer::Pointer,
        pointer_delegate::PointerDelegate,
        seat::Seat,
        types::{ButtonFlags, Timestamp},
    },
    scene::{node::Node, scene::Scene},
    shell::{
        shell_cursor::{ShellCursor, seat_cursor},
        shell_window_surface::ShellWindowSurface,
    },
    wm::{types::WindowRole, window_manager::WindowManager},
};
use lawn_toolkit::{
    base::{
        geometry::{Point, PointF, Rect, Size},
        region::Region,
    },
    ui::{
        bitmap::{Bitmap, Format},
        event::CursorShape as ToolkitCursorShape,
    },
};
use std::rc::Rc;
struct Accept(SurfaceId);
impl PointerDelegate for Accept {
    fn on_pointer_destroying(&self, _: &Pointer) {}
    fn can_accept_pointer_events_for_surface(&self, s: SurfaceId) -> bool {
        s == self.0
    }
    fn on_pointer_enter(&self, _: SurfaceId, _: PointF, _: ButtonFlags) {}
    fn on_pointer_leave(&self, _: SurfaceId) {}
    fn on_pointer_motion(&self, _: Timestamp, _: PointF) {}
    fn on_pointer_button(&self, _: Timestamp, _: ButtonFlags, _: bool) {}
    fn on_pointer_scroll(&self, _: Timestamp, _: PointF, _: bool) {}
    fn on_finger_scroll_stop(&self, _: Timestamp) {}
    fn on_pointer_frame(&self) {}
}
#[test]
fn source_shell_window_image_cursor_native_surface_reuse_focus_and_teardown() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(800, 600));
    let cursor_node = scene.root().add_child(Node::new("cursor")).unwrap();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    seat.set_cursor_container(Some(cursor_node.clone()));
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(seat.clone()),
    );
    let (shell, pointer, cursor_id) = dispatcher
        .mutate(|t| {
            manager.set_output_bounds(t, Rect::new(0, 0, 800, 600));
            let mut shell = ShellWindowSurface::new(
                t,
                dispatcher.clone(),
                manager.clone(),
                91,
                WindowRole::Dock,
            )
            .unwrap();
            shell.set_geometry(t, Rect::new(10, 10, 200, 100));
            let b: Rc<dyn SurfaceBuffer> =
                ShellBitmapBuffer::new(Bitmap::new(200, 100, Format::Argb32Premultiplied));
            shell.set_buffer(t, b, &Region::default());
            shell.show(t);
            // The source DockLayoutManager starts new docks with an entry
            // slide. This cursor test targets the actual visible window,
            // not its pre-entry parked position.
            manager.dock_layout().advance(t, 1000.);
            manager.dock_layout().advance(
                t,
                1000. + f64::from(lawn_compositor::wm::dock_layout_manager::SLIDE_DURATION_MS),
            );
            assert_eq!(
                shell.window().unwrap().presentation_offset(),
                Point::default()
            );
            let pointer = Pointer::new(&seat, Rc::new(Accept(shell.surface())));
            let image = Bitmap::new(32, 24, Format::Argb32Premultiplied);
            shell.set_cursor(
                t,
                Some(ShellCursor {
                    shape: CursorShape::Pointer,
                    image: image.clone(),
                    scale: 2,
                    hotspot: Point::new(3, 4),
                }),
            );
            let cursor_id = shell.cursor_surface().unwrap();
            assert!(
                t.surface_node(cursor_id)
                    .unwrap()
                    .with(|node| node.parent())
                    .unwrap()
                    .is_none()
            );
            let first = t.surface(cursor_id).unwrap().buffer().unwrap();
            assert_eq!(first.size(), Size::new(32, 24));
            assert_eq!(t.surface(cursor_id).unwrap().mapping().buffer_scale, 2);
            shell.apply_cursor(t, &pointer);
            assert!(pointer.cursor_surface().is_none());
            pointer.on_pointer_motion(t, 1, PointF::new(20., 20.), None);
            assert_eq!(pointer.focused_surface(), Some(shell.surface()));
            shell.apply_cursor(t, &pointer);
            assert_eq!(pointer.cursor_surface(), Some(cursor_id));
            assert_eq!(pointer.hotspot(), Point::new(3, 4));
            shell.set_cursor(
                t,
                Some(ShellCursor {
                    shape: CursorShape::Text,
                    image: image.clone(),
                    scale: 2,
                    hotspot: Point::new(5, 6),
                }),
            );
            shell.apply_cursor(t, &pointer);
            assert!(Rc::ptr_eq(
                &first,
                &t.surface(cursor_id).unwrap().buffer().unwrap()
            ));
            assert_eq!(pointer.hotspot(), Point::new(5, 6));
            shell.set_cursor(
                t,
                Some(ShellCursor {
                    shape: CursorShape::Text,
                    image: image.clone(),
                    scale: 1,
                    hotspot: Point::new(5, 6),
                }),
            );
            shell.apply_cursor(t, &pointer);
            assert!(!Rc::ptr_eq(
                &first,
                &t.surface(cursor_id).unwrap().buffer().unwrap()
            ));
            assert_eq!(t.surface(cursor_id).unwrap().mapping().buffer_scale, 1);
            shell.set_cursor(
                t,
                Some(ShellCursor {
                    shape: CursorShape::Crosshair,
                    ..Default::default()
                }),
            );
            shell.apply_cursor(t, &pointer);
            assert_eq!(pointer.cursor_shape(), Some(CursorShape::Crosshair));
            assert!(pointer.cursor_surface().is_none());
            assert!(t.surface(cursor_id).is_some());
            shell.set_cursor(t, None);
            shell
                .embedded_window()
                .borrow_mut()
                .report_cursor_shape(ToolkitCursorShape::Blank);
            shell.apply_cursor(t, &pointer);
            assert_eq!(pointer.cursor_shape(), Some(CursorShape::Hidden));
            (shell, pointer, cursor_id)
        })
        .unwrap();
    drop(shell);
    dispatcher
        .mutate(|t| {
            assert!(t.surface(cursor_id).is_none());
            assert!(pointer.focused_surface().is_none());
        })
        .unwrap();
}
#[test]
fn source_toolkit_cursor_mapping_including_image_fallback() {
    assert_eq!(seat_cursor(ToolkitCursorShape::Image), CursorShape::Default);
    assert_eq!(seat_cursor(ToolkitCursorShape::Blank), CursorShape::Hidden);
    assert_eq!(
        seat_cursor(ToolkitCursorShape::ResizeNorthEastSouthWest),
        CursorShape::NeswResize
    );
    assert_eq!(
        seat_cursor(ToolkitCursorShape::ResizeNorthWestSouthEast),
        CursorShape::NwseResize
    );
    assert_eq!(
        seat_cursor(ToolkitCursorShape::ColumnResize),
        CursorShape::ColResize
    );
    assert_eq!(
        seat_cursor(ToolkitCursorShape::RowResize),
        CursorShape::RowResize
    );
}
