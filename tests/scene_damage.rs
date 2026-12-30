// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Original tests/damage_test.cpp scene coverage/blur history. Tests use
//! parent-owned scene nodes and the same original GLSL reach parameters.
use lawn_compositor::{
    compositor::{shm_pool::ShmPool, sub_surface::SurfaceHierarchy, surface::SurfaceBuffer},
    render::{
        damage::{K_BACKDROP_BLUR_SUPPORT, backdrop_reach, cover_samples},
        glass::{BackdropItem, GlassParams},
        output_render_context::OutputRenderContext,
        presentation::{PresentationContent, PresentationSubmission},
        renderer::{
            Color, KeptBackdrop, RenderState, Renderer, TextureUploader, set_opaque_backdrop,
        },
        texture::{PixelFormat, Texture, TextureMetadata},
    },
    scene::{
        damage_tracker::DamageTracker,
        node::{Node, NodeRef, NodeView},
        node_behavior::NodeBehavior,
        scene::Scene,
        surface_node::{Blur, SurfaceNode, SurfaceTexture},
    },
};
use lawn_toolkit::base::{
    geometry::{Point, Rect, RectF, Size},
    region::Region,
    transform::AffineTransform,
};
use std::{
    cell::Cell,
    rc::Rc,
    sync::{Mutex, MutexGuard},
};

// The original opaque-backdrop setting is process-wide. Keep these
// original style-changing tests isolated, like the single-threaded C++ suite.
static LOCK: Mutex<()> = Mutex::new(());
fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect::new(x, y, w, h)
}
fn region(rect: Rect) -> Region {
    Region::from(rect)
}
fn union(rects: &[Rect]) -> Region {
    Region::from_rects(rects)
}
fn grow(rect: Rect, by: i32) -> Rect {
    rect.adjusted(-by, -by, by, by)
}
fn update(tracker: &mut DamageTracker, root: &NodeView, viewport: Rect) -> Region {
    tracker.update(root, viewport, 1.0, 0, None)
}
fn add(root: &NodeView, geometry: Rect) -> NodeRef {
    let node = Node::default();
    node.set_geometry(geometry);
    root.add_child(node).unwrap()
}
fn add_blur(root: &NodeView, geometry: Rect, glass: GlassParams) -> NodeRef {
    let node = SurfaceNode::create("blur");
    node.set_geometry(geometry);
    SurfaceNode::set_background_blur(
        &node,
        Blur {
            rect: Rect::from(geometry.size()),
            radius: 12,
            glass,
            ..Default::default()
        },
    );
    root.add_child(node).unwrap()
}
fn move_to(node: &NodeRef, x: i32, y: i32) {
    node.with(|n| n.set_position(Point::new(x, y)));
}
fn damage(node: &NodeRef, rect: Rect) {
    node.with(|n| n.notify_damage(&region(rect)));
}

#[test]
fn old_new_removed_and_restored_coverage() {
    let _lock = lock();
    let scene = Scene::default();
    let viewport = r(0, 0, 400, 300);
    scene.set_size(viewport.size());
    let node = add(scene.root(), r(10, 20, 30, 40));
    let mut tracker = DamageTracker::default();
    assert_eq!(
        update(&mut tracker, scene.root(), viewport),
        region(viewport)
    );
    assert!(update(&mut tracker, scene.root(), viewport).is_empty());
    node.with(|n| n.set_geometry(r(20, 30, 50, 60)));
    assert_eq!(
        update(&mut tracker, scene.root(), viewport),
        union(&[r(10, 20, 30, 40), r(20, 30, 50, 60)])
    );
    node.with(|n| n.set_visible(false));
    assert_eq!(
        update(&mut tracker, scene.root(), viewport),
        region(r(20, 30, 50, 60))
    );
    node.with(|n| n.set_visible(true));
    assert_eq!(
        update(&mut tracker, scene.root(), viewport),
        region(r(20, 30, 50, 60))
    );
    let _owned = scene.root().remove_child(&node);
    assert_eq!(
        update(&mut tracker, scene.root(), viewport),
        region(r(20, 30, 50, 60))
    );
}

#[test]
fn outputs_retain_independent_content_history() {
    let _lock = lock();
    let root = Node::default();
    let node = add(&root, r(90, 0, 30, 40));
    let (mut left, mut right) = (DamageTracker::default(), DamageTracker::default());
    let (a, b) = (r(0, 0, 100, 100), r(100, 0, 100, 100));
    update(&mut left, &root, a);
    update(&mut right, &root, b);
    damage(&node, r(5, 2, 20, 3));
    assert_eq!(update(&mut left, &root, a), region(r(95, 2, 5, 3)));
    assert!(update(&mut left, &root, a).is_empty());
    assert_eq!(update(&mut right, &root, b), region(r(100, 2, 15, 3)));
    for i in 0..40 {
        damage(&node, r(0, i, 1, 1));
    }
    assert_eq!(update(&mut right, &root, b), region(r(100, 0, 20, 40)));
}

#[test]
fn parent_movement_and_stacking_damage_descendants() {
    let _lock = lock();
    let root = Node::default();
    let parent = Node::default();
    add(&parent, r(10, 20, 30, 40));
    let parent = root.add_child(parent).unwrap();
    let mut tracker = DamageTracker::default();
    let viewport = r(0, 0, 400, 300);
    update(&mut tracker, &root, viewport);
    move_to(&parent, 5, 6);
    assert_eq!(
        update(&mut tracker, &root, viewport),
        union(&[r(10, 20, 30, 40), r(15, 26, 30, 40)])
    );
    root.add_child(Node::default()).unwrap();
    update(&mut tracker, &root, viewport);
    root.raise(&parent);
    assert_eq!(
        update(&mut tracker, &root, viewport),
        region(r(15, 26, 30, 40))
    );
}

#[test]
fn blur_uses_complete_source_pixels() {
    let _lock = lock();
    let root = Node::default();
    let node = add_blur(&root, r(20, 20, 50, 50), GlassParams::default());
    let mut tracker = DamageTracker::default();
    let viewport = r(0, 0, 100, 100);
    update(&mut tracker, &root, viewport);
    damage(&node, r(2, 2, 1, 1));
    let damage = update(&mut tracker, &root, viewport);
    assert_eq!(damage, region(r(22, 22, 1, 1)));
    let sampled = grow(r(20, 20, 50, 50), K_BACKDROP_BLUR_SUPPORT + 2);
    assert_eq!(
        cover_samples(damage.bounding_rect(), &tracker.samples(None)),
        sampled
    );
}

#[test]
fn a_blur_reads_only_what_is_drawn_before_it() {
    let _lock = lock();
    let root = Node::default();
    let below = add(&root, r(500, 400, 10, 10));
    let first = add_blur(&root, r(0, 0, 100, 40), GlassParams::default());
    let second = add_blur(&root, r(150, 0, 100, 40), GlassParams::default());
    let above = add(&root, r(500, 400, 10, 10));
    let mut tracker = DamageTracker::default();
    let viewport = r(0, 0, 800, 600);
    update(&mut tracker, &root, viewport);
    let halo = K_BACKDROP_BLUR_SUPPORT + 2;
    let first_sample = grow(r(0, 0, 100, 40), halo);
    let second_sample = grow(r(150, 0, 100, 40), halo);
    let first_blurred = r(-1, -1, 102, 42);
    let second_blurred = r(149, -1, 102, 42);
    let reach = backdrop_reach(&GlassParams::default(), 1.0);
    let kept = |_| true;
    assert_eq!(tracker.samples(None), [first_sample, second_sample]);
    move_to(&above, 10, 50);
    assert_eq!(
        update(&mut tracker, &root, viewport),
        union(&[r(500, 400, 10, 10), r(10, 50, 10, 10)])
    );
    assert!(tracker.samples(Some(&kept)).is_empty());
    assert_eq!(
        tracker.kept_backdrops(&kept),
        [
            KeptBackdrop {
                owner: first.damage_id().value(),
                ..Default::default()
            },
            KeptBackdrop {
                owner: second.damage_id().value(),
                ..Default::default()
            }
        ]
    );
    move_to(&below, 10, 50);
    let first_changed = r(10, 50, 10, 10);
    let first_redone = grow(first_changed, reach.shown).intersected(first_blurred);
    let second_changed = first_redone.intersected(second_sample);
    let second_redone = grow(second_changed, reach.shown).intersected(second_blurred);
    assert_eq!(
        update(&mut tracker, &root, viewport),
        union(&[
            r(500, 400, 10, 10),
            first_changed,
            first_redone,
            second_redone
        ])
        .intersected(&region(viewport))
    );
    assert_eq!(
        tracker.samples(Some(&kept)),
        [
            grow(first_changed, reach.read).intersected(first_sample),
            grow(second_changed, reach.read).intersected(second_sample)
        ]
    );
    assert_eq!(
        tracker.kept_backdrops(&kept),
        [
            KeptBackdrop {
                owner: first.damage_id().value(),
                changed: first_changed,
                stale: false
            },
            KeptBackdrop {
                owner: second.damage_id().value(),
                changed: second_changed,
                stale: false
            }
        ]
    );
    move_to(&below, 600, 400);
    update(&mut tracker, &root, viewport);
    move_to(&below, 300, 100);
    update(&mut tracker, &root, viewport);
    let changed = r(300, 100, 10, 10);
    assert_eq!(
        tracker.samples(Some(&kept)),
        [grow(changed, reach.read).intersected(second_sample)]
    );
}

#[test]
fn blur_redoes_only_where_it_reads_a_change() {
    let _lock = lock();
    for enabled in [false, true] {
        let root = Node::default();
        let glass = GlassParams {
            enabled,
            ..Default::default()
        };
        let node = add_blur(&root, r(100, 100, 600, 400), glass);
        let beside = add(&root, r(720, 300, 10, 10));
        root.lower(&beside);
        let kept = |_| true;
        let mut tracker = DamageTracker::default();
        let viewport = r(0, 0, 1000, 800);
        update(&mut tracker, &root, viewport);
        move_to(&beside, 720, 320);
        let sampled = grow(r(100, 100, 600, 400), K_BACKDROP_BLUR_SUPPORT + 2);
        let reach = backdrop_reach(&glass, 1.0);
        let changed = r(720, 300, 10, 30);
        let redone = grow(changed, reach.shown).intersected(r(99, 99, 602, 402));
        assert_eq!(
            update(&mut tracker, &root, viewport),
            union(&[r(720, 300, 10, 10), r(720, 320, 10, 10), redone])
        );
        assert_eq!(
            tracker.samples(Some(&kept)),
            [grow(changed, reach.read).intersected(sampled)]
        );
        assert_eq!(
            tracker.kept_backdrops(&kept),
            [KeptBackdrop {
                owner: node.damage_id().value(),
                changed,
                stale: false
            }]
        );
        assert_eq!(tracker.samples(None), [sampled]);
        assert!(update(&mut tracker, &root, viewport).is_empty());
    }
}

#[test]
fn blur_repaints_when_what_it_reads_changes_out_of_sight() {
    let _lock = lock();
    let root = Node::default();
    let node = add_blur(&root, r(100, 100, 50, 50), GlassParams::default());
    let changed = Cell::new(false);
    let outside = |_, sampled| {
        if changed.get() {
            sampled
        } else {
            Rect::default()
        }
    };
    let mut tracker = DamageTracker::default();
    let viewport = r(0, 0, 400, 400);
    tracker.update(&root, viewport, 1.0, 0, Some(&outside));
    assert!(
        tracker
            .update(&root, viewport, 1.0, 0, Some(&outside))
            .is_empty()
    );
    changed.set(true);
    assert_eq!(
        tracker.update(&root, viewport, 1.0, 0, Some(&outside)),
        region(r(99, 99, 52, 52))
    );
    assert_eq!(
        tracker.samples(Some(&|_| true)),
        [grow(r(100, 100, 50, 50), K_BACKDROP_BLUR_SUPPORT + 2)]
    );
    assert!(tracker.kept_backdrops(&|_| true)[0].stale);
    assert_eq!(
        tracker.kept_backdrops(&|_| true)[0].owner,
        node.damage_id().value()
    );
}

#[test]
fn blur_redone_in_part_out_of_sight_repaints_only_that_part() {
    let _lock = lock();
    let root = Node::default();
    let node = add_blur(&root, r(100, 100, 600, 400), GlassParams::default());
    let outside = Cell::new(Rect::default());
    let changed = |owner, _| {
        assert_eq!(owner, node.damage_id().value());
        outside.get()
    };
    let mut tracker = DamageTracker::default();
    let viewport = r(0, 0, 1000, 800);
    tracker.update(&root, viewport, 1.0, 0, Some(&changed));
    assert!(
        tracker
            .update(&root, viewport, 1.0, 0, Some(&changed))
            .is_empty()
    );
    outside.set(r(720, 300, 100, 200));
    let changed_rect = r(720, 300, 72, 200);
    let reach = backdrop_reach(&GlassParams::default(), 1.0);
    let sampled = grow(r(100, 100, 600, 400), K_BACKDROP_BLUR_SUPPORT + 2);
    assert_eq!(
        tracker.update(&root, viewport, 1.0, 0, Some(&changed)),
        region(grow(changed_rect, reach.shown).intersected(r(99, 99, 602, 402)))
    );
    assert_eq!(
        tracker.samples(Some(&|_| true)),
        [grow(changed_rect, reach.read).intersected(sampled)]
    );
    assert_eq!(
        tracker.kept_backdrops(&|_| true),
        [KeptBackdrop {
            owner: node.damage_id().value(),
            changed: changed_rect,
            stale: false
        }]
    );
}

struct Retained {
    redraw: Cell<bool>,
}
impl NodeBehavior for Retained {
    fn redraws_subtree(&self, _: Rect, _: f64) -> bool {
        self.redraw.get()
    }
}
#[test]
fn blur_drawn_again_whole_reads_everything_again() {
    let _lock = lock();
    let root = Node::default();
    let retained_behavior = Rc::new(Retained {
        redraw: Cell::new(false),
    });
    let retained = Node::with_behavior("retained", retained_behavior.clone());
    add_blur(&retained, r(100, 100, 50, 50), GlassParams::default());
    let retained = root.add_child(retained).unwrap();
    let mut tracker = DamageTracker::default();
    let mut inner = DamageTracker::default();
    let viewport = r(0, 0, 400, 400);
    update(&mut tracker, &root, viewport);
    retained.with(|n| update(&mut inner, n, viewport));
    assert!(update(&mut tracker, &root, viewport).is_empty());
    retained_behavior.redraw.set(true);
    assert_eq!(
        update(&mut tracker, &root, viewport),
        region(r(99, 99, 52, 52))
    );
    assert_eq!(
        tracker.samples(Some(&|_| true)),
        [grow(r(100, 100, 50, 50), K_BACKDROP_BLUR_SUPPORT + 2)]
    );
    assert!(
        retained
            .with(|n| update(&mut inner, n, viewport))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn opaque_backdrop_skips_blur_damage_unless_exempt() {
    let _lock = lock();
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_opaque_backdrop(None);
        }
    }
    let _reset = Reset;
    let root = Node::default();
    let below = add(&root, r(20, 20, 10, 10));
    add_blur(&root, r(0, 0, 100, 100), GlassParams::default());
    let exempt = add_blur(
        &root,
        r(300, 0, 100, 100),
        GlassParams {
            enabled: true,
            ignores_opaque_backdrop: true,
            blur_sigma: 30.,
            displacement: 0.,
            chroma: 0.,
            ..Default::default()
        },
    );
    set_opaque_backdrop(Some(Color {
        r: 0.9,
        g: 0.9,
        b: 0.9,
        a: 1.0,
    }));
    let mut tracker = DamageTracker::default();
    let viewport = r(0, 0, 500, 300);
    update(&mut tracker, &root, viewport);
    assert_eq!(
        tracker.samples(None),
        [grow(r(300, 0, 100, 100), K_BACKDROP_BLUR_SUPPORT + 2)]
    );
    move_to(&below, 30, 20);
    assert_eq!(
        update(&mut tracker, &root, viewport),
        union(&[r(20, 20, 10, 10), r(30, 20, 10, 10)])
    );
    assert!(tracker.samples(Some(&|_| true)).is_empty());
    assert_eq!(
        tracker.kept_backdrops(&|_| true),
        [KeptBackdrop {
            owner: exempt.damage_id().value(),
            ..Default::default()
        }]
    );
    move_to(&below, 320, 20);
    assert!(update(&mut tracker, &root, viewport).intersects_rect(r(300, 0, 100, 100)));
    assert!(!tracker.samples(Some(&|_| true)).is_empty());
}

#[test]
fn partial_surface_blur_samples_only_its_blur_rect() {
    let _lock = lock();
    let root = Node::default();
    let video = add(&root, r(600, 100, 200, 150));
    let overlay = SurfaceNode::create("overlay");
    overlay.set_geometry(r(0, 0, 1200, 800));
    SurfaceNode::set_background_blur(
        &overlay,
        Blur {
            rect: r(0, 0, 200, 800),
            radius: 12,
            ..Default::default()
        },
    );
    let overlay = root.add_child(overlay).unwrap();
    let mut tracker = DamageTracker::default();
    let viewport = r(0, 0, 1200, 800);
    update(&mut tracker, &root, viewport);
    assert_eq!(
        tracker.samples(None),
        [grow(r(0, 0, 200, 800), K_BACKDROP_BLUR_SUPPORT + 2)]
    );
    move_to(&video, 610, 100);
    assert_eq!(
        update(&mut tracker, &root, viewport),
        union(&[r(600, 100, 200, 150), r(610, 100, 200, 150)])
    );
    assert!(tracker.samples(Some(&|_| true)).is_empty());
    assert_eq!(
        tracker.kept_backdrops(&|_| true),
        [KeptBackdrop {
            owner: overlay.damage_id().value(),
            ..Default::default()
        }]
    );
}

struct Filter;
impl NodeBehavior for Filter {
    fn requires_full_repaint(&self) -> bool {
        true
    }
}
#[test]
fn full_repaint_stays_on_outputs_it_draws_on() {
    let _lock = lock();
    let root = Node::default();
    let filter = Node::with_behavior("filter", Rc::new(Filter));
    filter.set_geometry(r(10, 10, 50, 50));
    let node = root.add_child(filter).unwrap();
    let (mut left, mut right) = (DamageTracker::default(), DamageTracker::default());
    let (a, b) = (r(0, 0, 100, 100), r(100, 0, 100, 100));
    update(&mut left, &root, a);
    update(&mut right, &root, b);
    damage(&node, r(0, 0, 1, 1));
    assert_eq!(update(&mut left, &root, a), region(a));
    assert!(update(&mut right, &root, b).is_empty());
    move_to(&node, 80, 10);
    assert_eq!(update(&mut left, &root, a), region(a));
    assert_eq!(update(&mut right, &root, b), region(b));
}

#[test]
fn rotated_blur_does_not_repaint_for_other_output_damage() {
    let _lock = lock();
    let root = Node::default();
    let moving = add(&root, r(5, 5, 20, 20));
    let behind = add(&root, r(120, 10, 40, 40));
    add_blur(&root, r(140, 20, 30, 30), GlassParams::default());
    let viewport = r(100, 0, 100, 100);
    let mut tracker = DamageTracker::default();
    assert_eq!(
        tracker.update(&root, viewport, 1., 1, None),
        region(viewport)
    );
    damage(&moving, r(2, 2, 2, 2));
    assert!(!tracker.has_damage(&root, viewport, 1., 1));
    assert!(tracker.update(&root, viewport, 1., 1, None).is_empty());
    damage(&behind, r(21, 11, 2, 2));
    assert!(tracker.has_damage(&root, viewport, 1., 1));
    assert_eq!(
        tracker.update(&root, viewport, 1., 1, None),
        region(viewport)
    );
    assert!(!tracker.has_damage(&root, viewport, 1., 1));
    assert_eq!(
        tracker.update(&root, viewport, 2., 1, None),
        region(viewport)
    );
    assert_eq!(
        tracker.update(&root, viewport, 2., 2, None),
        region(viewport)
    );
}

#[test]
fn glass_change_over_blur_repaints_and_keeps_the_blur() {
    let _lock = lock();
    let root = Node::default();
    let mut glass = GlassParams {
        enabled: true,
        ..Default::default()
    };
    let node = SurfaceNode::create("glass");
    node.set_geometry(r(100, 100, 300, 200));
    let mut item = BackdropItem {
        rect: RectF::new(0., 0., 300., 200.),
        ..Default::default()
    };
    SurfaceNode::set_background_blur(
        &node,
        Blur {
            rect: r(0, 0, 300, 200),
            glass,
            items: vec![item.clone()],
            ..Default::default()
        },
    );
    let node = root.add_child(node).unwrap();
    let mut tracker = DamageTracker::default();
    let viewport = r(0, 0, 800, 600);
    update(&mut tracker, &root, viewport);
    item.opacity = 0.5;
    item.glass = Some(GlassParams {
        displacement: 12.,
        ..glass
    });
    glass.tint_alpha = 0.3;
    node.with(|n| {
        SurfaceNode::set_background_blur(
            n,
            Blur {
                rect: r(0, 0, 300, 200),
                glass,
                items: vec![item.clone()],
                ..Default::default()
            },
        )
    });
    assert_eq!(
        update(&mut tracker, &root, viewport),
        region(r(100, 100, 300, 200))
    );
    assert!(tracker.samples(Some(&|_| true)).is_empty());
    assert_eq!(
        tracker.kept_backdrops(&|_| true),
        [KeptBackdrop {
            owner: node.damage_id().value(),
            ..Default::default()
        }]
    );
    glass.blur_sigma = 3.;
    node.with(|n| {
        SurfaceNode::set_background_blur(
            n,
            Blur {
                rect: r(0, 0, 300, 200),
                glass,
                items: vec![item],
                ..Default::default()
            },
        )
    });
    update(&mut tracker, &root, viewport);
    assert_eq!(tracker.samples(Some(&|_| true)).len(), 1);
    assert_eq!(
        tracker.kept_backdrops(&|_| true),
        [KeptBackdrop {
            owner: node.damage_id().value(),
            stale: true,
            ..Default::default()
        }]
    );
}

#[test]
fn reflecting_item_repaints_its_top_edge_when_the_far_source_changes() {
    let _lock = lock();
    for content in [false, true] {
        let root = Node::default();
        let viewport = r(0, 0, 300, 300);
        let below = add(&root, viewport);
        let panel = SurfaceNode::create("glass");
        panel.set_geometry(r(40, 40, 160, 100));
        let glass = GlassParams {
            enabled: true,
            displacement: 0.,
            ..Default::default()
        };
        let item = BackdropItem {
            rect: RectF::new(0., 0., 160., 80.),
            glass: Some(GlassParams {
                rim: 1.,
                rim_style: lawn_compositor::render::glass::GlassRim::Reflection,
                ..glass
            }),
            ..Default::default()
        };
        if content {
            SurfaceNode::set_content_glass(&panel, &[item], glass);
        } else {
            SurfaceNode::set_background_blur(
                &panel,
                Blur {
                    rect: item.rect.to_enclosing_rect(),
                    items: vec![item],
                    glass,
                    ..Default::default()
                },
            );
        }
        root.add_child(panel).unwrap();
        let mut tracker = DamageTracker::default();
        update(&mut tracker, &root, viewport);
        // At the straight top rim the shader samples the opposite side,
        // four pixels beyond this 80px-high item: y=40+80+4.
        damage(&below, r(118, 123, 5, 3));
        assert!(
            update(&mut tracker, &root, viewport).contains(Point::new(120, 40)),
            "content glass: {content}"
        );
    }
}

#[test]
fn moving_lens_repaints_where_it_was_and_is_and_keeps_background_blur() {
    let _lock = lock();
    let root = Node::default();
    let glass = GlassParams {
        enabled: true,
        ..Default::default()
    };
    let node = SurfaceNode::create("glass");
    node.set_geometry(r(100, 100, 300, 200));
    let mut item = BackdropItem {
        rect: RectF::new(0., 0., 300., 200.),
        ..Default::default()
    };
    SurfaceNode::set_background_blur(
        &node,
        Blur {
            rect: r(0, 0, 300, 200),
            glass,
            items: vec![item.clone()],
            ..Default::default()
        },
    );
    let lens = GlassParams {
        enabled: true,
        sample_reach: 20.,
        ..Default::default()
    };
    let mut knob = BackdropItem {
        rect: RectF::new(10., 10., 30., 20.),
        ..Default::default()
    };
    SurfaceNode::set_content_glass(&node, &[knob.clone()], lens);
    let node = root.add_child(node).unwrap();
    let mut tracker = DamageTracker::default();
    let viewport = r(0, 0, 800, 600);
    update(&mut tracker, &root, viewport);
    knob.rect = RectF::new(50., 10., 30., 20.);
    node.with(|n| SurfaceNode::set_content_glass(n, &[knob], lens));
    let moved = update(&mut tracker, &root, viewport);
    assert!(moved.contains(Point::new(115, 115)));
    assert!(moved.contains(Point::new(165, 115)));
    assert!(!moved.contains(Point::new(350, 250)));
    assert_eq!(
        tracker.samples(Some(&|_| true)),
        [grow(r(150, 110, 30, 20), 22)]
    );
    let backdrops = tracker.kept_backdrops(&|_| true);
    assert_eq!(backdrops.len(), 2);
    assert!(!backdrops[0].stale && backdrops[1].stale);
    // A material change over the background does not invalidate its capture.
    item.opacity = 0.5;
    node.with(|n| {
        SurfaceNode::set_background_blur(
            n,
            Blur {
                rect: r(0, 0, 300, 200),
                glass,
                items: vec![item],
                ..Default::default()
            },
        )
    });
    assert_eq!(
        update(&mut tracker, &root, viewport),
        region(r(100, 100, 300, 200))
    );
    for sample in tracker.samples(Some(&|_| true)) {
        assert!(grow(r(150, 110, 30, 20), 22).contains_rect(sample));
    }

    node.with(|n| SurfaceNode::set_content_glass(n, &[], lens));
    assert_eq!(
        update(&mut tracker, &root, viewport),
        region(r(150, 110, 30, 20))
    );
}

#[derive(Default)]
struct Recorder {
    state: RenderState,
    damage: Vec<Region>,
    scopes: Vec<u64>,
    actual_clip: Option<Rect>,
    texture_draws: Vec<Rect>,
    color_draws: Vec<Rect>,
    failures: usize,
    on_fill: Option<Box<dyn FnOnce()>>,
}
impl Renderer for Recorder {
    fn state(&self) -> &RenderState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut RenderState {
        &mut self.state
    }
    fn viewport_size(&self) -> Size {
        let native = self.state.output_context().native_target_size;
        if native.is_empty() {
            Size::new(400, 300)
        } else {
            native
        }
    }
    fn clear(&mut self, _: Color) {}
    fn fill_rect(&mut self, rect: Rect, _: Color) {
        self.color_draws.push(rect);
        if let Some(callback) = self.on_fill.take() {
            callback();
        }
    }
    fn fail_frame(&mut self) {
        self.failures += 1;
    }
    fn draw_texture(&mut self, _: &dyn Texture, rect: Rect, _: f32) {
        self.texture_draws.push(rect);
    }
    fn draw_texture_mapped(&mut self, _: &dyn Texture, rect: Rect, _: f32, _: &AffineTransform) {
        self.texture_draws.push(rect);
    }
    fn prepare_damage(&mut self, damage: &Region, _: &[Rect]) {
        self.damage.push(damage.clone());
        self.state.paint_clip = self.actual_clip;
    }
    fn begin_backdrop_pass(&mut self, scope: u64, _: &[KeptBackdrop]) {
        assert_eq!(scope, self.state.backdrop_scope);
        self.scopes.push(scope);
    }
}

#[test]
fn checking_for_damage_leaves_history_alone_and_capture_does_not_consume() {
    let _lock = lock();
    let scene = Scene::default();
    scene.set_size(Size::new(400, 300));
    let left = add(scene.root(), r(10, 20, 30, 40));
    let right = add(scene.root(), r(300, 20, 30, 40));
    let mut renderer = Recorder::default();
    let context = OutputRenderContext {
        output_id: "left".into(),
        logical_viewport: r(0, 0, 200, 300),
        ..Default::default()
    };
    renderer.set_output_context(context.clone());
    assert!(scene.has_damage(&context));
    scene.render(&mut renderer);
    assert!(!scene.has_damage(&context));
    move_to(&right, 310, 20);
    assert!(!scene.has_damage(&context));
    move_to(&left, 20, 20);
    assert!(scene.has_damage(&context));
    assert!(scene.has_damage(&context));
    renderer.state.capturing = true;
    scene.render(&mut renderer);
    assert!(scene.has_damage(&context));
    renderer.state.capturing = false;
    scene.render(&mut renderer);
    assert!(!scene.has_damage(&context));
    assert_eq!(renderer.damage.len(), 2);
    assert_eq!(renderer.scopes.len(), 2);
    assert_eq!(renderer.scopes[0], renderer.scopes[1]);
    assert_eq!(renderer.state.backdrop_scope, 0);
}

#[derive(Default)]
struct TestTexture {
    metadata: TextureMetadata,
    size: Size,
}
impl Texture for TestTexture {
    fn metadata(&self) -> &TextureMetadata {
        &self.metadata
    }
    fn size(&self) -> Size {
        self.size
    }
}
#[test]
fn original_scene_removes_presentation_for_fully_covered_content() {
    let _lock = lock();
    let scene = Scene::default();
    scene.set_size(Size::new(400, 300));
    let mut contents = Vec::new();
    for (geometry, opaque) in [(r(50, 50, 100, 100), false), (r(0, 0, 400, 300), true)] {
        let node = SurfaceNode::create("client");
        node.set_geometry(geometry);
        SurfaceNode::set_texture(
            &node,
            Some(SurfaceTexture::Texture(Rc::new(TestTexture {
                size: geometry.size(),
                ..Default::default()
            }))),
        );
        SurfaceNode::set_opaque(&node, opaque);
        let content = Rc::new(PresentationContent::default());
        node.behavior::<SurfaceNode>()
            .unwrap()
            .set_presentation_content(Some(content.clone()));
        contents.push(content);
        scene.root().add_child(node).unwrap();
    }
    let mut renderer = Recorder::default();
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: r(0, 0, 400, 300),
        ..Default::default()
    });
    renderer.state.presentation_submission = Some(PresentationSubmission::default());
    scene.render(&mut renderer);
    let submission = renderer.state.presentation_submission.as_ref().unwrap();
    assert!(!submission.contains(Some(&contents[0])));
    assert!(submission.contains(Some(&contents[1])));
}

#[allow(unsafe_code)]
fn shm(size: Size) -> Rc<dyn SurfaceBuffer> {
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"lawn-damage-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    let bytes = size.width * size.height * 4;
    file.set_len(bytes as u64).unwrap();
    let pool = ShmPool::create(file.into(), bytes).unwrap();
    Rc::new(
        pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgrx8888)
            .unwrap(),
    )
}
struct Upload;
#[allow(unsafe_code)]
impl TextureUploader for Upload {
    unsafe fn create_texture(
        &mut self,
        size: Size,
        _: *const u8,
        _: usize,
        _: i32,
        _: PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        Some(Box::new(TestTexture {
            size,
            ..Default::default()
        }))
    }
    unsafe fn update_texture(
        &mut self,
        _: &dyn Texture,
        _: *const u8,
        _: usize,
        _: i32,
        _: PixelFormat,
        _: &Region,
    ) -> bool {
        true
    }
}
#[test]
fn synchronized_surface_damage_waits_for_parent_and_survives_upload() {
    let _lock = lock();
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let parent = tree.create_surface();
    let child = tree.create_surface();
    tree.create_subsurface(child, parent).unwrap();
    let buffer = shm(Size::new(64, 64));
    let s = tree.surface_mut(child).unwrap();
    s.attach(Some(&buffer), Point::default());
    s.set_buffer_scale(2);
    tree.commit(child);
    tree.surface_mut(parent)
        .unwrap()
        .attach(Some(&buffer), Point::default());
    tree.commit(parent);
    tree.update_surface_textures(&mut Upload, None);
    let mut tracker = DamageTracker::default();
    let viewport = r(0, 0, 100, 100);
    update(&mut tracker, scene.root(), viewport);
    let s = tree.surface_mut(child).unwrap();
    s.damage_buffer(r(4, 6, 8, 10));
    s.attach(Some(&buffer), Point::default());
    tree.commit(child);
    assert!(update(&mut tracker, scene.root(), viewport).is_empty());
    tree.commit(parent);
    tree.update_surface_textures(&mut Upload, None);
    assert_eq!(
        update(&mut tracker, scene.root(), viewport),
        region(r(1, 2, 6, 7))
    );
    let s = tree.surface_mut(child).unwrap();
    s.set_buffer_scale(1);
    s.attach(Some(&buffer), Point::default());
    s.damage_buffer(r(40, 40, 2, 2));
    tree.commit(child);
    let s = tree.surface_mut(child).unwrap();
    s.set_buffer_scale(2);
    s.attach(Some(&buffer), Point::default());
    tree.commit(child);
    assert!(update(&mut tracker, scene.root(), viewport).is_empty());
    tree.commit(parent);
    tree.update_surface_textures(&mut Upload, None);
    assert_eq!(
        update(&mut tracker, scene.root(), viewport),
        region(r(0, 0, 32, 32))
    );
}

struct SubsurfaceDamageFixture {
    scene: Scene,
    tree: SurfaceHierarchy,
    parent: lawn_compositor::compositor::sub_surface::SurfaceId,
    child: lawn_compositor::compositor::sub_surface::SurfaceId,
    sub: lawn_compositor::compositor::sub_surface::SubSurfaceId,
    child_buffer: Rc<dyn SurfaceBuffer>,
    _parent_buffer: Rc<dyn SurfaceBuffer>,
    tracker: DamageTracker,
    viewport: Rect,
}
impl SubsurfaceDamageFixture {
    fn new(synchronized: bool) -> Self {
        let scene = Scene::default();
        let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
        let parent = tree.create_surface();
        let child = tree.create_surface();
        let sub = tree.create_subsurface(child, parent).unwrap();
        tree.set_commit_behavior(sub, synchronized);
        let parent_buffer = shm(Size::new(256, 512));
        let child_buffer = shm(Size::new(64, 128));
        tree.surface_mut(child)
            .unwrap()
            .attach(Some(&child_buffer), Point::default());
        tree.commit(child);
        tree.surface_mut(parent)
            .unwrap()
            .attach(Some(&parent_buffer), Point::default());
        tree.commit(parent);
        tree.update_surface_textures(&mut Upload, None);
        // Both resources remain protocol-owned while this fixture exercises
        // repeated damage, like the original fixture. The scene's SHM texture
        // retains its own copy independently of the wl_buffer.
        Self {
            scene,
            tree,
            parent,
            child,
            sub,
            child_buffer,
            _parent_buffer: parent_buffer,
            tracker: DamageTracker::default(),
            viewport: r(0, 0, 400, 600),
        }
    }
    fn update(&mut self) -> Region {
        self.tree.update_surface_textures(&mut Upload, None);
        update(&mut self.tracker, self.scene.root(), self.viewport)
    }
    fn damage_child(&mut self, rect: Rect) {
        self.tree.surface_mut(self.child).unwrap().damage(rect);
    }
}
fn approx(actual: Region, expected: Rect) -> bool {
    actual.bounding_rect().contains_rect(expected)
        && grow(expected, 1).contains_rect(actual.bounding_rect())
}

#[test]
fn subsurface_damage_aggregation() {
    let _lock = lock();
    let mut f = SubsurfaceDamageFixture::new(true);
    let viewport = f.viewport;
    assert_eq!(f.update(), region(viewport));
    f.damage_child(r(32, 32, 16, 16));
    f.tree.commit(f.child);
    f.tree.commit(f.parent);
    assert!(approx(f.update(), r(32, 32, 16, 16)));
    f.tree
        .surface_mut(f.parent)
        .unwrap()
        .damage(r(0, 0, 16, 16));
    f.tree.commit(f.parent);
    let damage = f.update();
    assert!(approx(damage.clone(), r(0, 0, 16, 16)));
    assert!(!damage.intersects_rect(r(32, 32, 16, 16)));
}

#[test]
fn subsurface_damage_synchronized_commit_behavior() {
    let _lock = lock();
    let mut f = SubsurfaceDamageFixture::new(true);
    f.update();
    let child = f.child;
    f.damage_child(r(32, 32, 16, 16));
    assert_eq!(
        f.tree.surface(child).unwrap().pending_damage(),
        &region(r(32, 32, 16, 16))
    );
    f.tree.commit(child);
    assert!(f.tree.surface(child).unwrap().pending_damage().is_empty());
    assert!(f.update().is_empty());
    f.damage_child(r(0, 0, 16, 16));
    f.tree.commit(f.parent);
    let damage = f.update();
    assert!(approx(damage.clone(), r(32, 32, 16, 16)));
    assert!(!damage.intersects_rect(r(0, 0, 16, 16)));
    assert_eq!(
        f.tree.surface(child).unwrap().pending_damage(),
        &region(r(0, 0, 16, 16))
    );
}

#[test]
fn subsurface_damage_desynchronized_commit_behavior() {
    let _lock = lock();
    let mut f = SubsurfaceDamageFixture::new(false);
    f.update();
    f.damage_child(r(32, 32, 16, 16));
    f.tree.commit(f.child);
    assert!(f.tree.surface(f.child).unwrap().pending_damage().is_empty());
    assert!(approx(f.update(), r(32, 32, 16, 16)));
}

#[test]
fn subsurface_reorder_damages_only_when_order_changes() {
    let _lock = lock();
    let mut f = SubsurfaceDamageFixture::new(true);
    let sibling = f.tree.create_surface();
    let sibling_sub = f.tree.create_subsurface(sibling, f.parent).unwrap();
    f.tree.set_position(sibling_sub, Point::new(100, 0));
    f.tree
        .surface_mut(sibling)
        .unwrap()
        .attach(Some(&f.child_buffer), Point::default());
    f.tree.commit(sibling);
    f.tree.commit(f.parent);
    f.update();
    assert!(f.tree.place_above(sibling_sub, f.child));
    assert!(f.tree.place_below(f.sub, sibling));
    f.tree.commit(f.parent);
    assert!(f.update().is_empty());
    assert!(f.tree.place_below(sibling_sub, f.child));
    f.tree.commit(f.parent);
    assert!(!f.update().is_empty());
}

#[test]
fn removing_subsurface_damages_only_where_it_was() {
    let _lock = lock();
    let mut f = SubsurfaceDamageFixture::new(true);
    f.tree.set_position(f.sub, Point::new(20, 10));
    f.tree.commit(f.parent);
    f.update();
    f.tree.destroy_subsurface(f.sub);
    assert!(
        f.tree
            .surface(f.parent)
            .unwrap()
            .pending_damage()
            .is_empty()
    );
    assert_eq!(f.update(), region(r(20, 10, 64, 128)));
    assert!(f.update().is_empty());
}

struct Occluder {
    opaque: Cell<bool>,
}
impl NodeBehavior for Occluder {
    fn occludes_viewport(&self, node: &NodeView, viewport: Rect) -> bool {
        self.opaque.get() && node.absolute_geometry().contains_rect(viewport)
    }
}
#[test]
fn opaque_sibling_excludes_lower_damage_and_blurs_but_keeps_history() {
    let _lock = lock();
    let root = Node::default();
    let viewport = r(0, 0, 400, 300);
    let below = Node::default();
    let blurred = add_blur(&below, r(50, 50, 100, 100), GlassParams::default());
    root.add_child(below).unwrap();
    let opaque = Rc::new(Occluder {
        opaque: Cell::new(true),
    });
    let cover = Node::with_behavior("cover", opaque.clone());
    cover.set_geometry(viewport);
    let video = add(&cover, r(0, 40, 400, 200));
    let cover = root.add_child(cover).unwrap();
    let mut tracker = DamageTracker::default();
    update(&mut tracker, &root, viewport);
    assert!(tracker.samples(None).is_empty());
    damage(&video, r(0, 0, 400, 200));
    assert_eq!(
        update(&mut tracker, &root, viewport),
        region(r(0, 40, 400, 200))
    );
    damage(&blurred, r(0, 0, 10, 10));
    assert!(update(&mut tracker, &root, viewport).is_empty());
    opaque.opaque.set(false);
    cover.with(NodeView::notify_changed);
    assert_eq!(update(&mut tracker, &root, viewport), region(viewport));
    assert_eq!(
        tracker.samples(None),
        [grow(r(50, 50, 100, 100), K_BACKDROP_BLUR_SUPPORT + 2)]
    );
}

#[test]
fn retained_viewport_tracks_only_its_selected_child_range() {
    let _lock = lock();
    let root = Node::default();
    let a = add(&root, r(0, 0, 20, 20));
    let b = add(&root, r(40, 0, 20, 20));
    let viewport = r(0, 0, 100, 100);
    let mut tracker = DamageTracker::new(true);
    tracker.set_child_range(1, 2);
    assert_eq!(update(&mut tracker, &root, viewport), region(viewport));
    damage(&a, r(1, 1, 2, 2));
    assert!(!tracker.has_damage(&root, viewport, 1., 0));
    assert!(update(&mut tracker, &root, viewport).is_empty());
    damage(&b, r(1, 1, 2, 2));
    assert_eq!(
        update(&mut tracker, &root, viewport),
        region(r(41, 1, 2, 2))
    );
}
#[test]
fn scene_outputs_use_separate_stable_backdrop_scopes() {
    let _lock = lock();
    let scene = Scene::default();
    scene.set_size(Size::new(800, 300));
    add_blur(scene.root(), r(0, 0, 100, 100), GlassParams::default());
    let left = OutputRenderContext {
        output_id: "left".into(),
        logical_viewport: r(0, 0, 400, 300),
        ..Default::default()
    };
    let right = OutputRenderContext {
        output_id: "right".into(),
        logical_viewport: r(400, 0, 400, 300),
        ..Default::default()
    };
    let mut renderer = Recorder::default();
    renderer.set_output_context(left.clone());
    scene.render(&mut renderer);
    renderer.set_output_context(right.clone());
    scene.render(&mut renderer);
    renderer.set_output_context(left.clone());
    scene.render(&mut renderer);
    assert_ne!(renderer.scopes[0], renderer.scopes[1]);
    assert_eq!(renderer.scopes[0], renderer.scopes[2]);
    assert_eq!(renderer.state.backdrop_scope, 0);
    assert!(!scene.has_damage(&left) && !scene.has_damage(&right));
}

#[test]
fn display_damage_debt_survives_discarded_and_queued_frames_without_spanning_gaps() {
    let _lock = lock();
    let scene = Scene::default();
    scene.set_size(Size::new(400, 300));
    let node = add(scene.root(), r(0, 0, 400, 300));
    let mut renderer = Recorder::default();
    let mut context = OutputRenderContext {
        output_id: "queued-output".into(),
        logical_viewport: r(0, 0, 400, 300),
        frame: 1,
        ..Default::default()
    };
    renderer.set_output_context(context.clone());
    scene.render(&mut renderer);
    assert!(scene.has_damage(&context));
    assert!(scene.accept_frame(&context.output_id, 1));
    assert!(!scene.has_damage(&context));
    assert!(scene.present_frame(&context.output_id, 1));
    let a = r(10, 20, 2, 3);
    let b = r(350, 250, 2, 3);
    node.with(|node| node.notify_damage(&region(a)));
    context.frame = 2;
    renderer.set_output_context(context.clone());
    scene.render(&mut renderer);
    assert_eq!(*renderer.damage.last().unwrap(), region(a));
    assert!(scene.accept_frame(&context.output_id, 2));
    assert!(!scene.has_damage(&context));
    node.with(|node| node.notify_damage(&region(b)));
    context.frame = 3;
    renderer.set_output_context(context.clone());
    scene.render(&mut renderer);
    let debt = region(a).united(&region(b));
    assert_eq!(*renderer.damage.last().unwrap(), debt);
    assert!(!debt.intersects_rect(r(100, 100, 10, 10)));
    assert!(scene.accept_frame(&context.output_id, 3));
    assert!(scene.discard_frame(&context.output_id, 2));
    assert!(!scene.has_damage(&context)); // newer accepted image covers both
    assert!(scene.discard_frame(&context.output_id, 3));
    assert!(scene.has_damage(&context));
    assert!(!scene.present_frame(&context.output_id, 2)); // stale page flip
    context.frame = 4;
    renderer.set_output_context(context.clone());
    scene.render(&mut renderer);
    assert_eq!(*renderer.damage.last().unwrap(), debt);
    assert!(scene.accept_frame(&context.output_id, 4));
    assert!(scene.present_frame(&context.output_id, 4));
    assert!(!scene.has_damage(&context));
}

#[test]
fn older_presentation_does_not_pay_newer_debt_and_direct_scanout_can_settle_it() {
    let _lock = lock();
    let scene = Scene::default();
    scene.set_size(Size::new(200, 100));
    let node = add(scene.root(), r(0, 0, 200, 100));
    let mut context = OutputRenderContext {
        output_id: "scanout".into(),
        logical_viewport: r(0, 0, 200, 100),
        frame: 20,
        ..Default::default()
    };
    scene.stage_scanout(&context);
    assert!(scene.accept_frame(&context.output_id, 20));
    node.with(|node| node.notify_damage(&region(r(5, 5, 5, 5))));
    context.frame = 21;
    scene.stage_scanout(&context);
    assert!(scene.present_frame(&context.output_id, 20));
    assert!(scene.has_damage(&context)); // 21 did not present
    assert!(scene.discard_frame(&context.output_id, 21));
    assert!(scene.has_damage(&context));
    context.frame = 22;
    scene.stage_scanout(&context);
    assert!(scene.accept_frame(&context.output_id, 22));
    assert!(scene.present_frame(&context.output_id, 22));
    assert!(!scene.has_damage(&context));
    let other = OutputRenderContext {
        output_id: "other".into(),
        ..context.clone()
    };
    assert!(scene.has_damage(&other));
    scene.forget_output(&context.output_id);
    assert!(scene.has_damage(&context));
}

#[test]
fn spanning_surface_covered_only_on_one_output_has_feedback_only_on_other() {
    let _lock = lock();
    let scene = Scene::default();
    scene.set_size(Size::new(200, 100));
    let mut contents = Vec::new();
    for (geometry, opaque) in [(r(80, 10, 100, 80), false), (r(0, 0, 100, 100), true)] {
        let node = SurfaceNode::create("spanning");
        node.set_geometry(geometry);
        SurfaceNode::set_texture(
            &node,
            Some(SurfaceTexture::Texture(Rc::new(TestTexture {
                size: geometry.size(),
                ..Default::default()
            }))),
        );
        SurfaceNode::set_opaque(&node, opaque);
        let content = Rc::new(PresentationContent::default());
        node.behavior::<SurfaceNode>()
            .unwrap()
            .set_presentation_content(Some(content.clone()));
        contents.push(content);
        scene.root().add_child(node).unwrap();
    }
    let mut renderer = Recorder::default();
    renderer.set_output_context(OutputRenderContext {
        output_id: "left".into(),
        logical_viewport: r(0, 0, 100, 100),
        ..Default::default()
    });
    renderer.state.presentation_submission = Some(PresentationSubmission::default());
    scene.render(&mut renderer);
    let left = renderer.state.presentation_submission.as_ref().unwrap();
    assert!(!left.contains(Some(&contents[0])));
    assert!(left.contains(Some(&contents[1])));
    renderer.set_output_context(OutputRenderContext {
        output_id: "right".into(),
        logical_viewport: r(100, 0, 100, 100),
        ..Default::default()
    });
    renderer.state.presentation_submission = Some(PresentationSubmission::default());
    scene.render(&mut renderer);
    let right = renderer.state.presentation_submission.as_ref().unwrap();
    assert!(right.contains(Some(&contents[0])));
    assert!(!right.contains(Some(&contents[1])));
}

fn add_opaque_rect(root: &NodeView, rect: Rect) -> NodeRef {
    use lawn_compositor::scene::node_behavior::ColorNode;
    let n = ColorNode::create(
        Color {
            r: 0.2,
            g: 0.4,
            b: 0.6,
            a: 1.0,
        },
        "regional-coverage",
    );
    n.set_geometry(rect);
    root.add_child(n).unwrap()
}

#[test]
fn regional_draw_keeps_unpaid_display_debt_scanout_and_removed_coverage() {
    let _lock = lock();
    let viewport = r(0, 0, 100, 100);
    let scene = Scene::default();
    scene.set_size(viewport.size());
    let lower = add_opaque_rect(scene.root(), viewport);
    let left = add_opaque_rect(scene.root(), r(0, 0, 60, 100));
    let right = add_opaque_rect(scene.root(), r(40, 0, 60, 100));
    let mut renderer = Recorder::default();
    let mut context = OutputRenderContext {
        output_id: "regional-debt".into(),
        logical_viewport: viewport,
        native_target_size: viewport.size(),
        frame: 1,
        ..Default::default()
    };
    let mut draw =
        |scene: &Scene, context: &OutputRenderContext, expected: Region, present: bool| {
            renderer.set_output_context(context.clone());
            scene.render(&mut renderer);
            assert_eq!(renderer.damage.last(), Some(&expected));
            if present {
                assert!(scene.accept_frame(&context.output_id, context.frame));
                assert!(scene.present_frame(&context.output_id, context.frame));
            } else {
                assert!(scene.discard_frame(&context.output_id, context.frame));
            }
        };
    draw(&scene, &context, region(viewport), true);
    context.frame = 2;
    damage(&lower, viewport);
    assert!(scene.has_damage(&context));
    draw(&scene, &context, Region::default(), true);
    context.frame = 3;
    move_to(&right, 80, 0);
    draw(&scene, &context, region(r(40, 0, 60, 100)), true);
    context.frame = 4;
    let unpaid_gap = r(63, 2, 5, 6);
    damage(&lower, unpaid_gap);
    draw(&scene, &context, region(unpaid_gap), false);
    context.frame = 5;
    damage(&lower, r(1, 1, 5, 5));
    // A new hidden update may disappear from draw repair, never an older
    // unpresented visible update (including a discarded submission).
    draw(&scene, &context, region(unpaid_gap), true);
    context.frame = 6;
    let scanout_debt = r(2, 2, 5, 5);
    damage(&lower, scanout_debt);
    scene.stage_scanout(&context);
    assert!(scene.discard_frame(&context.output_id, context.frame));
    context.frame = 7;
    // No regional proof was taken for the direct-scanout attempt. Respect
    // the old conservative debt even though it is behind an opaque cover.
    draw(&scene, &context, region(scanout_debt), true);
    context.frame = 8;
    let _retired = scene.root().remove_child(&left);
    draw(&scene, &context, region(r(0, 0, 60, 100)), true);
}

#[test]
fn regional_draw_preserves_capture_blur_protection_and_promoted_fallbacks() {
    let _lock = lock();
    let viewport = r(0, 0, 100, 100);
    let updated = r(10, 4, 7, 6);
    let scene = Scene::default();
    scene.set_size(viewport.size());
    let lower = add_opaque_rect(scene.root(), viewport);
    let left = add_opaque_rect(scene.root(), r(0, 0, 60, 100));
    let right = add_opaque_rect(scene.root(), r(40, 0, 60, 100));
    let mut renderer = Recorder::default();
    let context = OutputRenderContext {
        output_id: "regional-protected".into(),
        logical_viewport: viewport,
        native_target_size: viewport.size(),
        ..Default::default()
    };
    renderer.set_output_context(context.clone());
    scene.render(&mut renderer);
    damage(&lower, updated);
    let count = renderer.damage.len();
    renderer.state.capturing = true;
    scene.render(&mut renderer);
    assert_eq!(renderer.damage.len(), count);
    assert!(scene.has_damage(&context));
    renderer.state.capturing = false;
    scene.render(&mut renderer);
    assert_eq!(renderer.damage.last(), Some(&Region::default()));

    left.with(|n| n.set_excluded_from_capture(true));
    damage(&lower, updated);
    scene.render(&mut renderer);
    assert_eq!(renderer.damage.last(), Some(&region(updated)));
    left.with(|n| n.set_excluded_from_capture(false));
    right.with(|n| n.set_promoted_to_overlay(true));
    damage(&lower, updated);
    scene.render(&mut renderer);
    assert_eq!(renderer.damage.last(), Some(&region(updated)));
    right.with(|n| n.set_promoted_to_overlay(false));

    let blur = add_blur(scene.root(), r(20, 0, 60, 100), GlassParams::default());
    scene.render(&mut renderer);
    damage(&lower, updated);
    scene.render(&mut renderer);
    assert!(renderer.damage.last().unwrap().contains_rect(updated));
    let _retired = scene.root().remove_child(&blur);
    scene.render(&mut renderer);

    for (scale, transform) in [(1.25, 0), (1.0, 1)] {
        let transformed = OutputRenderContext {
            scale,
            transform,
            ..context.clone()
        };
        renderer.set_output_context(transformed.clone());
        scene.render(&mut renderer);
        damage(&lower, updated);
        scene.render(&mut renderer);
        assert_eq!(renderer.damage.last(), Some(&region(updated)));
    }
}

#[test]
fn regional_draw_culls_only_ready_body_sampling_inside_actual_repair() {
    let _lock = lock();
    let viewport = r(0, 0, 100, 100);
    let scene = Scene::default();
    scene.set_size(viewport.size());
    let n = SurfaceNode::create("lower-private-shm");
    n.set_geometry(viewport);
    let texture: Rc<dyn Texture> = Rc::new(TestTexture {
        size: viewport.size(),
        ..Default::default()
    });
    SurfaceNode::set_texture(&n, Some(SurfaceTexture::Copied(texture.clone())));
    let content = Rc::new(PresentationContent::default());
    n.behavior::<SurfaceNode>()
        .unwrap()
        .set_presentation_content(Some(content.clone()));
    let lower = scene.root().add_child(n).unwrap();
    let left = add_opaque_rect(scene.root(), r(0, 0, 60, 100));
    let right = add_opaque_rect(scene.root(), r(40, 0, 60, 100));
    let mut renderer = Recorder::default();
    renderer.set_output_context(OutputRenderContext {
        output_id: "regional-sampling".into(),
        logical_viewport: viewport,
        native_target_size: viewport.size(),
        ..Default::default()
    });
    let frame = |renderer: &mut Recorder, clip: Option<Rect>| {
        // Model beginFrame resetting the old clip. The actual repair chosen by
        // the backend may be larger than scene damage because of buffer age.
        renderer.state.paint_clip = None;
        renderer.actual_clip = clip;
        renderer.texture_draws.clear();
        renderer.color_draws.clear();
        renderer.state.presentation_submission = Some(PresentationSubmission::default());
        scene.render(renderer);
    };
    frame(&mut renderer, None);
    assert_eq!(renderer.texture_draws, [viewport]);
    damage(&lower, r(1, 1, 10, 10));
    frame(&mut renderer, Some(viewport));
    assert!(renderer.damage.last().unwrap().is_empty());
    assert!(renderer.texture_draws.is_empty());
    assert_eq!(renderer.color_draws, [r(0, 0, 60, 100), r(40, 0, 60, 100)]);
    assert!(
        !renderer
            .state
            .presentation_submission
            .as_ref()
            .unwrap()
            .contains(Some(&content))
    );
    frame(&mut renderer, None);
    assert!(
        renderer.texture_draws.is_empty(),
        "full-repair renderer shares the proof"
    );
    // Drawing outside the composed pass never inherits its per-body proof.
    scene.draw_tree(&mut renderer);
    assert_eq!(renderer.texture_draws, [viewport]);

    // Cull the lower body, never its child traversal. This shared producer
    // still reaches the renderer even while two covers obscure both bodies.
    let child = SurfaceNode::create("shared-child");
    let child_rect = r(2, 2, 4, 4);
    child.set_geometry(child_rect);
    SurfaceNode::set_texture(
        &child,
        Some(SurfaceTexture::Texture(Rc::new(TestTexture {
            size: child_rect.size(),
            ..Default::default()
        }))),
    );
    let child = lower.with(|n| n.add_child(child).unwrap()).unwrap();
    frame(&mut renderer, Some(viewport));
    frame(&mut renderer, Some(viewport));
    assert_eq!(renderer.texture_draws, [child_rect]);
    let _child_owner = lower.with(|n| n.remove_child(&child)).flatten();
    frame(&mut renderer, Some(viewport));

    move_to(&right, 80, 0);
    frame(&mut renderer, Some(viewport));
    assert_eq!(renderer.texture_draws, [viewport]);
    damage(&lower, r(1, 1, 10, 10));
    frame(&mut renderer, Some(r(0, 0, 20, 100)));
    assert!(renderer.texture_draws.is_empty());
    // Lower is globally visible through the gap: keep source presentation
    // even though no lower sample is needed for this particular repair.
    assert!(
        renderer
            .state
            .presentation_submission
            .as_ref()
            .unwrap()
            .contains(Some(&content))
    );
    frame(&mut renderer, Some(r(55, 0, 20, 100)));
    assert_eq!(renderer.texture_draws, [viewport]);
    assert!(
        renderer
            .state
            .presentation_submission
            .as_ref()
            .unwrap()
            .contains(Some(&content))
    );

    move_to(&right, 40, 0);
    frame(&mut renderer, Some(viewport));
    // A hidden tagged surface must still enter the original renderer path;
    // hiding it must not mask an unsupported color-space error on Vulkan.
    use lawn_compositor::render::color_description::{ColorDescription, ColorTransfer};
    lower.with(|n| {
        SurfaceNode::set_color_description(
            n,
            ColorDescription {
                transfer: ColorTransfer::Linear,
                ..Default::default()
            },
        )
    });
    frame(&mut renderer, Some(viewport));
    frame(&mut renderer, Some(viewport));
    assert_eq!(renderer.texture_draws, [viewport]);
    lower.with(|n| SurfaceNode::set_color_description(n, ColorDescription::default()));
    frame(&mut renderer, Some(viewport));
    // A shared producer cannot be culled even with identical local pixels.
    lower.with(|n| SurfaceNode::set_texture(n, Some(SurfaceTexture::Texture(texture.clone()))));
    frame(&mut renderer, Some(viewport));
    assert_eq!(renderer.texture_draws, [viewport]);
    lower.with(|n| SurfaceNode::set_texture(n, Some(SurfaceTexture::Copied(texture.clone()))));
    left.with(|n| n.set_excluded_from_capture(true));
    frame(&mut renderer, Some(viewport));
    assert_eq!(renderer.texture_draws, [viewport]);
    left.with(|n| n.set_excluded_from_capture(false));
    right.with(|n| n.set_promoted_to_overlay(true));
    frame(&mut renderer, Some(viewport));
    assert_eq!(renderer.texture_draws, [viewport]);
    right.with(|n| n.set_promoted_to_overlay(false));
    let blur = add_blur(scene.root(), r(20, 0, 60, 100), GlassParams::default());
    frame(&mut renderer, Some(viewport));
    assert_eq!(renderer.texture_draws, [viewport]);
    let _retired = scene.root().remove_child(&blur);
    frame(&mut renderer, Some(viewport));
    // No rectangular proof is valid in a rounded pass or transformed output.
    renderer.push_rounded_clip(lawn_compositor::render::rounded_shape::RoundedShape {
        bounds: RectF::from(viewport),
        radius: 8.0,
        ..Default::default()
    });
    frame(&mut renderer, Some(viewport));
    assert_eq!(renderer.texture_draws, [viewport]);
    renderer.pop_rounded_clip();
    let original = renderer.state.output_context().clone();
    for (scale, transform) in [(1.25, 0), (1.0, 1)] {
        renderer.set_output_context(OutputRenderContext {
            scale,
            transform,
            ..original.clone()
        });
        frame(&mut renderer, Some(viewport));
        assert_eq!(renderer.texture_draws, [viewport]);
    }
    renderer.set_output_context(original);
    frame(&mut renderer, Some(viewport));
    renderer.texture_draws.clear();
    renderer.state.capturing = true;
    scene.render(&mut renderer);
    assert_eq!(renderer.texture_draws, [viewport]);
    assert_eq!(renderer.failures, 0);
}

#[test]
fn regional_draw_cull_rejects_scene_mutation_after_skipping_a_body() {
    let _lock = lock();
    let viewport = r(0, 0, 100, 100);
    let scene = Scene::default();
    scene.set_size(viewport.size());
    let _lower = add_opaque_rect(scene.root(), viewport);
    let _left = add_opaque_rect(scene.root(), r(0, 0, 60, 100));
    let right = add_opaque_rect(scene.root(), r(40, 0, 60, 100));
    let mut renderer = Recorder::default();
    renderer.set_output_context(OutputRenderContext {
        output_id: "regional-cull-reentry".into(),
        logical_viewport: viewport,
        native_target_size: viewport.size(),
        ..Default::default()
    });
    scene.render(&mut renderer);
    assert_eq!(renderer.color_draws.len(), 3);
    renderer.color_draws.clear();
    renderer.actual_clip = Some(viewport);
    renderer.on_fill = Some(Box::new(move || move_to(&right, 80, 0)));
    // The first real color paint is now the left cover, not the lower
    // rectangle. The callback invalidates that earlier full-coverage proof.
    scene.render(&mut renderer);
    assert_eq!(renderer.color_draws, [r(0, 0, 60, 100), r(80, 0, 60, 100)]);
    assert_eq!(renderer.failures, 1);
}
