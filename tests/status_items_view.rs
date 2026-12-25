// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
// Native status-item surface ownership/placement from source menubar_view_test.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, shm_pool::ShmPool, surface::SurfaceBuffer},
    core::main_loop::MainLoop,
    input::seat::Seat,
    render::texture::PixelFormat,
    scene::scene::Scene,
    shell::menubar::status_items_view::StatusItemsView,
    wm::{
        status_items::{StatusItem, StatusItemClient},
        window_manager::WindowManager,
    },
};
use lawn_toolkit::{
    base::geometry::{Point, Rect, Size},
    ui::geometry::PointF,
};
use std::{fs::File, rc::Rc};
#[test]
fn source_status_items_are_newest_leftmost_and_place_on_whole_pixels() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let d = SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let m = WindowManager::new(d.clone(), main.event_loop().clone(), Some(Seat::new()));
    let items = m.status_items();
    let file = File::from(
        rustix::fs::memfd_create("status-items-view", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    file.set_len(1 << 20).unwrap();
    let pool = ShmPool::create(file.into(), 1 << 20).unwrap();
    let (view, a, b, root) = d
        .mutate(|t| {
            m.set_output_bounds(t, Rect::new(0, 0, 1000, 800));
            let root = t.create_surface();
            let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
                pool.create_buffer(Size::new(1000, 32), 0, 4000, PixelFormat::Bgrx8888)
                    .unwrap(),
            );
            t.surface_mut(root)
                .unwrap()
                .attach(Some(&buffer), Point::default());
            t.commit(root);
            items.set_limits(32, 480);
            items.set_bar(t, Some(root), None);
            items.set_bar_origin(Point::new(100, 0));
            let v = StatusItemsView::new(t, items.clone(), d.clone());
            let create = |t: &mut lawn_compositor::compositor::sub_surface::SurfaceHierarchy,
                          w: i32| {
                let s = t.create_surface();
                let item = StatusItem::new(
                    t,
                    items,
                    s,
                    "app".into(),
                    StatusItemClient {
                        configure: Some(Rc::new(|h, max| {
                            assert_eq!((h, max), (32, 480));
                            1
                        })),
                        ..Default::default()
                    },
                )
                .unwrap();
                assert!(item.acknowledge_configure(1));
                let b: Rc<dyn SurfaceBuffer> = Rc::new(
                    pool.create_buffer(Size::new(w, 32), 0, w * 4, PixelFormat::Bgrx8888)
                        .unwrap(),
                );
                t.surface_mut(s).unwrap().attach(Some(&b), Point::default());
                t.commit(s);
                item
            };
            let a = create(t, 37);
            let b = create(t, 52);
            (v, a, b, root)
        })
        .unwrap();
    assert_eq!(view.count(), 2);
    assert_eq!(view.preferred_width(), 101.);
    let left = view.slot(0).unwrap();
    let right = view.slot(1).unwrap();
    assert!(Rc::ptr_eq(&left.item().unwrap(), &b));
    assert!(Rc::ptr_eq(&right.item().unwrap(), &a));
    d.mutate(|t| {
        view.place_items(t, PointF { x: 200.25, y: 0. }, 32.);
        t.commit(root);
    })
    .unwrap();
    assert_eq!(left.geometry().width, 58.);
    assert_eq!(right.geometry().width, 43.);
    assert_eq!(b.screen_rect(), Rect::new(303, 0, 52, 32));
    assert_eq!(a.screen_rect(), Rect::new(361, 0, 37, 32));
    d.mutate(|t| {
        t.surface_mut(a.surface().unwrap())
            .unwrap()
            .attach(None, Point::default());
        t.commit(a.surface().unwrap());
    })
    .unwrap();
    assert_eq!(view.count(), 1);
    assert_eq!(view.preferred_width(), 58.);
    drop(view);
    assert!(!b.is_placed());
}

#[test]
fn invalid_status_buffer_and_out_of_bar_slot_are_not_placed() {
    use std::cell::Cell;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let d = SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let m = WindowManager::new(d.clone(), main.event_loop().clone(), Some(Seat::new()));
    let items = m.status_items();
    let file = File::from(
        rustix::fs::memfd_create("bounded-status-items", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    file.set_len(1 << 20).unwrap();
    let pool = ShmPool::create(file.into(), 1 << 20).unwrap();
    let buffer = |w, h| -> Rc<dyn SurfaceBuffer> {
        Rc::new(
            pool.create_buffer(Size::new(w, h), 0, w * 4, PixelFormat::Bgrx8888)
                .unwrap(),
        )
    };
    let serial = Rc::new(Cell::new(0));
    let counter = serial.clone();
    let item = d
        .mutate(|t| {
            let bar = t.create_surface();
            t.surface_mut(bar)
                .unwrap()
                .attach(Some(&buffer(200, 32)), Point::default());
            t.commit(bar);
            items.set_limits(32, 100);
            items.set_bar(t, Some(bar), None);
            let root = t.create_surface();
            let item = StatusItem::new(
                t,
                items,
                root,
                "test-app".into(),
                StatusItemClient {
                    configure: Some(Rc::new(move |_, _| {
                        let n = counter.get() + 1;
                        counter.set(n);
                        n
                    })),
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(item.acknowledge_configure(1));
            t.surface_mut(root)
                .unwrap()
                .attach(Some(&buffer(60, 64)), Point::default());
            t.commit(root);
            assert!(!item.is_shown());
            item.place(t, Point::new(10, 0));
            assert!(!item.is_placed());
            t.surface_mut(root)
                .unwrap()
                .attach(Some(&buffer(60, 32)), Point::default());
            t.commit(root);
            assert!(item.is_shown());
            item.place(t, Point::new(150, 0));
            assert!(!item.is_placed());
            item.place(t, Point::new(10, 0));
            t.commit(bar);
            assert!(item.is_placed());
            assert_eq!(item.screen_rect(), Rect::new(10, 0, 60, 32));
            item
        })
        .unwrap();
    for _ in 0..300 {
        item.configure();
    }
    assert_eq!(serial.get(), 129); // initial + 128 outstanding
    assert!(item.acknowledge_configure(2));
    assert_eq!(serial.get(), 130); // coalesced configure after one ack
    assert!(!item.acknowledge_configure(2));
}

#[test]
fn external_layer_slot_is_applied_without_bar_commit_and_confined_to_leaf() {
    use lawn_compositor::wm::{
        shell_surface::ShellSurface,
        types::{FocusPolicy, WindowRole},
        window_manager::{ShellWindowMetadata, WindowInit},
    };
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let d = SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let wm = WindowManager::new(d.clone(), main.event_loop().clone(), Some(Seat::new()));
    let items = wm.status_items();
    let file = File::from(
        rustix::fs::memfd_create("external-status", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    file.set_len(1 << 20).unwrap();
    let pool = ShmPool::create(file.into(), 1 << 20).unwrap();
    let buffer = |w, h| -> Rc<dyn SurfaceBuffer> {
        Rc::new(
            pool.create_buffer(Size::new(w, h), 0, w * 4, PixelFormat::Bgrx8888)
                .unwrap(),
        )
    };
    let (host, root, item, item_root) = d
        .mutate(|t| {
            wm.set_output_bounds(t, Rect::new(0, 0, 800, 600));
            let root = t.create_surface();
            let host = ShellSurface::new(t, d.clone(), &wm, root).unwrap();
            assert!(host.set_layer_host(t));
            t.surface_mut(root)
                .unwrap()
                .attach(Some(&buffer(800, 32)), Point::default());
            t.commit(root);
            wm.set_shell_metadata(
                t,
                root,
                ShellWindowMetadata {
                    role: WindowRole::Layer,
                    focus_policy: FocusPolicy::NoFocus,
                    position: Point::default(),
                    has_position: true,
                    ..Default::default()
                },
            );
            let window = wm
                .create_window(
                    t,
                    Some(root),
                    WindowInit {
                        requested_size: Size::new(800, 32),
                        output: Rect::new(0, 0, 800, 600),
                        focus_policy: FocusPolicy::NoFocus,
                        ..Default::default()
                    },
                )
                .unwrap();
            window.set_bounds(t, Rect::new(0, 0, 800, 32));
            assert!(host.attach_layer_window(t, &window));
            assert!(!items.bind_external_bar(t, &host, Rect::new(760, 0, 100, 32)));
            assert!(items.bind_external_bar(t, &host, Rect::new(600, 0, 100, 32)));
            let item_root = t.create_surface();
            let item = StatusItem::new(
                t,
                items,
                item_root,
                "app".into(),
                StatusItemClient {
                    configure: Some(Rc::new(|h, w| {
                        assert_eq!((h, w), (32, 100));
                        1
                    })),
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(item.acknowledge_configure(1));
            t.surface_mut(item_root)
                .unwrap()
                .attach(Some(&buffer(40, 32)), Point::default());
            t.commit(item_root);
            (host, root, item, item_root)
        })
        .unwrap();
    d.mutate(|t| {
        assert!(item.is_placed());
        assert!(t.is_mapped(item_root));
        assert_eq!(t.parent_surface(item_root), Some(root));
        assert_eq!(t.position(item_root), Some(Point::new(660, 0)));
        assert_eq!(item.screen_rect(), Rect::new(660, 0, 40, 32));
        let child = t.create_surface();
        assert!(t.create_subsurface(child, item_root).is_none());
        assert!(
            t.hit_test_region(item_root)
                .unwrap()
                .contains(Point::new(39, 31))
        );
        assert!(
            !t.hit_test_region(item_root)
                .unwrap()
                .contains(Point::new(40, 31))
        );
        // No unrelated surface can detach or steer the bound host.
        assert!(!items.detach_external_bar(t, child));
        // Invalid resize must immediately withdraw the compositor slot.
        t.surface_mut(item_root)
            .unwrap()
            .attach(Some(&buffer(120, 32)), Point::default());
        t.commit(item_root);
        assert!(!item.is_placed());
        assert!(!t.is_mapped(item_root));
        assert!(items.detach_external_bar(t, root));
        item.shutdown(t);
        assert!(t.create_subsurface(item_root, root).is_none());
        assert!(!t.reserve_xdg_surface(item_root));
        host.shutdown(t);
    })
    .unwrap();
}
