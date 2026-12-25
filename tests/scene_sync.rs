// Copyright 2026 The Cutefish Authors
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        shm_pool::ShmPool,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
        surface_observer::SurfaceObserver,
    },
    core::{main_loop::MainLoop, scene_sync::SceneSync},
    input::{input_manager::InputManager, seat::Seat},
    render::texture::PixelFormat,
    scene::{node::Node, scene::Scene},
    wayland::{
        idle_inhibition::IdleInhibition,
        protocols::{ProtocolState, idle_notify::create_idle_globals},
    },
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::geometry::{Point, Rect, Size};
use std::{
    cell::Cell,
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

#[derive(Default)]
struct ScaleObserver(Cell<u32>);
impl SurfaceObserver for ScaleObserver {
    fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_scale_factor_changed(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {
        self.0.set(self.0.get() + 1);
    }
}
fn buffer() -> Rc<dyn SurfaceBuffer> {
    let fd = rustix::fs::memfd_create("lawn-scene-sync", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    rustix::fs::ftruncate(&fd, 256).unwrap();
    let pool = ShmPool::create(fd, 256).unwrap();
    Rc::new(
        pool.create_buffer(Size::new(8, 8), 0, 32, PixelFormat::Bgra8888)
            .unwrap(),
    )
}

#[test]
fn source_scene_sync_coalesces_and_detects_ancestor_placement_and_visibility() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(200, 200));
    let parent = scene.root().add_child(Node::new("ancestor")).ok().unwrap();
    parent.with(|node| node.set_geometry(Rect::new(0, 0, 200, 200)));
    let compositor = parent
        .with(|node| SurfaceDispatcher::with_surface_container(main.event_loop().clone(), node))
        .unwrap();
    let server = ProtocolState::create_server(compositor.clone(), false).unwrap();
    let seat = Seat::new();
    let input = InputManager::new(seat.clone(), compositor.clone(), main.event_loop().clone());
    let manager = WindowManager::new(compositor.clone(), main.event_loop().clone(), Some(seat));
    let inhibition = Rc::new(IdleInhibition::default());
    create_idle_globals(&server, &manager, &input, inhibition.clone()).unwrap();
    let scenes = Rc::new(Cell::new(0));
    let copy = scenes.clone();
    let _scene_changed = inhibition
        .scene_changed
        .connect(move |_| copy.set(copy.get() + 1));
    let sync = SceneSync::new(compositor.clone(), &server, main.event_loop());
    let weak = Rc::downgrade(&sync);
    scene.root().set_change_callback(Some(Rc::new(move || {
        if let Some(sync) = weak.upgrade() {
            sync.schedule();
        }
    })));
    let weak = Rc::downgrade(&sync);
    let _repaint = compositor.read(|tree| {
        tree.repaint_needed.connect(move |_| {
            if let Some(sync) = weak.upgrade() {
                sync.schedule();
            }
        })
    });
    let observer = Rc::new(ScaleObserver::default());
    let obs: Rc<dyn SurfaceObserver> = observer.clone();
    let b = buffer();
    let id = compositor
        .mutate(|tree| {
            let id = tree.create_surface();
            tree.add_surface_observer(id, &obs).unwrap();
            tree.surface_mut(id)
                .unwrap()
                .attach(Some(&b), Point::default());
            tree.commit(id);
            id
        })
        .unwrap();
    let settle = || {
        let end = Instant::now() + Duration::from_millis(15);
        while Instant::now() < end {
            main.event_loop().dispatch().unwrap();
            thread::sleep(Duration::from_millis(1));
        }
    };
    settle();
    assert_eq!(observer.0.get(), 1);
    assert_eq!(scenes.get(), 1);
    // Three writes in one turn yield only one source placement change.
    for x in [10, 20, 40] {
        parent.with(|node| node.set_geometry(Rect::new(x, 0, 200, 200)));
    }
    settle();
    assert_eq!(observer.0.get(), 2);
    assert_eq!(scenes.get(), 2);
    parent.with(|node| node.set_visible(false));
    settle();
    assert_eq!(observer.0.get(), 3);
    assert_eq!(scenes.get(), 3);
    parent.with(|node| node.set_visible(true));
    settle();
    assert_eq!(observer.0.get(), 4);
    assert_eq!(scenes.get(), 4);
    // A scene sync without changed placement still informs protocol globals.
    for _ in 0..5 {
        sync.schedule();
    }
    settle();
    assert_eq!(observer.0.get(), 4);
    assert_eq!(scenes.get(), 5);
    compositor.mutate(|tree| tree.destroy_surface(id)).unwrap();
    settle();
    assert_eq!(observer.0.get(), 4);
    assert_eq!(scenes.get(), 6);
}
