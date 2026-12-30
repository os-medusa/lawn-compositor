// SPDX-License-Identifier: BSD-3-Clause

use super::{DamageTracker, DamageViewport};
use crate::scene::{
    node::{Node, NodeView},
    node_behavior::ColorNode,
};
use lawn_toolkit::base::{geometry::Rect, region::Region};

fn observe(tracker: &mut DamageTracker, root: &NodeView, viewport: Rect) -> Region {
    tracker
        .update_for_draw(
            root,
            DamageViewport::SceneOutput(viewport, None),
            1.,
            0,
            None,
            None,
        )
        .0
}

#[test]
fn inherited_clip_limits_old_new_and_content_damage_per_output() {
    let top = Rect::new(-20, -80, 100, 100);
    let bottom = Rect::new(-20, 20, 100, 100);
    let root = Node::default();
    // This parent has no body; its geometry is NOT a clip for children.
    let group = Node::default();
    group.set_overview_presentation(Some(top), true);
    let panel = Node::default();
    panel.set_geometry(Rect::new(-10, 5, 50, 12));
    let panel = group.add_child(panel).unwrap();
    let group = root.add_child(group).unwrap();
    let (mut a, mut b) = (DamageTracker::default(), DamageTracker::default());
    observe(&mut a, &root, top);
    observe(&mut b, &root, bottom);

    panel.with(|p| p.set_geometry(Rect::new(-10, 15, 50, 12)));
    assert_eq!(
        observe(&mut a, &root, top),
        Region::from(Rect::new(-10, 5, 50, 15))
    );
    assert!(observe(&mut b, &root, bottom).is_empty());

    // Explicit content damage still goes through the inherited clip.
    panel.with(|p| p.notify_damage(&Region::from(Rect::new(0, 0, 5, 12))));
    assert_eq!(
        observe(&mut a, &root, top),
        Region::from(Rect::new(-10, 15, 5, 5))
    );
    assert!(observe(&mut b, &root, bottom).is_empty());

    // Opposing nested clips: no output draws the panel. Recover A's old
    // pixels; later clearing the parent exposes ONLY the lower fragment.
    panel.with(|p| p.set_overview_presentation(Some(bottom), false));
    assert_eq!(
        observe(&mut a, &root, top),
        Region::from(Rect::new(-10, 15, 50, 5))
    );
    assert!(observe(&mut b, &root, bottom).is_empty());
    group.with(|p| p.set_overview_presentation(None, false));
    assert!(observe(&mut a, &root, top).is_empty());
    assert_eq!(
        observe(&mut b, &root, bottom),
        Region::from(Rect::new(-10, 20, 50, 7))
    );
    group.with(|p| p.remove_child(&panel));
    assert!(observe(&mut a, &root, top).is_empty());
    assert_eq!(
        observe(&mut b, &root, bottom),
        Region::from(Rect::new(-10, 20, 50, 7))
    );
}

#[test]
fn unknown_and_offscreen_passes_keep_conservative_cross_output_damage() {
    struct UnknownEffect;
    impl crate::scene::node_behavior::NodeBehavior for UnknownEffect {
        // Local paint does not prove how this caller traverses descendants.
        fn sparse_repaint_safe(&self) -> bool {
            true
        }
    }

    let viewport = Rect::new(0, 100, 100, 100);
    for (offscreen, scale, transform, unknown, viewport_fallback) in [
        (true, 1., 0, false, false),
        (false, 1.25, 0, false, false),
        (false, 1., 1, false, false),
        (false, 1., 0, true, false),
        (false, 1., 0, false, true),
    ] {
        let root = Node::default();
        if viewport_fallback {
            root.set_geometry(Rect::new(0, 0, 100, 100));
        }
        let offset = if viewport_fallback { -100 } else { 0 };
        let viewport = viewport.translated(0, offset);
        let panel = Node::default();
        panel.set_overview_presentation(Some(Rect::new(0, offset, 100, 100)), false);
        panel.set_geometry(Rect::new(10, 85 + offset, 50, 12));
        let panel = root.add_child(panel).unwrap();
        if unknown {
            root.add_child(Node::with_behavior(
                "custom",
                std::rc::Rc::new(UnknownEffect),
            ))
            .unwrap();
        }
        let mut tracker = DamageTracker::new(offscreen);
        let domain = if viewport_fallback {
            DamageViewport::Geometry(viewport)
        } else {
            DamageViewport::SceneOutput(viewport, None)
        };
        tracker.update_for_draw(&root, domain, scale, transform, None, None);
        panel.with(|p| p.set_geometry(Rect::new(10, 95 + offset, 50, 12)));
        assert_eq!(
            tracker
                .update_for_draw(&root, domain, scale, transform, None, None)
                .0,
            Region::from(Rect::new(10, 100 + offset, 50, 7))
        );
    }
}

#[test]
fn caller_and_viewport_provenance_separate_capture_and_display_lookahead() {
    use crate::{render::output_render_context::OutputRenderContext, scene::scene::Scene};
    use lawn_toolkit::base::geometry::Size;

    let scene = Scene::default();
    let size = Size::new(100, 100);
    scene.set_size(size);
    let rect = Rect::from(size);
    let context = OutputRenderContext {
        output_id: "A".into(),
        logical_viewport: rect,
        native_target_size: size,
        frame: 1,
        ..Default::default()
    };
    let panel = Node::default();
    panel.set_geometry(Rect::new(2, 10, 10, 10));
    panel.set_overview_presentation(Some(Rect::new(0, 100, 100, 100)), false);
    let panel = scene.root().add_child(panel).unwrap();
    scene.stage_scanout(&context);
    let handle = scene.damage_handle();
    assert!(handle.accept_frame("A", 1));
    assert!(handle.present_frame("A", 1));
    let moved = Rect::new(12, 10, 10, 10);
    panel.with(|p| p.set_geometry(moved));
    // The real output is known even though its rect equals root.geometry().
    assert!(!scene.has_damage(&context));
    let fallback = OutputRenderContext {
        logical_viewport: Rect::default(),
        ..context.clone()
    };
    assert_eq!(scene.viewport_for(&fallback), rect);
    assert!(scene.has_damage(&fallback));

    let mut tracker = DamageTracker::default();
    let domain = DamageViewport::SceneOutput(rect, None);
    observe(&mut tracker, scene.root(), rect);
    assert!(!tracker.has_damage_in(scene.root(), domain, 1., 0));
    // The cached empty display result is NOT valid for generic capture.
    assert_eq!(
        tracker.update(scene.root(), rect, 1., 0, None),
        Region::from(moved)
    );
    assert!(!tracker.has_damage(scene.root(), rect, 1., 0));
    // Nor may the generic cache erase the previous footprint when switching back.
    assert_eq!(
        observe(&mut tracker, scene.root(), rect),
        Region::from(moved)
    );
}

#[test]
fn losing_visibility_does_not_pay_old_display_debt() {
    let output = Rect::new(0, 100, 100, 100);
    let root = Node::default();
    let panel = Node::default();
    panel.set_geometry(Rect::new(10, 100, 50, 7));
    let panel = root.add_child(panel).unwrap();
    let mut tracker = DamageTracker::default();
    let stage = |t: &mut DamageTracker, token| {
        t.stage_output(
            token,
            &root,
            DamageViewport::SceneOutput(output, None),
            1.,
            0,
        )
    };
    stage(&mut tracker, 1);
    assert!(tracker.accept_output(1));
    assert!(tracker.present_output(1));
    panel.with(|p| p.set_overview_presentation(Some(Rect::new(0, 0, 100, 100)), false));
    let old = Region::from(Rect::new(10, 100, 50, 7));
    assert_eq!(stage(&mut tracker, 2), old);
    assert!(tracker.discard_output(2));
    // No fresh scene writes: the same pixels are still owed until presented.
    assert!(!tracker.has_damage_in(&root, DamageViewport::SceneOutput(output, None), 1., 0));
    assert_eq!(stage(&mut tracker, 3), old);
    assert!(tracker.accept_output(3));
    assert!(tracker.present_output(3));
    assert!(stage(&mut tracker, 4).is_empty());
}

#[test]
fn clipped_opaque_foreground_partial_repair_matches_full_rgba() {
    use crate::render::{
        damage::physical_damage,
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext,
        renderer::{Color, Renderer},
    };
    use lawn_toolkit::base::geometry::Size;
    use std::{cell::RefCell, rc::Rc};

    let size = Size::new(16, 8);
    let viewport = Rect::from(size);
    let output = OutputRenderContext {
        logical_viewport: viewport,
        native_target_size: size,
        ..Default::default()
    };
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, size).unwrap(),
    ));
    let mut renderer = EglRenderer::new(context);
    renderer.set_output_context(output.clone());
    assert!(renderer.begin_frame(target));

    let rgb = |r, g, b| Color { r, g, b, a: 1. };
    let root = Node::default();
    let base = ColorNode::create(rgb(0., 0., 1.), "background");
    base.set_geometry(viewport);
    root.add_child(base).unwrap();
    let patch = ColorNode::create(rgb(0., 0., 1.), "changing background");
    patch.set_geometry(Rect::new(12, 1, 2, 4));
    let patch = root.add_child(patch).unwrap();
    let clipped = Node::default();
    clipped.set_overview_presentation(Some(Rect::new(1, 1, 7, 5)), false);
    let fg = ColorNode::create(rgb(1., 0., 0.), "opaque");
    fg.set_geometry(viewport);
    clipped.add_child(fg).unwrap();
    root.add_child(clipped).unwrap();
    let mut regional = true;
    assert!(!root.sparse_repaint_safe(&mut regional));
    assert!(!regional);

    let mut tracker = DamageTracker::default();
    observe(&mut tracker, &root, viewport);
    let partial = renderer.capture_frame(|r| {
        root.render(r);
        patch.with(|p| ColorNode::set_color(p, rgb(0., 1., 0.)));
        let damage = observe(&mut tracker, &root, viewport);
        assert_eq!(damage, Region::from(Rect::new(12, 1, 2, 4)));
        r.apply_repaint(physical_damage(&damage, &output, size));
        root.render(r);
    });
    let full = renderer.capture_frame(|r| root.render(r));
    assert_eq!(full.size(), size);
    assert_eq!(full.pixel(0, 0), 0xff0000ff);
    assert_eq!(full.pixel(3, 2), 0xffff0000);
    assert_eq!(full.pixel(12, 1), 0xff00ff00);
    assert_eq!(partial.bits(), full.bits());
    renderer.cancel_frame();
}

#[test]
fn changing_source_proof_is_not_a_layout_or_display_damage_change() {
    use super::BackdropProjection;
    use crate::{
        render::glass::GlassParams,
        scene::surface_node::{Blur, SurfaceNode},
    };

    let root = Node::default();
    let viewport = Rect::new(0, 0, 400, 400);
    let lens = SurfaceNode::create("glass");
    lens.set_geometry(Rect::new(100, 100, 120, 120));
    SurfaceNode::set_background_blur(
        &lens,
        Blur {
            rect: Rect::new(0, 0, 120, 120),
            glass: GlassParams {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    root.add_child(lens).unwrap();
    let proven = DamageViewport::SceneOutput(viewport, Some(BackdropProjection::Proven(viewport)));
    let mut tracker = DamageTracker::default();
    let observe = |tracker: &mut DamageTracker, projection| {
        tracker
            .update_for_draw(&root, projection, 1., 0, None, None)
            .0
    };
    assert_eq!(observe(&mut tracker, proven), Region::from(viewport));
    let unproved = proven.verify_backdrop(None);
    assert!(observe(&mut tracker, unproved).is_empty());
    assert!(tracker.kept_backdrops(&|_| true)[0].stale);
    assert!(!tracker.has_damage_in(&root, proven, 1., 0));
    assert!(observe(&mut tracker, proven).is_empty());
    assert!(tracker.kept_backdrops(&|_| true)[0].stale);

    // A real source layout change can invalidate retained captures.
    let changed = DamageViewport::SceneOutput(
        viewport,
        Some(BackdropProjection::Proven(Rect::new(0, 0, 399, 400))),
    );
    assert_eq!(observe(&mut tracker, changed), Region::from(viewport));
}
