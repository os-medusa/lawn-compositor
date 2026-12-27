// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{
        shm_pool::ShmPool,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
    },
    input::{
        event_sink::EventSink,
        hit_test::{
            TargetSurface, find_captured_surface_in, find_target_surface, find_target_surface_in,
            find_target_surface_local, input_root_for, is_input_method_surface,
            location_in_surface,
        },
        session_gate::SessionGate,
    },
    render::texture::PixelFormat,
    scene::{
        node::{Node, NodeRef},
        node_behavior::NodeBehavior,
        scene::Scene,
    },
};
use lawn_toolkit::base::{
    geometry::{Point, PointF, Rect, RectF, Size},
    region::Region,
};
use std::rc::Rc;
fn p(x: f64, y: f64) -> PointF {
    PointF::new(x, y)
}
#[allow(unsafe_code)]
fn buffer(size: Size) -> Rc<dyn SurfaceBuffer> {
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"input-hit-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    let bytes = size.width * size.height * 4;
    file.set_len(bytes as u64).unwrap();
    let pool = ShmPool::create(file.into(), bytes).unwrap();
    Rc::new(
        pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
            .unwrap(),
    )
}
fn map(tree: &mut SurfaceHierarchy, id: SurfaceId, pos: Point, b: &Rc<dyn SurfaceBuffer>) {
    tree.set_surface_position(id, pos);
    tree.surface_mut(id)
        .unwrap()
        .attach(Some(b), Point::default());
    tree.commit(id);
}
fn target(id: SurfaceId, x: f64, y: f64) -> Option<TargetSurface> {
    Some(TargetSurface {
        surface: id,
        location: p(x, y),
    })
}
#[test]
fn original_hit_test_keeps_fractional_local_and_viewport_coordinates() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let b = buffer(Size::new(400, 200));
    map(&mut tree, id, Point::new(100, 100), &b);
    let s = tree.surface_mut(id).unwrap();
    s.set_buffer_scale(2);
    s.set_crop(Some(RectF::new(25., 10., 100., 50.)));
    s.set_viewport(Some(Size::new(200, 100)));
    tree.commit(id);
    assert_eq!(
        find_target_surface(&tree, p(120., 110.)),
        target(id, 20., 10.)
    );
    assert_eq!(
        find_target_surface(&tree, p(130.5, 115.25)),
        target(id, 30.5, 15.25)
    );
    assert_eq!(
        find_target_surface(&tree, p(299.999, 199.999))
            .unwrap()
            .surface,
        id
    );
    assert_eq!(find_target_surface(&tree, p(300., 150.)), None);
    assert_eq!(find_target_surface(&tree, p(99.99, 115.)), None);
    // A grab may report outside the surface independently of the hit result.
    assert_eq!(
        location_in_surface(&tree, Some(id), p(10.25, 40.)),
        p(-89.75, -60.)
    );
    assert_eq!(location_in_surface(&tree, None, p(10., 10.)), p(10., 10.));
}
#[test]
fn original_hit_test_descends_subsurfaces_and_parent_sentinel() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let parent = tree.create_surface();
    let child = tree.create_surface();
    let role = tree.create_subsurface(child, parent).unwrap();
    tree.set_position(role, Point::new(20, 20));
    let parent_buf = buffer(Size::new(80, 80));
    let child_buf = buffer(Size::new(30, 30));
    map(&mut tree, child, Point::default(), &child_buf);
    map(&mut tree, parent, Point::new(100, 100), &parent_buf);
    assert_eq!(
        find_target_surface(&tree, p(105., 105.)),
        target(parent, 5., 5.)
    );
    assert_eq!(
        find_target_surface(&tree, p(125.25, 125.5)),
        target(child, 5.25, 5.5)
    );
    assert_eq!(
        find_target_surface_local(&tree, parent, p(25.25, 25.5)),
        target(child, 5.25, 5.5)
    );
    tree.place_below(role, parent);
    tree.surface_mut(parent)
        .unwrap()
        .set_input_region(&Region::from(Rect::new(10, 10, 30, 30)));
    tree.commit(parent);
    assert_eq!(
        find_target_surface(&tree, p(125., 125.)),
        target(parent, 25., 25.)
    );
    assert_eq!(
        find_target_surface(&tree, p(145., 145.)),
        target(child, 25., 25.)
    );
    assert_eq!(find_target_surface(&tree, p(105., 105.)), None);
    tree.set_hidden(parent, true);
    assert_eq!(find_target_surface(&tree, p(125., 125.)), None);
}
#[test]
fn original_input_region_floors_only_containment_and_external_region_intersection() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let b = buffer(Size::new(80, 80));
    tree.surface_mut(id)
        .unwrap()
        .set_input_region(&Region::from(Rect::new(0, 0, 20, 20)));
    map(&mut tree, id, Point::new(-100, -100), &b);
    assert_eq!(find_target_surface(&tree, p(-50., -50.)), None);
    let location = p(-80.01, -80.01);
    let t = find_target_surface(&tree, location).unwrap();
    assert_eq!(t.surface, id);
    assert_eq!(t.location, location + p(100., 100.));
    assert_eq!(find_target_surface(&tree, p(-80., -80.)), None);
    tree.set_external_input_region(id, Some(Region::from(Rect::new(5, 5, 3, 3))));
    assert_eq!(find_target_surface(&tree, p(-90., -90.)), None);
    assert_eq!(
        find_target_surface(&tree, p(-94., -94.)),
        target(id, 6., 6.)
    );
}
#[test]
fn source_scene_stacking_event_blocking_and_capture_exclusion() {
    let scene = Scene::default();
    let normal = scene.root().add_child(Node::new("normal")).unwrap();
    let mut tree = normal
        .with(SurfaceHierarchy::with_surface_container)
        .unwrap();
    let b = buffer(Size::new(40, 40));
    let a = tree.create_surface();
    map(&mut tree, a, Point::new(10, 10), &b);
    let top = tree.create_surface();
    map(&mut tree, top, Point::new(10, 10), &b);
    let node = tree.surface_node(top).unwrap();
    assert_eq!(find_target_surface(&tree, p(15., 15.)), target(top, 5., 5.));
    node.with(|n| n.set_excluded_from_capture(true));
    assert_eq!(
        find_captured_surface_in(&tree, Some(&normal), p(15., 15.)),
        Some(a)
    );
    assert_eq!(find_target_surface(&tree, p(15., 15.)), target(top, 5., 5.));
    node.with(|n| n.set_event_targeting_blocked(true));
    assert_eq!(find_target_surface(&tree, p(15., 15.)), target(a, 5., 5.));
    node.with(|n| n.set_event_targeting_blocked(false));
    tree.set_hidden(top, true);
    assert_eq!(find_target_surface(&tree, p(15., 15.)), target(a, 5., 5.));
    tree.set_hidden(top, false);
    // Non-surface containers' acceptsInput is queried before descendants.
    struct Reject;
    impl NodeBehavior for Reject {
        fn accepts_input(&self, _: PointF) -> bool {
            false
        }
    }
    let top_owner = normal.with(|n| n.remove_child(&node)).flatten().unwrap();
    let container = Node::with_behavior("noninteractive", Rc::new(Reject));
    container.add_child(top_owner).unwrap();
    normal.with(|n| n.add_child(container).unwrap());
    assert_eq!(find_target_surface(&tree, p(15., 15.)), target(a, 5., 5.));
}
#[test]
fn source_candidate_popups_take_priority_only_in_normal_root() {
    let scene = Scene::default();
    let normal = scene.root().add_child(Node::new("normal")).unwrap();
    let ime = scene.root().add_child(Node::new("ime")).unwrap();
    let secure = scene.root().add_child(Node::new("secure")).unwrap();
    let mut tree = normal
        .with(SurfaceHierarchy::with_surface_container)
        .unwrap();
    ime.with(|n| tree.set_input_method_container(Some(n)));
    let b = buffer(Size::new(100, 100));
    let ordinary = tree.create_surface();
    map(&mut tree, ordinary, Point::default(), &b);
    let candidate = tree.create_surface();
    let candidate_node = tree.surface_node(candidate).unwrap();
    let owner = normal
        .with(|n| n.remove_child(&candidate_node))
        .flatten()
        .unwrap();
    ime.with(|n| n.add_child(owner).unwrap());
    map(&mut tree, candidate, Point::default(), &b);
    // Put a later normal window above ordinary, but not above input method.
    let later = tree.create_surface();
    map(&mut tree, later, Point::default(), &b);
    assert_eq!(
        find_target_surface(&tree, p(5., 5.)),
        target(candidate, 5., 5.)
    );
    assert!(is_input_method_surface(&tree, Some(candidate)));
    assert!(!is_input_method_surface(&tree, Some(ordinary)));
    assert_eq!(
        find_target_surface_in(&tree, Some(&secure), p(5., 5.)),
        None
    );
    assert_eq!(
        find_captured_surface_in(&tree, Some(&normal), p(5., 5.)),
        Some(later)
    );
    assert_eq!(find_target_surface_in(&tree, None, p(5., 5.)), None);
}
struct Gate {
    restricted: bool,
    root: Option<NodeRef>,
}
impl SessionGate for Gate {
    fn restricts_input(&self) -> bool {
        self.restricted
    }
    fn input_root(&self) -> Option<NodeRef> {
        self.root.clone()
    }
    fn allows_focus(&self, _: Option<SurfaceId>) -> bool {
        !self.restricted
    }
    fn allows_activation(&self) -> bool {
        !self.restricted
    }
}
#[test]
fn source_restricted_gate_never_falls_back_to_normal_input_root() {
    let scene = Scene::default();
    let normal = scene.root().add_child(Node::new("normal")).unwrap();
    let secure = scene.root().add_child(Node::new("secure")).unwrap();
    let tree = normal
        .with(SurfaceHierarchy::with_surface_container)
        .unwrap();
    assert_eq!(input_root_for(Some(&tree), None), Some(normal.clone()));
    assert_eq!(
        input_root_for(
            Some(&tree),
            Some(&Gate {
                restricted: false,
                root: None
            })
        ),
        Some(normal)
    );
    let no_root = Gate {
        restricted: true,
        root: None,
    };
    assert_eq!(input_root_for(Some(&tree), Some(&no_root)), None);
    assert!(!no_root.allows_activation());
    let gate = Gate {
        restricted: true,
        root: Some(secure.clone()),
    };
    assert_eq!(input_root_for(Some(&tree), Some(&gate)), Some(secure));
    assert!(gate.secure_input().is_none());
    struct DefaultSink;
    impl EventSink for DefaultSink {}
    let s = DefaultSink;
    assert!(!s.on_pointer_motion(0, p(0., 0.)));
    assert!(!s.on_secure_key(0, 1, true));
    assert!(!s.on_touch_down(0, 1, p(0., 0.)));
}

#[test]
fn lower_resize_handle_respects_input_on_outlying_subsurface() {
    use lawn_compositor::{
        compositor::fence_watch::SurfaceDispatcher,
        core::main_loop::MainLoop,
        wm::{
            types::{ResizeEdge, WindowRole},
            window_manager::{WindowInit, WindowManager},
        },
    };
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let output = Rect::new(0, 0, 800, 600);
    scene.set_size(output.size());
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(dispatcher.clone(), main.event_loop().clone(), None);
    dispatcher
        .mutate(|t| {
            manager.set_output_bounds(t, output);
            let make_window = |t: &mut SurfaceHierarchy, bounds: Rect| {
                let root = t.create_surface();
                map(t, root, Point::default(), &buffer(bounds.size()));
                let window = manager
                    .create_window(
                        t,
                        Some(root),
                        WindowInit {
                            requested_size: bounds.size(),
                            output,
                            ..Default::default()
                        },
                    )
                    .unwrap();
                window.set_bounds(t, bounds);
                (window, root)
            };
            let (lower, lower_root) = make_window(t, Rect::new(300, 100, 200, 200));
            t.surface_mut(lower_root).unwrap().set_server_resize(true);
            let (upper, upper_root) = make_window(t, Rect::new(200, 150, 50, 100));
            upper.set_role(t, WindowRole::Layer);
            let point = p(298., 200.);
            let assert_lower_resize = |t: &SurfaceHierarchy| {
                let (window, edge) = manager.resize_handle_at(t, point, false).unwrap();
                assert_eq!(window.id(), lower.id());
                assert_eq!(edge, ResizeEdge::Left);
            };
            assert_lower_resize(t);

            let child = t.create_surface();
            let role = t.create_subsurface(child, upper_root).unwrap();
            t.set_position(role, Point::new(80, 0));
            map(t, child, Point::default(), &buffer(Size::new(30, 100)));
            t.commit(upper_root);
            let (window, target) = manager.window_at(t, point);
            assert_eq!(window.unwrap().id(), upper.id());
            assert_eq!(target, Some(child));
            assert!(manager.resize_handle_at(t, point, false).is_none());
            assert!(manager.resize_handle_at(t, point, true).is_none());

            // The same child still draws but permits input through its empty region.
            t.surface_mut(child)
                .unwrap()
                .set_input_region(&Region::default());
            t.commit(child);
            t.commit(upper_root);
            assert_ne!(manager.window_at(t, point).1, Some(child));
            assert_lower_resize(t);
            manager.shutdown(t);
        })
        .unwrap();
}
