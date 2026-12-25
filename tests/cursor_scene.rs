// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    cursor::{
        cursor::Cursor,
        output_cursor_router::{OutputCursorRouter, Target},
        theme,
    },
    input::{cursor_shape::CursorShape, input_manager::InputManager, seat::Seat},
    render::cursor_sink::{CursorImage, CursorSink},
    scene::{
        node::{Node, NodeView},
        scene::Scene,
    },
};
use lawn_toolkit::base::{
    geometry::{Point, PointF, Rect, Size},
    uuid::Uuid,
};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::PathBuf,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lawn-cursor-scene-{}", Uuid::generate()));
        fs::create_dir_all(&path).unwrap();
        theme::set_theme_paths_for_testing(vec![path.clone()]);
        Self(path)
    }
    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        theme::set_theme_paths_for_testing(vec![]);
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|n| n.to_le_bytes()).collect()
}
fn cursor_file(blue: u8) -> Vec<u8> {
    words(&[
        0x72756358,
        16,
        1,
        1,
        0xfffd0002,
        24,
        28,
        36,
        0xfffd0002,
        24,
        1,
        2,
        1,
        1,
        0,
        37,
        0xff123400 | u32::from(blue),
        0xffabcdef,
    ])
}
fn p(x: f64, y: f64) -> PointF {
    PointF::new(x, y)
}
struct Sink {
    images: Cell<usize>,
    hides: Cell<usize>,
    moves: RefCell<Vec<PointF>>,
    accept: Cell<bool>,
    pixel: Cell<Option<u32>>,
    size: Cell<Size>,
    hotspot: Cell<Point>,
}
impl Default for Sink {
    fn default() -> Self {
        Self {
            images: 0.into(),
            hides: 0.into(),
            moves: RefCell::default(),
            accept: true.into(),
            pixel: None.into(),
            size: Size::default().into(),
            hotspot: Point::default().into(),
        }
    }
}
impl CursorSink for Sink {
    fn set_cursor_image(&self, image: CursorImage<'_>) -> bool {
        self.images.set(self.images.get() + 1);
        if !self.accept.get() {
            return false;
        }
        self.pixel.set(Some(u32::from_le_bytes(
            image.pixels[..4].try_into().unwrap(),
        )));
        self.size.set(image.size);
        self.hotspot.set(image.hotspot);
        true
    }
    fn hide_cursor(&self) {
        self.hides.set(self.hides.get() + 1);
        self.pixel.set(None);
    }
    fn move_cursor(&self, point: PointF) {
        self.moves.borrow_mut().push(point);
    }
}
struct Fixture {
    cursor: Rc<Cursor>,
    seat: Rc<Seat>,
    input: Rc<InputManager>,
    dispatcher: SurfaceDispatcher,
    scene: Scene,
    main: MainLoop,
    _directory: Directory,
}
impl Fixture {
    fn new() -> Self {
        let directory = Directory::new();
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        scene.set_size(Size::new(800, 600));
        let seat = Seat::new();
        let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
        let input = InputManager::new(seat.clone(), dispatcher.clone(), main.event_loop().clone());
        dispatcher
            .mutate(|tree| input.set_bounds(tree, Size::new(800, 600)))
            .unwrap();
        let cursor = Cursor::new(&seat, scene.root(), main.event_loop(), 24);
        Self {
            cursor,
            seat,
            input,
            dispatcher,
            scene,
            main,
            _directory: directory,
        }
    }
    fn warp(&self, position: PointF) {
        self.dispatcher
            .mutate(|tree| self.input.warp_pointer(tree, position))
            .unwrap();
    }
    fn visible(&self) -> bool {
        self.cursor.node().with(NodeView::is_visible).unwrap()
    }
    fn position(&self) -> Point {
        self.cursor.node().with(NodeView::position).unwrap()
    }
    fn set_sink(&self, sink: &Rc<Sink>) {
        let erased: Rc<dyn CursorSink> = sink.clone();
        self.cursor.set_sink(Some(&erased));
    }
    fn wait(&self, condition: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_millis(500);
        while !condition() {
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(1));
        }
    }
}
#[test]
fn source_independent_client_layer_and_system_override() {
    let f = Fixture::new();
    let clients = f
        .scene
        .root()
        .add_child(Node::new("client cursor"))
        .ok()
        .unwrap();
    f.seat.set_cursor_container(Some(clients.clone()));
    f.warp(p(100., 90.));
    let frame = theme::load(CursorShape::Default, 24, "default")
        .frames
        .remove(0);
    assert_eq!(f.position(), Point::new(100, 90) - frame.hotspot);
    assert!(f.visible());
    f.seat.set_compositor_cursor_shape(CursorShape::Hidden);
    assert!(!f.visible());
    f.seat.set_cursor_override(Some(CursorShape::EwResize));
    assert!(f.visible());
    assert_eq!(clients.with(NodeView::is_visible), Some(false));
    f.seat.set_cursor_override(None);
    assert_eq!(clients.with(NodeView::is_visible), Some(true));
    assert!(!f.visible());
}
#[test]
fn source_held_cursor_leaves_plane_untouched_until_release() {
    let f = Fixture::new();
    let sink = Rc::new(Sink::default());
    f.cursor.set_held(true);
    assert!(!f.visible());
    f.set_sink(&sink);
    f.cursor.set_scale(1.5);
    f.warp(p(100., 90.));
    f.cursor.refresh();
    assert_eq!(sink.images.get(), 0);
    assert_eq!(sink.hides.get(), 0);
    assert!(sink.moves.borrow().is_empty());
    assert!(!f.visible());
    f.cursor.set_held(false);
    assert_eq!(sink.images.get(), 1);
    assert_eq!(sink.hides.get(), 0);
    assert_eq!(sink.hotspot.get(), f.cursor.device_hotspot());
    assert_eq!(sink.moves.borrow().last(), Some(&p(100., 90.)));
    assert!(f.cursor.is_hardware());
    assert!(!f.visible());
}
#[test]
fn source_switching_theme_updates_hardware_without_motion() {
    let f = Fixture::new();
    f._directory
        .write("First/cursors/left_ptr", cursor_file(0x56));
    f._directory
        .write("Second/cursors/left_ptr", cursor_file(0x78));
    let sink = Rc::new(Sink::default());
    f.set_sink(&sink);
    f.cursor.set_theme("First", 24);
    assert!(f.cursor.is_hardware());
    assert_eq!(sink.pixel.get(), Some(0xff123456));
    f.cursor.set_theme("Second", 24);
    assert_eq!(sink.pixel.get(), Some(0xff123478));
    f.cursor.set_theme("First", 24);
    assert_eq!(sink.pixel.get(), Some(0xff123456));
    f.cursor.set_theme("Missing", 48);
    assert_eq!(sink.size.get(), Size::new(48, 48));
}
#[test]
fn source_shape_cache_is_per_theme_and_size() {
    let f = Fixture::new();
    f._directory
        .write("First/cursors/left_ptr", cursor_file(0x56));
    f._directory
        .write("Second/cursors/left_ptr", cursor_file(0x78));
    let sink = Rc::new(Sink::default());
    f.set_sink(&sink);
    f.cursor.set_theme("First", 24);
    assert_eq!(sink.pixel.get(), Some(0xff123456));
    f._directory
        .write("First/cursors/left_ptr", cursor_file(0x9a));
    f.seat.set_compositor_cursor_shape(CursorShape::Pointer);
    assert_eq!(sink.pixel.get(), Some(0xff12349a));
    f.seat.set_compositor_cursor_shape(CursorShape::Default);
    assert_eq!(sink.pixel.get(), Some(0xff123456));
    f.cursor.set_theme("Second", 24);
    assert_eq!(sink.pixel.get(), Some(0xff123478));
    f.cursor.set_theme("First", 24);
    assert_eq!(sink.pixel.get(), Some(0xff12349a));
}
#[test]
fn source_cross_output_hardware_recovery_and_software_fallback() {
    let f = Fixture::new();
    let hardware = Rc::new(Sink::default());
    let refusing = Rc::new(Sink::default());
    refusing.accept.set(false);
    let (h, r): (Rc<dyn CursorSink>, Rc<dyn CursorSink>) = (hardware.clone(), refusing.clone());
    let router = Rc::new(OutputCursorRouter::default());
    router.set_targets(vec![
        Target::new(Rect::new(0, 0, 100, 100), Some(&h), Default::default()),
        Target::new(Rect::new(100, 0, 100, 100), Some(&r), Default::default()),
    ]);
    f.warp(p(20., 30.));
    let sink: Rc<dyn CursorSink> = router.clone();
    f.cursor.set_sink(Some(&sink));
    assert!(f.cursor.is_hardware());
    assert!(!f.visible());
    f.warp(p(120., 30.));
    assert!(!f.cursor.is_hardware());
    assert!(f.visible());
    assert_eq!(router.active_target(), -1);
    assert_eq!(hardware.pixel.get(), None);
    let frame = theme::load(CursorShape::Default, 24, "default")
        .frames
        .remove(0);
    assert_eq!(f.position(), Point::new(120, 30) - frame.hotspot);
    f.warp(p(121., 30.));
    assert_eq!(refusing.images.get(), 1);
    f.warp(p(20., 30.));
    assert!(f.cursor.is_hardware());
    assert!(!f.visible());
    assert_eq!(router.active_target(), 0);
}
#[test]
fn source_stationary_software_animation_invalidates_on_each_tick() {
    let f = Fixture::new();
    let bytes = words(&[
        0x72756358, 16, 1, 2, 0xfffd0002, 24, 40, 0xfffd0002, 24, 80, 36, 0xfffd0002, 24, 1, 1, 1,
        0, 0, 20, 0xff123456, 36, 0xfffd0002, 24, 1, 1, 1, 0, 0, 20, 0xffabcdef,
    ]);
    f._directory.write("Animated/cursors/left_ptr", bytes);
    f.cursor.set_theme("Animated", 24);
    assert!(f.visible());
    let revision = || f.cursor.node().with(NodeView::revision).unwrap();
    let first = revision();
    f.wait(|| revision() > first);
    let tick = revision();
    f.wait(|| revision() > tick);
}
#[test]
fn source_fractional_scales_use_plane_and_device_hotspot() {
    let f = Fixture::new();
    let sink = Rc::new(Sink::default());
    f.set_sink(&sink);
    for scale in [1.0f64, 1.25, 1.5, 1.75, 2., 1.] {
        f.cursor.set_scale(scale);
        f.warp(p(300., 200.));
        assert!(f.cursor.is_hardware());
        assert!(!f.visible());
        assert_eq!(sink.moves.borrow().last(), Some(&p(300., 200.)));
        let density = scale.ceil();
        let frame = theme::load(CursorShape::Default, 24 * density as i32, "default")
            .frames
            .remove(0);
        let ratio = scale / density;
        assert_eq!(
            sink.size.get(),
            Size::new(
                (f64::from(frame.image.width()) * ratio).floor() as i32,
                (f64::from(frame.image.height()) * ratio).floor() as i32
            )
        );
        assert_eq!(
            sink.hotspot.get(),
            Point::new(
                (f64::from(frame.hotspot.x) * ratio).floor() as i32,
                (f64::from(frame.hotspot.y) * ratio).floor() as i32
            )
        );
    }
    sink.accept.set(false);
    f.cursor.set_scale(1.5);
    assert!(!f.cursor.is_hardware());
    assert!(f.visible());
    assert_eq!(sink.pixel.get(), None);
}
#[test]
fn source_accept_refuse_hide_drop_unchanged_theme_and_motion() {
    let f = Fixture::new();
    let sink = Rc::new(Sink::default());
    f.set_sink(&sink);
    assert!(f.cursor.is_hardware());
    assert!(!f.visible());
    let images = sink.images.get();
    let revision = f.cursor.node().with(NodeView::revision).unwrap();
    f.cursor.set_theme("default", 24);
    f.warp(p(30., 40.));
    assert_eq!(sink.images.get(), images);
    assert_eq!(f.cursor.node().with(NodeView::revision), Some(revision));
    f.seat.set_compositor_cursor_shape(CursorShape::EwResize);
    assert!(sink.images.get() > images);
    f.seat.set_compositor_cursor_shape(CursorShape::Hidden);
    assert!(!f.cursor.is_hardware());
    assert!(!f.visible());
    assert_eq!(sink.pixel.get(), None);
    f.seat.set_compositor_cursor_shape(CursorShape::Default);
    assert!(f.cursor.is_hardware());
    f.cursor.set_sink(None);
    assert!(!f.cursor.is_hardware());
    assert!(f.visible());
    let refusing = Rc::new(Sink::default());
    refusing.accept.set(false);
    f.set_sink(&refusing);
    assert!(!f.cursor.is_hardware());
    assert!(f.visible());
}
#[test]
fn source_capture_is_logical_even_while_hardware_and_refresh_reprograms() {
    let f = Fixture::new();
    let sink = Rc::new(Sink::default());
    f.set_sink(&sink);
    f.warp(p(30.5, 40.25));
    f.cursor.set_scale(1.5);
    let bounds = f.cursor.capture_bounds();
    assert!(!bounds.is_empty());
    assert!(f.cursor.is_hardware());
    assert!(!f.visible());
    let before = sink.images.get();
    let hides = sink.hides.get();
    f.cursor.refresh();
    assert_eq!(sink.images.get(), before + 1);
    assert_eq!(sink.hides.get(), hides + 1);
    f.seat.set_compositor_cursor_shape(CursorShape::Hidden);
    assert!(f.cursor.capture_bounds().is_empty());
}

#[test]
fn native_software_node_and_hardware_cursor_capture_match_argb_pixels() {
    use lawn_compositor::render::{
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext,
        renderer::{Color, Renderer},
    };
    let f = Fixture::new();
    f._directory
        .write("Pixels/cursors/left_ptr", cursor_file(0x56));
    f.cursor.set_theme("Pixels", 24);
    f.warp(p(10., 10.));
    let size = Size::new(24, 24);
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, size).unwrap(),
    ));
    let mut renderer = EglRenderer::new(context.clone());
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: Rect::from(size),
        native_target_size: size,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target));
    let background = Color {
        r: 0.,
        g: 0.,
        b: 0.,
        a: 1.,
    };
    let node = f.cursor.node();
    let software = renderer.render_to_image(size, |r| {
        r.clear(background);
        node.with(|node| node.render(r));
    });
    assert_eq!(software.pixel(9, 10), 0xff123456);
    assert_eq!(software.pixel(10, 10), 0xffabcdef);
    assert_eq!(software.pixel(8, 10), 0xff000000);
    let sink = Rc::new(Sink::default());
    f.set_sink(&sink);
    assert!(f.cursor.is_hardware());
    assert!(!f.visible());
    let captured = renderer.render_to_image(size, |r| {
        r.clear(background);
        f.cursor.paint_for_capture(r);
    });
    assert_eq!(software.bits(), captured.bits());
    renderer.cancel_frame();
}

#[test]
fn source_session_lock_removes_client_cursor_surface_and_reprograms_plane() {
    use lawn_compositor::{
        compositor::{
            shell_buffer::ShellBitmapBuffer, sub_surface::SurfaceId, surface::SurfaceBuffer,
        },
        input::{
            pointer::Pointer,
            pointer_delegate::PointerDelegate,
            types::{ButtonFlags, Timestamp},
        },
        session::{
            secure_container::{SecureContainer, SecureOutput},
            session_controller::SessionController,
            session_state::SessionState,
            session_teardown::SessionTeardown,
        },
        wm::window_manager::WindowManager,
    };
    use lawn_toolkit::ui::bitmap::{Bitmap, Format};
    struct Permissive;
    impl PointerDelegate for Permissive {
        fn on_pointer_destroying(&self, _: &Pointer) {}
        fn can_accept_pointer_events_for_surface(&self, _: SurfaceId) -> bool {
            true
        }
        fn on_pointer_enter(&self, _: SurfaceId, _: PointF, _: ButtonFlags) {}
        fn on_pointer_leave(&self, _: SurfaceId) {}
        fn on_pointer_motion(&self, _: Timestamp, _: PointF) {}
        fn on_pointer_button(&self, _: Timestamp, _: ButtonFlags, _: bool) {}
        fn on_pointer_scroll(&self, _: Timestamp, _: PointF, _: bool) {}
        fn on_finger_scroll_stop(&self, _: Timestamp) {}
        fn on_pointer_frame(&self) {}
    }
    let directory = Directory::new();
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(800, 600));
    let surfaces = scene.root().add_child(Node::new("surfaces")).ok().unwrap();
    let secure_node = scene.root().add_child(Node::new("secure")).ok().unwrap();
    let cursor_root = scene
        .root()
        .add_child(Node::new("cursor root"))
        .ok()
        .unwrap();
    let clients = cursor_root
        .with(|root| root.add_child(Node::new("client cursors")).ok().unwrap())
        .unwrap();
    let dispatcher = surfaces
        .with(|node| SurfaceDispatcher::with_surface_container(main.event_loop().clone(), node))
        .unwrap();
    let seat = Seat::new();
    seat.set_cursor_container(Some(clients.clone()));
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(seat.clone()),
    );
    let input = InputManager::new(seat.clone(), dispatcher.clone(), main.event_loop().clone());
    let cursor = cursor_root
        .with(|node| Cursor::new(&seat, node, main.event_loop(), 24))
        .unwrap();
    let secure = SecureContainer::with_settings(
        secure_node,
        main.event_loop(),
        directory.0.join("services.conf"),
    );
    let teardown = SessionTeardown::new(dispatcher.clone(), &seat, &manager, Some(&input));
    let weak = Rc::downgrade(&cursor);
    teardown.set_cursor_reset(Some(Rc::new(move || {
        if let Some(cursor) = weak.upgrade() {
            cursor.refresh();
        }
    })));
    let session = SessionController::new(
        Some(secure.clone()),
        Some(teardown.clone()),
        SessionState::Active,
    );
    seat.set_session_gate(Some(session.clone()));
    manager.set_session_gate(Some(session.clone()));
    let sink = Rc::new(Sink::default());
    let erased: Rc<dyn CursorSink> = sink.clone();
    cursor.set_sink(Some(&erased));
    assert!(cursor.is_hardware());
    let pointer = Pointer::new(&seat, Rc::new(Permissive));
    dispatcher
        .mutate(|tree| {
            manager.set_output_bounds(tree, Rect::new(0, 0, 800, 600));
            input.set_bounds(tree, Size::new(800, 600));
            session.set_outputs_in_tree(
                tree,
                vec![SecureOutput {
                    name: "DP-1".into(),
                    bounds: Rect::new(0, 0, 800, 600),
                    scale: 1.,
                    primary: true,
                    pixel_size: Size::new(800, 600),
                }],
            );
            let mut buffers: Vec<Rc<dyn SurfaceBuffer>> = vec![];
            let mut surface =
                |tree: &mut lawn_compositor::compositor::sub_surface::SurfaceHierarchy,
                 size: Size,
                 pos: Point| {
                    let id = tree.create_surface();
                    let mut bitmap =
                        Bitmap::new(size.width, size.height, Format::Argb32Premultiplied);
                    bitmap.fill(0xff303030);
                    let buffer: Rc<dyn SurfaceBuffer> = ShellBitmapBuffer::new(bitmap);
                    tree.surface_mut(id)
                        .unwrap()
                        .attach(Some(&buffer), Point::default());
                    tree.commit(id);
                    tree.set_surface_position(id, pos);
                    buffers.push(buffer);
                    id
                };
            let window = surface(tree, Size::new(200, 150), Point::new(100, 100));
            seat.update_cursor_position(tree, p(150., 150.));
            seat.begin_pointer_motion();
            seat.on_pointer_motion(tree, 1, p(150., 150.), None);
            seat.end_pointer_motion();
            assert_eq!(pointer.focused_surface(), Some(window));
            let client = surface(tree, Size::new(16, 16), Point::default());
            pointer.set_cursor(tree, Some(client), Point::new(2, 2));
            assert!(seat.has_client_cursor_request());
            assert_eq!(
                tree.surface_node(client).unwrap().with(NodeView::parent),
                Some(Some(clients.clone()))
            );
            let before = sink.images.get();
            assert!(session.request_lock_in_tree(tree));
            assert_ne!(
                tree.surface_node(client).unwrap().with(NodeView::parent),
                Some(Some(clients.clone()))
            );
            assert!(pointer.focused_surface().is_none());
            assert!(!seat.has_client_cursor_request());
            assert!(seat.client_cursor_shape().is_none());
            assert!(sink.images.get() > before);
            assert!(cursor.is_hardware());
            assert!(sink.pixel.get().is_some());
            sink.accept.set(false);
            cursor.refresh();
            assert!(!cursor.is_hardware());
            assert_eq!(sink.pixel.get(), None);
            assert_eq!(cursor.node().with(NodeView::is_visible), Some(true));
            seat.shutdown(tree);
        })
        .unwrap();
}
