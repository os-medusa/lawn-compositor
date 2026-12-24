// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Scene binding regressions based on compositor/surface/sub_surface tests.
use lawn_compositor::{
    compositor::{
        shm_pool::ShmPool,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
        surface_observer::SurfaceObserver,
    },
    render::{
        color_description::{ColorDescription, ColorPrimaries, ColorTransfer},
        presentation::PresentationResult,
        texture::PixelFormat,
    },
    scene::{node::NodeView, scene::Scene, surface_node::SurfaceNode},
};
use lawn_toolkit::base::geometry::{Point, Rect, RectF, Size};
use std::{cell::Cell, rc::Rc};

#[allow(unsafe_code)]
fn buffer(size: Size, format: PixelFormat) -> Rc<dyn SurfaceBuffer> {
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"lawn-scene-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    let stride = size.width * 4;
    let bytes = stride * size.height;
    file.set_len(bytes as u64).unwrap();
    let pool = ShmPool::create(file.into(), bytes).unwrap();
    Rc::new(pool.create_buffer(size, 0, stride, format).unwrap())
}
fn attach(tree: &mut SurfaceHierarchy, id: SurfaceId, buffer: &Rc<dyn SurfaceBuffer>) {
    tree.surface_mut(id)
        .unwrap()
        .attach(Some(buffer), Point::default());
    tree.commit(id);
}
const HDR: ColorDescription = ColorDescription {
    primaries: ColorPrimaries::Bt2020,
    transfer: ColorTransfer::Pq,
    max_cll: 0,
    max_fall: 0,
    mastering_max: 0,
    reference_white: 0,
};

#[test]
fn scene_binding_uses_original_cascade_and_node_lookup() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let ids: Vec<_> = (0..10).map(|_| tree.create_surface()).collect();
    assert_eq!(scene.root().children().len(), 10);
    for (i, id) in ids.iter().copied().enumerate() {
        let step = (i % 8) as i32 * 40;
        assert_eq!(tree.position(id), Some(Point::new(step, step)));
        let node = tree.surface_node(id).unwrap();
        assert_eq!(tree.surface_for_node(&node), Some(id));
        assert_eq!(node.with(NodeView::position), Some(Point::new(step, step)));
    }
    let removed = tree.surface_node(ids[2]).unwrap();
    tree.destroy_surface(ids[2]);
    assert!(!removed.is_alive());
    assert_eq!(tree.surface_for_node(&removed), None);
    assert_eq!(scene.root().children().len(), 9);
    drop(tree);
    assert!(scene.root().children().is_empty());
}

#[test]
fn synchronized_child_only_updates_actual_scene_on_parent_commit() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let parent = tree.create_surface();
    let child = tree.create_surface();
    let child_node = tree.surface_node(child).unwrap();
    let parent_node = tree.surface_node(parent).unwrap();
    let role = tree.create_subsurface(child, parent).unwrap();
    let b = buffer(Size::new(64, 32), PixelFormat::Bgrx8888);
    tree.set_position(role, Point::new(10, 20));
    attach(&mut tree, child, &b);
    assert_eq!(
        child_node.with(NodeView::parent),
        Some(Some(parent_node.clone()))
    );
    assert!(child_node.with(NodeView::geometry).unwrap().is_empty());
    assert!(!child_node.with(NodeView::is_visible).unwrap());
    attach(&mut tree, parent, &b);
    assert_eq!(
        child_node.with(NodeView::geometry),
        Some(Rect::new(10, 20, 64, 32))
    );
    assert!(child_node.with(NodeView::is_effectively_visible).unwrap());
    assert!(
        child_node
            .with(|n| n.behavior::<SurfaceNode>().unwrap().is_opaque())
            .unwrap()
    );
    assert!(tree.effectively_visible(child));
    tree.set_hidden(parent, true);
    assert!(!child_node.with(NodeView::is_effectively_visible).unwrap());
    assert!(!tree.effectively_visible(child));
    tree.set_hidden(parent, false);
    assert!(tree.effectively_visible(child));
}

#[test]
fn parent_sentinel_sets_actual_stacking_and_detached_owner_survives() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let parent = tree.create_surface();
    let a = tree.create_surface();
    let b = tree.create_surface();
    let ar = tree.create_subsurface(a, parent).unwrap();
    let br = tree.create_subsurface(b, parent).unwrap();
    let nr = tree.surface_node(parent).unwrap();
    let an = tree.surface_node(a).unwrap();
    let bn = tree.surface_node(b).unwrap();
    assert!(tree.place_below(br, parent));
    let shared = buffer(Size::new(32, 32), PixelFormat::Bgra8888);
    attach(&mut tree, a, &shared);
    attach(&mut tree, b, &shared);
    attach(&mut tree, parent, &shared);
    assert_eq!(
        nr.with(NodeView::children).unwrap(),
        [bn.clone(), an.clone()]
    );
    assert_eq!(nr.with(NodeView::children_below_parent), Some(1));
    tree.destroy_subsurface(ar);
    assert_eq!(an.with(NodeView::parent), Some(None));
    assert!(an.is_alive());
    assert!(!an.with(NodeView::is_visible).unwrap());
    let ar2 = tree.create_subsurface(a, parent).unwrap();
    assert_eq!(tree.surface_node(a), Some(an.clone()));
    assert_eq!(an.with(NodeView::parent), Some(Some(nr.clone())));
    tree.destroy_surface(parent);
    assert!(!nr.is_alive());
    assert!(an.is_alive() && bn.is_alive());
    assert_eq!(an.with(NodeView::parent), Some(None));
    assert_eq!(bn.with(NodeView::parent), Some(None));
    assert_eq!(tree.role_parent(ar2), None);
    assert_eq!(tree.role_parent(br), None);
    tree.destroy_surface(a);
    assert!(!an.is_alive());
}

struct ColorsVisible(Cell<bool>);
impl SurfaceObserver for ColorsVisible {
    fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_color_description_changed(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
        let node = tree.surface_node(id).unwrap();
        self.0.set(
            node.with(NodeView::has_non_default_color_description)
                .unwrap(),
        );
    }
}
#[test]
fn applied_color_mapping_and_damage_are_visible_to_observer() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let shared = buffer(Size::new(64, 32), PixelFormat::Bgra8888);
    let concrete = Rc::new(ColorsVisible(Cell::new(false)));
    let erased: Rc<dyn SurfaceObserver> = concrete.clone();
    tree.add_surface_observer(id, &erased).unwrap();
    attach(&mut tree, id, &shared);
    let node = tree.surface_node(id).unwrap();
    let previous = node.with(NodeView::content_revision).unwrap();
    let surface = tree.surface_mut(id).unwrap();
    surface.set_color_description(HDR);
    surface.set_crop(Some(RectF::new(4., 2., 16., 8.)));
    surface.set_viewport(Some(Size::new(32, 16)));
    tree.commit(id);
    assert!(concrete.0.get());
    assert_eq!(node.with(NodeView::geometry), Some(Rect::new(0, 0, 32, 16)));
    assert!(
        !node
            .with(|n| n
                .behavior::<SurfaceNode>()
                .unwrap()
                .texture_mapping()
                .is_identity())
            .unwrap()
    );
    assert!(!node.with(|n| n.damage_since(previous).is_empty()).unwrap());
    assert!(scene.has_color_managed_content(Rect::default()));
}

#[test]
fn hiding_discards_node_presentation_and_owner_removal_lookup() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let b = buffer(Size::new(32, 16), PixelFormat::Bgra8888);
    let result = Rc::new(Cell::new(None));
    tree.surface_mut(id)
        .unwrap()
        .request_presentation_callback({
            let result = result.clone();
            move |r: &PresentationResult| result.set(Some(r.presented))
        });
    attach(&mut tree, id, &b);
    let node = tree.surface_node(id).unwrap();
    assert!(
        node.with(|n| n
            .behavior::<SurfaceNode>()
            .unwrap()
            .presentation_content()
            .is_some())
            .unwrap()
    );
    tree.set_hidden(id, true);
    assert_eq!(result.get(), Some(false));
    assert!(
        node.with(|n| n
            .behavior::<SurfaceNode>()
            .unwrap()
            .presentation_content()
            .is_none())
            .unwrap()
    );
    assert!(tree.surface(id).unwrap().presentation_content().is_none());
}

struct ReparentOnDestroy {
    child: SurfaceId,
    old_role: lawn_compositor::compositor::sub_surface::SubSurfaceId,
    new_parent: SurfaceId,
}
impl SurfaceObserver for ReparentOnDestroy {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, _: SurfaceId) {
        tree.destroy_subsurface(self.old_role);
        tree.create_subsurface(self.child, self.new_parent).unwrap();
    }
}
#[test]
fn destroying_old_parent_does_not_detach_child_reparented_by_observer() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let old_parent = tree.create_surface();
    let new_parent = tree.create_surface();
    let child = tree.create_surface();
    let old_role = tree.create_subsurface(child, old_parent).unwrap();
    let child_node = tree.surface_node(child).unwrap();
    let new_node = tree.surface_node(new_parent).unwrap();
    let observer: Rc<dyn SurfaceObserver> = Rc::new(ReparentOnDestroy {
        child,
        old_role,
        new_parent,
    });
    tree.add_surface_observer(old_parent, &observer).unwrap();
    tree.destroy_surface(old_parent);
    assert_eq!(tree.parent_surface(child), Some(new_parent));
    assert_eq!(child_node.with(NodeView::parent), Some(Some(new_node)));
    assert_eq!(tree.surface_for_node(&child_node), Some(child));
}
