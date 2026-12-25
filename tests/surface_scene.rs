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
    assert_eq!(child_node.with(NodeView::parent), Some(None));
    assert!(child_node.with(NodeView::geometry).unwrap().is_empty());
    assert!(!child_node.with(NodeView::is_visible).unwrap());
    attach(&mut tree, parent, &b);
    assert_eq!(child_node.with(NodeView::parent), Some(Some(parent_node)));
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
    assert_eq!(an.with(NodeView::parent), Some(None));
    tree.commit(parent);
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
    assert_eq!(child_node.with(NodeView::parent), Some(None));
    tree.commit(new_parent);
    assert_eq!(child_node.with(NodeView::parent), Some(Some(new_node)));
    assert_eq!(tree.surface_for_node(&child_node), Some(child));
}

#[test]
fn original_background_blur_is_committed_persistent_surface_state() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let node = tree.surface_node(id).unwrap();
    let region = Rect::new(2, 3, 100, 80);
    let read = || {
        node.with(|n| n.behavior::<SurfaceNode>().unwrap().background_blur())
            .unwrap()
    };
    tree.surface_mut(id)
        .unwrap()
        .set_background_blur(region, 12);
    assert!(tree.surface(id).unwrap().background_blur_rect().is_empty());
    assert!(read().rect.is_empty());
    tree.commit(id);
    assert_eq!(tree.surface(id).unwrap().background_blur_rect(), region);
    assert_eq!(tree.surface(id).unwrap().background_blur_radius(), 12);
    assert_eq!(read().rect, region);
    tree.surface_mut(id).unwrap().set_buffer_scale(2);
    tree.commit(id);
    assert_eq!(read().rect, region);
    tree.set_surface_position(id, Point::new(100, 80));
    assert_eq!(read().rect, region);
    tree.surface_mut(id)
        .unwrap()
        .set_background_blur(Rect::default(), 0);
    assert_eq!(read().rect, region);
    tree.commit(id);
    assert!(read().rect.is_empty());
}

#[test]
fn source_region_blur_tracks_content_size_and_caps_complex_shape() {
    use lawn_toolkit::{base::region::Region, ui::geometry::PointF};
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let node = tree.surface_node(id).unwrap();
    let raw = Region::from_rects(&[Rect::new(-3, 1, 10, 5), Rect::new(10, 2, 10, 5)]);
    let b = buffer(Size::new(14, 8), PixelFormat::Bgra8888);
    tree.surface_mut(id)
        .unwrap()
        .set_background_blur_region(&raw);
    assert!(!tree.surface(id).unwrap().background_blur_is_region());
    attach(&mut tree, id, &b);
    let read = || {
        node.with(|n| n.behavior::<SurfaceNode>().unwrap().background_blur())
            .unwrap()
    };
    let s = tree.surface(id).unwrap();
    assert!(s.background_blur_is_region());
    assert_eq!(s.background_blur_rect(), Rect::new(0, 1, 14, 6));
    let shape = s.background_blur_shape();
    assert!(!shape.is_empty());
    assert!(shape.contains(PointF { x: 2., y: 2. }));
    assert!(shape.contains(PointF { x: 12., y: 4. }));
    assert!(!shape.contains(PointF { x: 8., y: 4. }));
    assert_eq!(read().shape, shape);
    let larger = buffer(Size::new(30, 12), PixelFormat::Bgra8888);
    attach(&mut tree, id, &larger);
    assert_eq!(read().rect, Rect::new(0, 1, 20, 6));
    let narrow = buffer(Size::new(7, 8), PixelFormat::Bgra8888);
    attach(&mut tree, id, &narrow);
    assert_eq!(read().rect, Rect::new(0, 1, 7, 5));
    assert!(read().shape.is_empty());
    // 256 distinct rects remain shaped; 257 use bounds (not a complex mask).
    let b = buffer(Size::new(520, 8), PixelFormat::Bgra8888);
    for count in [256, 257] {
        let rects: Vec<_> = (0..count).map(|i| Rect::new(i * 2, 0, 1, 1)).collect();
        let region = Region::from_rects(&rects);
        assert_eq!(region.rect_count(), count as usize);
        tree.surface_mut(id)
            .unwrap()
            .set_background_blur_region(&region);
        attach(&mut tree, id, &b);
        assert_eq!(read().rect, Rect::new(0, 0, count * 2 - 1, 1));
        assert_eq!(read().shape.is_empty(), count > 256);
    }
    tree.surface_mut(id)
        .unwrap()
        .set_background_blur(Rect::new(1, 1, 2, 2), 3);
    tree.commit(id);
    assert!(!tree.surface(id).unwrap().background_blur_is_region());
}

#[test]
fn source_background_shape_clips_curves_but_glass_keeps_lens_shape() {
    use lawn_compositor::render::glass::GlassParams;
    use lawn_toolkit::ui::{
        geometry::PointF,
        path::{ElementType, Path},
    };
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let point = |x, y| PointF { x, y };
    let mut path = Path::new();
    path.move_to(point(0., 0.));
    path.line_to(point(100., 0.));
    path.cubic_to(point(100., 30.), point(80., 60.), point(50., 70.));
    path.line_to(point(0., 60.));
    path.close();
    let surface = tree.surface_mut(id).unwrap();
    surface.set_background_blur_shape(path.clone());
    surface.set_background_blur(Rect::new(0, 0, 100, 60), 8);
    assert!(surface.background_blur_shape().is_empty());
    tree.commit(id);
    let shape = tree.surface(id).unwrap().background_blur_shape();
    assert!(!shape.is_empty());
    assert!(shape.contains(point(90., 10.)));
    assert!(!shape.contains(point(98., 55.)));
    assert!(shape.bounding_rect().bottom() <= 60.0001);
    assert!(
        shape
            .elements()
            .iter()
            .any(|e| e.kind == ElementType::CurveTo)
    );
    let node = tree.surface_node(id).unwrap();
    assert_eq!(
        node.with(|n| n.behavior::<SurfaceNode>().unwrap().background_blur().shape),
        Some(shape)
    );
    let s = tree.surface_mut(id).unwrap();
    s.set_glass(GlassParams {
        enabled: true,
        ..Default::default()
    });
    assert!(!s.glass().enabled);
    assert!(s.pending_glass().enabled);
    tree.commit(id);
    assert_eq!(tree.surface(id).unwrap().background_blur_shape(), path);
    tree.surface_mut(id)
        .unwrap()
        .set_glass(GlassParams::default());
    tree.commit(id);
    assert!(
        tree.surface(id)
            .unwrap()
            .background_blur_shape()
            .bounding_rect()
            .bottom()
            <= 60.0001
    );
}

#[test]
fn source_blur_path_operations_keep_holes_and_implicit_closing() {
    use lawn_toolkit::ui::{
        geometry::{PointF, RectF as UiRect},
        path::{FillRule, Path},
    };
    let mut s = lawn_compositor::compositor::surface::Surface::default();
    let mut p = Path::new();
    p.fill_rule = FillRule::EvenOdd;
    p.add_rect(UiRect {
        x: -3.,
        y: -3.,
        width: 20.,
        height: 20.,
    });
    p.add_rect(UiRect {
        x: 2.,
        y: 2.,
        width: 4.,
        height: 4.,
    });
    s.set_background_blur(Rect::new(0, 0, 10, 10), 0);
    s.set_background_blur_shape(p);
    s.commit();
    let shape = s.background_blur_shape();
    let point = |x, y| PointF { x, y };
    assert!(shape.contains(point(1., 1.)));
    assert!(!shape.contains(point(4., 4.)));
    assert!(shape.contains(point(9., 9.)));
    assert!(!shape.contains(point(11., 9.)));
    let mut p = Path::new();
    p.move_to(point(-2., 0.));
    p.line_to(point(8., 0.));
    p.line_to(point(8., 8.));
    s.set_background_blur_shape(p);
    s.commit();
    let shape = s.background_blur_shape();
    assert!(shape.contains(point(5., 1.)));
    assert!(!shape.contains(point(1., 7.)));
    assert!(!shape.contains(point(-1., 0.4)));
}

#[test]
fn source_glass_items_use_room_clips_opacity_threshold_and_pending_spread() {
    use lawn_compositor::render::glass::{BackdropItem, GlassParams};
    let mut s = lawn_compositor::compositor::surface::Surface::default();
    let room = RectF::new(0., 0., 20., 10.);
    let items = [
        BackdropItem {
            rect: RectF::new(10., 5., 50., 50.),
            clip: RectF::new(15., 6., 10., 4.),
            opacity: 1.,
            ..Default::default()
        },
        BackdropItem {
            rect: RectF::new(100., 100., 40., 40.),
            opacity: 0.001,
            ..Default::default()
        },
        BackdropItem {
            rect: RectF::new(70., 70., 5., 5.),
            clip: RectF::new(80., 80., 2., 2.),
            opacity: 1.,
            ..Default::default()
        },
    ];
    s.set_glass(GlassParams {
        aura_spread: 2.5,
        enabled: true,
        ..Default::default()
    });
    s.set_background_blur_items(&items, room);
    // The source computes bounds at the item request, not when a later
    // material request changes spread within the same commit.
    s.set_glass(GlassParams {
        aura_spread: 8.,
        enabled: true,
        ..Default::default()
    });
    assert!(s.background_blur_items().is_empty());
    s.commit();
    assert_eq!(s.background_blur_rect(), Rect::new(-3, -3, 31, 16));
    assert_eq!(s.background_blur_items(), &items);
    assert_eq!(s.glass().aura_spread, 8.);
    assert_eq!(s.background_blur_radius(), 0);
    s.set_background_blur_items(&[], room);
    s.commit();
    assert_eq!(s.background_blur_rect(), Rect::new(-8, -8, 36, 26));
    s.set_background_blur_items(&[], RectF::default());
    s.commit();
    assert!(s.background_blur_rect().is_empty());
}

#[test]
fn source_subsurface_and_content_glass_are_separate_and_clip_at_scene_boundary() {
    use lawn_compositor::render::glass::{BackdropItem, GlassParams};
    use lawn_toolkit::ui::{geometry::RectF as UiRect, path::Path};
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let node = tree.surface_node(id).unwrap();
    let b = buffer(Size::new(64, 32), PixelFormat::Bgra8888);
    attach(&mut tree, id, &b);
    let mut shape = Path::new();
    shape.add_rect(UiRect {
        x: -5.,
        y: 0.,
        width: 110.,
        height: 50.,
    });
    let fill = GlassParams {
        fill_tint: [0.3, 0.2, 0.1, 0.5],
        fill_mode: 3,
        ..Default::default()
    };
    let glass = GlassParams {
        enabled: true,
        ..Default::default()
    };
    let item = BackdropItem {
        rect: RectF::new(4., 3., 20., 14.),
        ..Default::default()
    };
    let s = tree.surface_mut(id).unwrap();
    s.set_background_blur(Rect::new(0, 0, 32, 16), 5);
    s.set_subsurface_blur(Rect::new(10, 4, 80, 48), 8);
    s.set_subsurface_blur_shape(shape);
    s.set_subsurface_blur_fill(fill);
    s.set_content_glass(std::slice::from_ref(&item), glass);
    assert!(s.subsurface_blur_rect().is_empty());
    assert!(s.content_glass_items().is_empty());
    tree.commit(id);
    let s = tree.surface(id).unwrap();
    assert_eq!(s.subsurface_blur_rect(), Rect::new(10, 4, 80, 48));
    assert_eq!(s.subsurface_blur_radius(), 8);
    assert_eq!(s.subsurface_blur_fill(), &fill);
    assert_eq!(s.content_glass(), &glass);
    assert_eq!(s.content_glass_items(), std::slice::from_ref(&item));
    let expected = s.subsurface_blur_shape();
    assert!(!expected.is_empty());
    node.with(|n| {
        let n = n.behavior::<SurfaceNode>().unwrap();
        assert_eq!(n.background_blur().rect, Rect::new(0, 0, 32, 16));
        let below = n.subsurface_blur();
        assert_eq!(below.rect, Rect::new(10, 4, 54, 28));
        assert_eq!(below.shape, expected);
        assert_eq!(below.glass, fill);
        assert_eq!(n.content_glass().items, vec![item.clone()]);
    });
    tree.surface_mut(id)
        .unwrap()
        .set_subsurface_blur(Rect::default(), 0);
    tree.commit(id);
    node.with(|n| {
        let n = n.behavior::<SurfaceNode>().unwrap();
        assert!(n.background_blur().rect.width() > 0);
        assert!(n.subsurface_blur().rect.is_empty());
        assert_eq!(n.content_glass().items.len(), 1);
    });
}

#[test]
fn source_glass_metadata_respects_synchronized_and_held_commit_boundaries() {
    use lawn_compositor::render::{glass::GlassParams, sync_fence::SyncFence};
    use std::{io::Write, os::unix::net::UnixStream};
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let parent = tree.create_surface();
    let child = tree.create_surface();
    let _role = tree.create_subsurface(child, parent).unwrap();
    let b = buffer(Size::new(32, 32), PixelFormat::Bgra8888);
    let (reader, mut writer) = UnixStream::pair().unwrap();
    let s = tree.surface_mut(child).unwrap();
    s.attach(Some(&b), Point::default());
    s.set_background_blur(Rect::new(1, 1, 20, 20), 2);
    s.set_glass(GlassParams {
        enabled: true,
        rim: 0.5,
        ..Default::default()
    });
    s.set_acquire_fence(SyncFence::new(reader.into()));
    tree.commit(child);
    tree.surface_mut(child)
        .unwrap()
        .set_background_blur(Rect::new(4, 4, 4, 4), 7);
    tree.commit(parent);
    assert!(
        tree.surface(child)
            .unwrap()
            .background_blur_rect()
            .is_empty()
    );
    writer.write_all(b"x").unwrap();
    tree.apply_ready_commits();
    assert_eq!(
        tree.surface(child).unwrap().background_blur_rect(),
        Rect::new(1, 1, 20, 20)
    );
    assert_eq!(tree.surface(child).unwrap().glass().rim, 0.5);
    let node = tree.surface_node(child).unwrap();
    assert_eq!(
        node.with(|n| n
            .behavior::<SurfaceNode>()
            .unwrap()
            .background_blur()
            .radius),
        Some(2)
    );
    tree.commit(child);
    assert_eq!(tree.surface(child).unwrap().background_blur_radius(), 2);
    tree.commit(parent);
    assert_eq!(tree.surface(child).unwrap().background_blur_radius(), 7);
}

#[test]
fn callback_only_pacing_does_not_complete_in_flight_generation_or_feedback() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let b = buffer(Size::new(32, 32), PixelFormat::Bgra8888);
    let viewport = Rect::new(0, 0, 200, 200);
    scene.set_size(viewport.size());
    let first = Rc::new(Cell::new(None));
    let second = Rc::new(Cell::new(None));
    let feedback = Rc::new(Cell::new(false));
    let a = first.clone();
    tree.surface_mut(id)
        .unwrap()
        .request_frame_callback(move |time| a.set(time));
    attach(&mut tree, id, &b);
    assert_eq!(tree.frame_demands(viewport), (true, false));
    tree.frame_submitted_for_output(viewport, 91);
    assert_eq!(first.get(), None);
    let b = second.clone();
    let f = feedback.clone();
    let surface = tree.surface_mut(id).unwrap();
    surface.request_frame_callback(move |time| b.set(time));
    surface.request_presentation_callback(move |_| f.set(true));
    tree.commit(id);
    assert_eq!(tree.frame_demands(viewport), (true, true));
    tree.complete_frame_callbacks_for_output(viewport, 100);
    assert_eq!(second.get(), Some(100));
    assert_eq!(first.get(), None);
    assert!(!feedback.get());
    assert_eq!(tree.frame_demands(viewport), (false, true));
    tree.surface_mut(id).unwrap().frame_drawn(101, 91);
    assert_eq!(first.get(), Some(101));
    assert!(!feedback.get());
}
