// Copyright 2026 The Cutefish Authors
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    backend::headless::headless_backend::HeadlessBackend,
    compositor::{
        fence_watch::SurfaceDispatcher,
        output::{Output, OutputView},
        output_scale::OutputScale,
        shm_pool::ShmPool,
        surface::SurfaceBuffer,
        visibility::VisibilityUse,
    },
    core::main_loop::MainLoop,
    render::texture::PixelFormat,
    scene::{
        node::{Node, NodeView},
        node_behavior::NodeBehavior,
        scene::Scene,
    },
};
use lawn_toolkit::base::geometry::{Point, Rect, Size};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    thread,
    time::{Duration, Instant},
};
fn wait(main: &MainLoop, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(1);
    while !condition() {
        main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
}
fn run_for(main: &MainLoop, duration: Duration) {
    let end = Instant::now() + duration;
    while Instant::now() < end {
        main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(1));
    }
}
fn buffer(size: Size) -> Rc<dyn SurfaceBuffer> {
    let fd =
        rustix::fs::memfd_create("lawn-headless-source", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    let len = size.width * size.height * 4;
    rustix::fs::ftruncate(&fd, len as u64).unwrap();
    let pool = ShmPool::create(fd, len).unwrap();
    Rc::new(
        pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
            .unwrap(),
    )
}
#[test]
fn source_headless_ticks_only_on_requested_frames() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let backend = HeadlessBackend::new(dispatcher, main.event_loop(), 1);
    let frames = Rc::new(Cell::new(0));
    let copy = frames.clone();
    let _subscription = backend
        .about_to_present
        .connect(move |_| copy.set(copy.get() + 1));
    backend.start_clock();
    wait(&main, || frames.get() == 1);
    run_for(&main, Duration::from_millis(60));
    assert_eq!(frames.get(), 1);
    for _ in 0..5 {
        backend.request_frame();
    }
    wait(&main, || frames.get() >= 2);
    run_for(&main, Duration::from_millis(60));
    assert_eq!(frames.get(), 2);
}
#[test]
fn stopped_headless_clock_cannot_deliver_or_rearm_a_frame() {
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let backend = HeadlessBackend::new(dispatcher.clone(), main.event_loop(), 1);
    let frames = Rc::new(Cell::new(0));
    let copy = frames.clone();
    let _subscription = backend
        .about_to_present
        .connect(move |_| copy.set(copy.get() + 1));
    backend.start_clock();
    backend.stop_clock();
    backend.request_frame();
    dispatcher
        .mutate(|tree| tree.schedule_repaint(false))
        .unwrap();
    run_for(&main, Duration::from_millis(60));
    assert_eq!(frames.get(), 0);
}
#[test]
fn source_committed_frame_callbacks_restart_idle_clock_without_pixel_damage() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(1920, 1080));
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let backend = HeadlessBackend::new(dispatcher.clone(), main.event_loop(), 1);
    let frames = Rc::new(Cell::new(0));
    let copy = frames.clone();
    let _subscription = backend
        .about_to_present
        .connect(move |_| copy.set(copy.get() + 1));
    let callbacks = Rc::new(Cell::new(0));
    backend.start_clock();
    wait(&main, || frames.get() == 1);
    let buffer = buffer(Size::new(8, 8));
    dispatcher
        .mutate(|tree| {
            let id = tree.create_surface();
            let c = callbacks.clone();
            let d = dispatcher.clone();
            let f = frames.clone();
            let surface = tree.surface_mut(id).unwrap();
            surface.attach(Some(&buffer), Point::default());
            surface.request_frame_callback(move |when| {
                if when.is_none() {
                    return;
                }
                assert_eq!(f.get(), 2);
                c.set(c.get() + 1);
                let c = c.clone();
                d.mutate_when_idle(move |tree| {
                    tree.surface_mut(id)
                        .unwrap()
                        .request_frame_callback(move |next| {
                            if next.is_some() {
                                c.set(c.get() + 1);
                            }
                        });
                    tree.commit(id);
                });
            });
            tree.commit(id);
        })
        .unwrap();
    wait(&main, || callbacks.get() == 2);
    run_for(&main, Duration::from_millis(60));
    assert_eq!(frames.get(), 3);
}
#[test]
fn source_headless_output_metadata_and_independent_identity() {
    let main = MainLoop::new().unwrap();
    let backend = HeadlessBackend::new(
        SurfaceDispatcher::new(main.event_loop().clone()),
        main.event_loop(),
        3,
    );
    let mut primary = Output::default();
    let additional = backend.create_outputs(&mut primary);
    assert_eq!(primary.name, "Cutefish-1");
    assert_eq!(primary.model, "headless");
    assert_eq!(primary.pixel_size, Size::new(1920, 1080));
    assert_eq!(primary.physical_size_mm, Size::new(509, 286));
    assert!(primary.preferred);
    assert_eq!(primary.refresh_milli_hz, 60000);
    assert_eq!(additional.len(), 2);
    for (index, output) in additional.iter().enumerate() {
        assert_eq!(output.name, format!("Cutefish-{}", index + 2));
        assert_eq!(output.model, format!("headless-{}", index + 2));
        assert_eq!(output.pixel_size, primary.pixel_size);
        assert_eq!(output.physical_size_mm, primary.physical_size_mm);
        assert_eq!(output.refresh_milli_hz, 60000);
        assert!(output.preferred);
        assert!(!Rc::ptr_eq(&output.presentation, &primary.presentation));
    }
}
struct ViewportBlocker;
impl NodeBehavior for ViewportBlocker {
    fn occludes_viewport(&self, node: &NodeView, viewport: Rect) -> bool {
        node.absolute_geometry().contains_rect(viewport)
    }
}
fn output(bounds: Rect) -> OutputView {
    OutputView {
        id: "headless-display".into(),
        bounds,
        scale: OutputScale::default(),
        wayland_name: "Cutefish-1".into(),
    }
}
#[test]
fn source_full_viewport_occlusion_and_extra_callback_visibility_are_distinct() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let bounds = Rect::new(0, 0, 100, 100);
    scene.set_size(bounds.size());
    let surfaces = scene.root().add_child(Node::new("surfaces")).ok().unwrap();
    let blocker = scene
        .root()
        .add_child(Node::with_behavior(
            "viewport cover",
            Rc::new(ViewportBlocker),
        ))
        .ok()
        .unwrap();
    blocker.with(|node| node.set_geometry(bounds));
    let dispatcher = surfaces
        .with(|node| SurfaceDispatcher::with_surface_container(main.event_loop().clone(), node))
        .unwrap();
    let buffer = buffer(Size::new(8, 8));
    let calls = Rc::new(Cell::new(0));
    let c = calls.clone();
    let id = dispatcher
        .mutate(|tree| {
            let id = tree.create_surface();
            let surface = tree.surface_mut(id).unwrap();
            surface.attach(Some(&buffer), Point::default());
            surface.request_frame_callback(move |when| {
                if when.is_some() {
                    c.set(c.get() + 1);
                }
            });
            tree.commit(id);
            tree.set_output_views(vec![output(bounds)]);
            assert!(!tree.is_shown_on_any_output(id));
            assert!(!tree.awaits_frame(bounds, false));
            tree.frame_submitted_all(1);
            assert_eq!(
                tree.surface(id).unwrap().in_flight_frame_callback_count(),
                0
            );
            tree.set_extra_visibility(Some(Rc::new(|_, purpose| {
                purpose == VisibilityUse::FrameCallbacks
            })));
            assert!(!tree.is_shown_on_any_output(id));
            assert!(tree.awaits_frame(bounds, false));
            tree.set_unlit_views(vec!["headless-display".into()]);
            tree.frame_submitted_all(2);
            assert_eq!(
                tree.surface(id).unwrap().in_flight_frame_callback_count(),
                0
            );
            tree.set_unlit_views(vec![]);
            tree.frame_submitted_all(3);
            assert_eq!(
                tree.surface(id).unwrap().in_flight_frame_callback_count(),
                1
            );
            id
        })
        .unwrap();
    dispatcher.frame_drawn_all(50, 3).unwrap();
    assert_eq!(calls.get(), 1);
    blocker.with(|node| node.set_visible(false));
    assert!(dispatcher.read(|tree| tree.is_shown_on_any_output(id)));
}
#[test]
fn frame_drawn_snapshot_skips_surfaces_destroyed_by_earlier_callbacks() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(100, 100));
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let b1 = buffer(Size::new(8, 8));
    let b2 = buffer(Size::new(8, 8));
    let result = Rc::new(RefCell::new(Vec::new()));
    let r = result.clone();
    dispatcher
        .mutate(|tree| {
            let first = tree.create_surface();
            let second = tree.create_surface();
            let d = dispatcher.clone();
            let first_result = r.clone();
            let surface = tree.surface_mut(first).unwrap();
            surface.attach(Some(&b1), Point::default());
            surface.request_frame_callback(move |when| {
                first_result.borrow_mut().push(("first", when));
                d.mutate_when_idle(move |tree| tree.destroy_surface(second));
            });
            tree.commit(first);
            let surface = tree.surface_mut(second).unwrap();
            surface.attach(Some(&b2), Point::default());
            surface.request_frame_callback(move |when| r.borrow_mut().push(("second", when)));
            tree.commit(second);
            tree.frame_submitted_all(1);
        })
        .unwrap();
    dispatcher.frame_drawn_all(25, 1).unwrap();
    assert_eq!(
        *result.borrow(),
        vec![("first", Some(25)), ("second", None)]
    );
}
