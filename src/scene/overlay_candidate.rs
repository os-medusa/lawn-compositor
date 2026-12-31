// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/drm_overlay_plane.cc
//           chromium/src/components/viz/service/display/
//               overlay_strategy_fullscreen.cc
//               overlay_strategy_single_on_top.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original scene overlay strategy. The native display controller may still
//! reject a proposed plane; composition is always a valid fallback.
mod effect_barriers;
use effect_barriers::{EffectPlan, SurfacePaintOrder};

use super::{
    node::{Content, NodeRef, NodeView, OutputClip},
    surface_node::SurfaceNode,
};
use crate::{
    compositor::surface::SurfaceBuffer,
    render::{
        presentation::{PresentationContent, PresentationSubmission},
        sync_fence::SyncFence,
    },
};
use lawn_toolkit::base::{
    geometry::{Rect, RectF, Size},
    region::Region,
};
use std::rc::Rc;

/// Holding the actual client buffer keeps plane imports and client storage
/// alive even if the scene node is removed before frame submission.
pub struct OverlayCandidate {
    pub buffer: Rc<dyn SurfaceBuffer>,
    pub acquire_fence: SyncFence,
    pub display_rect: Rect,
    pub source_rect: Rect,
    pub opaque: bool,
    pub z_order: i32,
    pub node: NodeRef,
}

#[derive(Default)]
pub struct OverlayPlan {
    pub primary: Option<OverlayCandidate>,
    pub overlays: Vec<OverlayCandidate>,
}
impl OverlayPlan {
    pub fn has_direct_scanout(&self) -> bool {
        self.primary.is_some()
    }
    pub fn is_empty(&self) -> bool {
        self.primary.is_none() && self.overlays.is_empty()
    }
}

struct SceneItem {
    bounds: Rect,
    opaque: bool,
    surface: Option<NodeRef>,
    presentation: Option<Rc<PresentationContent>>,
}
enum ContentSource<'a> {
    Committed(&'a mut EffectPlan),
    Sampled,
}
fn flatten(
    node: &NodeView,
    output: Rect,
    items: &mut Vec<SceneItem>,
    source: &mut ContentSource<'_>,
) {
    flatten_impl::<true>(node, output, items, source);
}

#[cfg(test)]
thread_local! {
    static FLATTEN_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn flatten_impl<const PROJECT: bool>(
    node: &NodeView,
    output: Rect,
    items: &mut Vec<SceneItem>,
    source: &mut ContentSource<'_>,
) {
    flatten_node::<PROJECT>(node, output, false, items, source);
}

fn flatten_node<const PROJECT: bool>(
    node: &NodeView,
    output: Rect,
    inherited_shader_mask: bool,
    items: &mut Vec<SceneItem>,
    source: &mut ContentSource<'_>,
) {
    #[cfg(test)]
    FLATTEN_VISITS.set(FLATTEN_VISITS.get() + 1);
    let (output, shader_masked) = match source {
        ContentSource::Sampled => {
            // Existing logical feedback walk; this is not plane evidence.
            let clipped = node.clipped_area(output);
            if clipped.is_empty() {
                return;
            }
            (clipped, false)
        }
        ContentSource::Committed(_) => match node.clip_for_output(|| output) {
            OutputClip::Rejected => return,
            OutputClip::Shader(_) => (output, true),
            OutputClip::Unclipped => (output, inherited_shader_mask),
        },
    };
    if !node.is_visible() && !node.paints_when_hidden() {
        return;
    }
    if PROJECT
        && node.projection_excludes_output(output, matches!(source, ContentSource::Committed(_)))
    {
        return;
    }
    let paint_bounds = node.absolute_paint_bounds();
    // For planes, keep the full quad through device rounding: clipping the
    // logical start first would change its independently snapped extent.
    let bounds = match source {
        ContentSource::Committed(_) => paint_bounds,
        ContentSource::Sampled => paint_bounds.intersected(output),
    };
    let reaches_output = bounds.intersects(output);
    if node.paints_subtree() {
        if let ContentSource::Committed(plan) = source {
            // A wrapper's own paint bounds do not bound its descendants.
            // Preserve the existing local-animation guard for a declared
            // leaf; any other unproved subtree carries a read barrier.
            if !plan.off_output_animation_leaf(node, paint_bounds) {
                plan.unknown(items.len());
            }
        }
        if reaches_output {
            items.push(SceneItem {
                bounds,
                opaque: false,
                surface: None,
                presentation: None,
            });
        }
        return;
    }
    let backdrop_before = items.len();
    let children = node.children();
    let split = node.children_below_parent().min(children.len());
    for child in children.iter().take(split) {
        child.with(|node| flatten_node::<PROJECT>(node, output, shader_masked, items, source));
    }
    let surface = node.behavior::<SurfaceNode>();
    let content = match (&*source, &surface) {
        (ContentSource::Committed(_), Some(surface)) => surface.committed_content(),
        _ => node.content(),
    };
    let subsurface_before = items.len();
    if content != Content::None && reaches_output {
        items.push(SceneItem {
            bounds,
            opaque: content == Content::Opaque,
            // A KMS plane cannot apply an active scene mask, including one
            // whose logical bounds exactly equal the surface geometry.
            surface: (!shader_masked
                && output.contains_rect(bounds)
                && bounds == node.absolute_geometry()
                && surface
                    .as_ref()
                    .is_some_and(|s| s.scanout_buffer().is_some()))
            .then(|| node.reference()),
            presentation: surface.as_ref().and_then(|s| s.presentation_content()),
        });
    }
    let content_glass_before = items.len();
    for child in children.iter().skip(split) {
        child.with(|node| flatten_node::<PROJECT>(node, output, shader_masked, items, source));
    }
    if let ContentSource::Committed(plan) = source {
        if let Some(surface) = surface {
            // Conservatively include all descendants in this surface's scope;
            // paint_over_children_below and content glass may read them.
            // A committed buffer may be uploaded after planning. A
            // texture-only shell node may already have a sample to draw.
            let may_paint_body = content != Content::None || surface.texture().is_some();
            plan.surface(
                items.len(),
                SurfacePaintOrder {
                    backdrop: may_paint_body.then_some(backdrop_before),
                    subsurface: subsurface_before,
                    content_glass: may_paint_body.then_some(content_glass_before),
                },
                node,
                &surface,
            );
        } else if !node.proven_local_backdrop_behavior() {
            plan.unknown(items.len());
        }
    }
}

pub fn remove_occluded_presentation(
    root: &NodeView,
    logical_size: Size,
    submission: &mut PresentationSubmission,
) {
    remove_occluded_presentation_in_viewport(root, Rect::from(logical_size), submission);
}

/// Feedback is associated with an actual output, not with visibility on
/// some other output elsewhere in the scene.
pub fn remove_occluded_presentation_in_viewport(
    root: &NodeView,
    viewport: Rect,
    submission: &mut PresentationSubmission,
) {
    if submission.is_empty() {
        return;
    }
    let mut items = Vec::new();
    flatten(root, viewport, &mut items, &mut ContentSource::Sampled);
    let mut covered = Region::default();
    for item in items.iter().rev() {
        if Region::from(item.bounds).subtracted(&covered).is_empty() {
            if let Some(content) = &item.presentation {
                submission.remove(content);
            }
        }
        if item.opaque {
            covered += Region::from(item.bounds);
        }
    }
}

// The original's WindowAnimation subtype is the only subtree that must
// advance by drawing even when covered by a fullscreen client buffer.
fn has_animation(node: &NodeView, viewport: Rect) -> bool {
    let viewport = node.clipped_area(viewport);
    if viewport.is_empty() {
        return false;
    }
    if !node.is_visible() && !node.paints_when_hidden() {
        return false;
    }
    !node.rectangular_group()
        && ((node.is_window_animation()
            && node.paints_subtree()
            && node.absolute_paint_bounds().intersects(viewport))
            || node.children().iter().any(|child| {
                child
                    .with(|node| has_animation(node, viewport))
                    .unwrap_or(false)
            }))
}

fn is_unscaled(surface: &SurfaceNode, pixels: Size) -> bool {
    surface.scanout_buffer().is_some_and(|buffer| {
        buffer.scanout_attributes().is_some_and(|attrs| {
            !surface.has_content_shape()
                && !surface.has_subsurface_blur()
                && !surface.reads_content_glass()
                && surface.alpha() == 1.0
                && surface.texture_mapping().is_identity()
                && !attrs.y_inverted()
                && attrs.size() == pixels
        })
    })
}

fn overlay_display_rect(bounds: Rect, output_pixels: Size, scale: f64) -> Option<Rect> {
    let display = if scale == 1.0 {
        bounds
    } else {
        let round = |v: i32| (f64::from(v) * scale).round() as i32;
        Rect::new(
            round(bounds.left()),
            round(bounds.top()),
            round(bounds.width()),
            round(bounds.height()),
        )
    };
    (!display.is_empty() && Rect::from(output_pixels).contains_rect(display)).then_some(display)
}

// Composited content reaches pixels touched by the logical extent, or those
// covered by the native rounded origin and independently rounded extent.
fn device_pixels_around(bounds: Rect, viewport: Rect, pixels: Size, scale: f64) -> Rect {
    const EPSILON: f64 = 0.01;
    let span = |start: i32, extent: i32, origin: i32, limit: i32| {
        // A valid logical rectangle can span more than i32::MAX device
        // pixels. Bound the projected endpoints *before* constructing a
        // Rect, or its saturated width can exclude the entire visible quad.
        let local = f64::from(start) - f64::from(origin);
        let near = (local * scale + EPSILON).floor();
        let far = (((local + f64::from(extent)) * scale - EPSILON).ceil())
            .max((local * scale).round() + (f64::from(extent) * scale).round());
        let bounded = |v: f64| v.clamp(0., f64::from(limit)) as i32;
        (bounded(near), bounded(far))
    };
    let (left, right) = span(bounds.left(), bounds.width(), viewport.x(), pixels.width);
    let (top, bottom) = span(bounds.top(), bounds.height(), viewport.y(), pixels.height);
    Rect::from_edges(left, top, right, bottom)
}

fn make_candidate(item: &SceneItem, display_rect: Rect, z_order: i32) -> Option<OverlayCandidate> {
    let node = item.surface.as_ref()?;
    node.with(|node_view| {
        let surface = node_view.behavior::<SurfaceNode>()?;
        let (buffer, original_fence) = surface.scanout_view()?;
        // KMS IN_FENCE_FD can express only one kernel fence. Unknown or
        // unmerged dependencies must not become an implicit -1 submission.
        if (!original_fence.is_empty() && !original_fence.is_valid())
            || original_fence.status() == crate::render::sync_fence::FenceStatus::Failed
        {
            return None;
        }
        let acquire_fence = original_fence.duplicate();
        if original_fence.is_valid() && !acquire_fence.is_valid() {
            return None;
        }
        let source_rect = Rect::from(buffer.scanout_attributes()?.size());
        Some(OverlayCandidate {
            buffer,
            acquire_fence,
            display_rect,
            source_rect,
            opaque: item.opaque,
            z_order,
            node: node.clone(),
        })
    })
    .flatten()
}

fn item_is_unscaled(item: &SceneItem, pixels: Size) -> bool {
    item.surface
        .as_ref()
        .and_then(|node| {
            node.with(|node| {
                node.behavior::<SurfaceNode>()
                    .is_some_and(|s| is_unscaled(&s, pixels))
            })
        })
        .unwrap_or(false)
}

pub fn propose_overlays(
    root: &NodeView,
    output_pixels: Size,
    max_overlays: usize,
    scale: f64,
) -> OverlayPlan {
    if output_pixels.is_empty() || !scale.is_finite() || scale <= 0.0 {
        return OverlayPlan::default();
    }
    let output = Rect::from(Size::new(
        (f64::from(output_pixels.width) / scale).ceil() as i32,
        (f64::from(output_pixels.height) / scale).ceil() as i32,
    ));
    propose_overlays_in_viewport(root, output, output_pixels, max_overlays, scale)
}

/// Geometry for one independent, normally transformed, full-content output.
/// The caller remains responsible for the logical-to-physical route, HDR,
/// mirror, protection and renderer-scale eligibility checks and KMS validation.
pub fn propose_overlays_in_viewport(
    root: &NodeView,
    output: Rect,
    output_pixels: Size,
    max_overlays: usize,
    scale: f64,
) -> OverlayPlan {
    propose_in_viewport::<true>(root, output, output_pixels, max_overlays, scale)
}

fn propose_in_viewport<const PROJECT: bool>(
    root: &NodeView,
    output: Rect,
    output_pixels: Size,
    max_overlays: usize,
    scale: f64,
) -> OverlayPlan {
    let mut plan = OverlayPlan::default();
    if output.is_empty()
        || output_pixels.is_empty()
        || !scale.is_finite()
        || scale <= 0.0
        || output.size()
            != Size::new(
                (f64::from(output_pixels.width) / scale).ceil() as i32,
                (f64::from(output_pixels.height) / scale).ceil() as i32,
            )
        || has_animation(root, output)
    {
        return plan;
    }
    // Candidate and coverage geometry are still global while flattening.
    // KMS plane rectangles must be relative to this particular CRTC.
    let mut items = Vec::new();
    let mut reads = EffectPlan::new(output, output_pixels, scale);
    flatten_impl::<PROJECT>(
        root,
        output,
        &mut items,
        &mut ContentSource::Committed(&mut reads),
    );

    if let Some(item) = items.last() {
        if item.opaque
            && item.bounds == output
            && item_is_unscaled(item, output_pixels)
            && !reads.blocks(items.len() - 1, Rect::from(output_pixels))
        {
            plan.primary = make_candidate(item, Rect::from(output_pixels), 0);
            if plan.has_direct_scanout() {
                return plan;
            }
        }
    }

    if max_overlays == 0 {
        return plan;
    }
    let mut promoted = Vec::new();
    for (i, item) in items.iter().enumerate().rev() {
        if promoted.len() == max_overlays {
            break;
        }
        if item.surface.is_none() || !item.opaque {
            continue;
        }
        // Only fully contained, unmasked surfaces are plane candidates.
        // Their nonnegative local origin is representable even at i32::MIN.
        let local = Rect::new(
            item.bounds.x() - output.x(),
            item.bounds.y() - output.y(),
            item.bounds.width(),
            item.bounds.height(),
        );
        let Some(display) = overlay_display_rect(local, output_pixels, scale) else {
            continue;
        };
        if !item_is_unscaled(item, display.size()) {
            continue;
        }
        let occluded = items[i + 1..].iter().any(|above| {
            device_pixels_around(above.bounds, output, output_pixels, scale).intersects(display)
        }) || reads.blocks(i, display);
        if !occluded {
            promoted.push((item, display));
        }
    }
    for (i, (item, display)) in promoted.into_iter().rev().enumerate() {
        if let Some(candidate) = make_candidate(item, display, i as i32 + 1) {
            plan.overlays.push(candidate);
        }
    }
    plan
}

#[cfg(test)]
mod ordinary_body_tests;

#[cfg(test)]
mod backdrop_read_tests {
    use super::*;
    use crate::{
        render::{glass::GlassParams, renderer::Color},
        scene::{node::Node, node_behavior::ColorNode, surface_node::Blur},
    };

    #[test]
    fn inherited_write_clip_does_not_clip_inputs_from_the_same_output() {
        let viewport = Rect::new(-40, 10, 256, 96);
        let root = Node::default();
        let source = Rect::new(40, 26, 48, 64);
        let lens = Rect::new(88, 26, 80, 64);
        let below = ColorNode::create(
            Color {
                r: 1.,
                g: 0.,
                b: 0.,
                a: 1.,
            },
            "primary source",
        );
        below.set_geometry(source);
        root.add_child(below).unwrap();
        let group = Node::default();
        group.set_overview_presentation(Some(lens), false);
        let glass = SurfaceNode::create("glass");
        glass.set_geometry(lens);
        SurfaceNode::set_background_blur(
            &glass,
            Blur {
                rect: Rect::from(lens.size()),
                glass: GlassParams {
                    plain_sigma: 8.,
                    ignores_opaque_backdrop: true,
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        group.add_child(glass).unwrap();
        let group = root.add_child(group).unwrap();
        for (scale, pixels) in [(1., Size::new(256, 96)), (1.25, Size::new(320, 120))] {
            let collect = || {
                let mut reads = EffectPlan::new(viewport, pixels, scale);
                let mut items = Vec::new();
                flatten(
                    &root,
                    viewport,
                    &mut items,
                    &mut ContentSource::Committed(&mut reads),
                );
                assert!(items[0].opaque);
                reads
            };
            let placed = |r: Rect| {
                RectF::from(r.translated(-viewport.x(), -viewport.y()))
                    .scaled(scale)
                    .to_enclosing_rect()
            };
            assert!(collect().blocks(0, placed(source)));
            assert!(!collect().blocks(0, placed(Rect::new(-40, 10, 8, 8))));
            // Masking every final fragment does not cancel the capture.
            group.with(|n| n.set_overview_presentation(Some(Rect::new(-40, 10, 8, 8)), false));
            assert!(collect().blocks(0, placed(source)));
            // A clip outside this viewport actually rejects CPU traversal.
            group.with(|n| n.set_overview_presentation(Some(Rect::new(-80, 10, 8, 8)), false));
            assert!(!collect().blocks(0, placed(source)));
            group.with(|n| n.set_overview_presentation(Some(lens), false));
        }
    }

    #[test]
    fn touching_shader_masks_keep_their_read_dependency_at_fractional_origin() {
        let viewport = Rect::new(-202, 0, 256, 96);
        let pixels = Size::new(320, 120);
        let body = Rect::new(-142, 10, 60, 40);
        let lens = Rect::new(-136, 10, 40, 40);
        let clip = Rect::new(-142, 10, 6, 40);
        let root = Node::default();
        let source = ColorNode::create(
            Color {
                r: 1.,
                g: 0.,
                b: 0.,
                a: 1.,
            },
            "red source",
        );
        source.set_geometry(Rect::new(-202, 0, 64, 96));
        root.add_child(source).unwrap();
        let outer = Node::default();
        let inner = Node::default();
        let glass = SurfaceNode::create("glass");
        glass.set_geometry(body);
        SurfaceNode::set_background_blur(
            &glass,
            Blur {
                rect: lens.translated(-body.x(), -body.y()),
                glass: GlassParams {
                    plain_sigma: 8.,
                    ignores_opaque_backdrop: true,
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        inner.add_child(glass).unwrap();
        let inner = outer.add_child(inner).unwrap();
        outer.set_overview_presentation(Some(clip), false);
        let outer = root.add_child(outer).unwrap();
        let collect = || {
            let mut reads = EffectPlan::new(viewport, pixels, 1.25);
            let mut items = Vec::new();
            flatten(
                &root,
                viewport,
                &mut items,
                &mut ContentSource::Committed(&mut reads),
            );
            assert!(items[0].opaque);
            reads
        };
        let red = Rect::new(0, 0, 80, 120);
        assert!(!clip.intersects(lens));
        let reads = collect();
        assert!(
            reads.blocks(0, red),
            "one touching mask has a partially covered edge"
        );
        // Round-trip the renderer's capture pixel rectangle, not the
        // unrounded quad offset. Global bounds [-200,-89) map to [53,164).
        assert!(!reads.blocks(0, Rect::new(52, 40, 1, 1)));
        assert!(reads.blocks(0, Rect::new(53, 40, 1, 1)));
        assert!(reads.blocks(0, Rect::new(163, 40, 1, 1)));
        assert!(!reads.blocks(0, Rect::new(164, 40, 1, 1)));
        assert!(!reads.blocks(1, red));
        // Nested masks can both cover the edge despite an empty logical
        // intersection. This subtree still owes a read dependency.
        inner.with(|n| n.set_overview_presentation(Some(lens), false));
        assert!(collect().blocks(0, red));
        // A separated shader mask alone may still issue the capture.
        outer.with(|n| n.set_overview_presentation(Some(Rect::new(-142, 10, 2, 40)), false));
        assert!(collect().blocks(0, red));
        // The CPU rejects a clip wholly off-output instead.
        outer.with(|n| n.set_overview_presentation(Some(Rect::new(-242, 10, 2, 40)), false));
        assert!(!collect().blocks(0, red));
    }

    #[test]
    fn touching_shader_masks_do_not_erase_constant_effect_writes() {
        use crate::{render::renderer::set_opaque_backdrop, scene::surface_node::SubsurfaceBlur};
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                set_opaque_backdrop(None);
            }
        }
        let _restore = Restore;
        set_opaque_backdrop(Some(Color {
            r: 1.,
            g: 1.,
            b: 1.,
            a: 1.,
        }));
        let viewport = Rect::new(-202, 0, 256, 96);
        let pixels = Size::new(320, 120);
        let body = Rect::new(-142, 10, 60, 40);
        let lens = Rect::new(-136, 10, 40, 40);
        let clip = Rect::new(-142, 10, 6, 40);
        let root = Node::default();
        let lower = ColorNode::create(Color::default(), "lower plane proxy");
        lower.set_geometry(Rect::new(-137, 24, 4, 24));
        root.add_child(lower).unwrap();
        let outer = Node::default();
        let inner = Node::default();
        let glass = SurfaceNode::create("constant glass");
        glass.set_geometry(body);
        SurfaceNode::set_subsurface_blur(
            &glass,
            SubsurfaceBlur {
                rect: lens.translated(-body.x(), -body.y()),
                ..Default::default()
            },
        );
        let glass = inner.add_child(glass).unwrap();
        inner.set_overview_presentation(Some(lens), false);
        outer.add_child(inner).unwrap();
        outer.set_overview_presentation(Some(clip), false);
        let outer = root.add_child(outer).unwrap();
        let collect = || {
            let mut effects = EffectPlan::new(viewport, pixels, 1.25);
            let mut items = Vec::new();
            flatten(
                &root,
                viewport,
                &mut items,
                &mut ContentSource::Committed(&mut effects),
            );
            assert!(items[0].opaque);
            effects
        };
        assert!(!clip.intersects(lens));
        // EGL oracle: despite logically disjoint ancestor masks, the
        // overlapping antialias coverage changes pixel (82,40).
        let touching = Rect::new(82, 40, 1, 1);
        let effects = collect();
        assert!(effects.blocks(0, touching));
        assert!(!effects.blocks(0, Rect::new(60, 40, 1, 1))); // no blur read halo
        assert!(!effects.blocks(1, touching)); // effect painted before later plane
        glass.with(|n| n.set_visible(false));
        assert!(!collect().blocks(0, touching));
        glass.with(|n| n.set_visible(true));
        outer.with(|n| n.set_overview_presentation(Some(Rect::new(-242, 0, 8, 8)), false));
        assert!(!collect().blocks(0, touching)); // proven CPU rejection
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    use crate::{
        render::{glass::GlassParams, renderer::Color},
        scene::{
            node::Node,
            node_behavior::{ColorNode, NodeBehavior},
            surface_node::{Blur, SurfaceNode},
        },
    };
    use lawn_toolkit::base::geometry::Point;
    use std::cell::Cell;

    type ItemEvidence = (
        Rect,
        bool,
        Option<NodeRef>,
        Option<*const PresentationContent>,
    );

    fn collect<const PROJECT: bool>(
        root: &NodeView,
        viewport: Rect,
        committed: bool,
    ) -> (Vec<ItemEvidence>, Vec<bool>, usize) {
        FLATTEN_VISITS.set(0);
        let mut items = Vec::new();
        let mut effect_plan = EffectPlan::new(viewport, viewport.size(), 1.);
        let mut source = if committed {
            ContentSource::Committed(&mut effect_plan)
        } else {
            ContentSource::Sampled
        };
        flatten_impl::<PROJECT>(root, viewport, &mut items, &mut source);
        let visited = FLATTEN_VISITS.get();
        let blocks = (0..items.len())
            .flat_map(|i| {
                [
                    Rect::new(0, 0, 100, 100),
                    Rect::new(20, 20, 1, 1),
                    Rect::new(90, 40, 5, 5),
                ]
                .map(|rect| effect_plan.blocks(i, rect))
            })
            .collect();
        let evidence = items
            .into_iter()
            .map(|item| {
                (
                    item.bounds,
                    item.opaque,
                    item.surface,
                    item.presentation.as_ref().map(Rc::as_ptr),
                )
            })
            .collect();
        (evidence, blocks, visited)
    }

    fn color(parent: &NodeView, geometry: Rect) -> NodeRef {
        let child = ColorNode::create(
            Color {
                r: 1.,
                g: 0.,
                b: 0.,
                a: 1.,
            },
            "ordinary",
        );
        child.set_geometry(geometry);
        parent.add_child(child).unwrap()
    }

    fn equal_plan(root: &NodeView, viewport: Rect, committed: bool) -> (usize, usize) {
        let (items, effects, visits) = collect::<true>(root, viewport, committed);
        let (expected, expected_effects, baseline) = collect::<false>(root, viewport, committed);
        assert_eq!(items, expected);
        assert_eq!(effects, expected_effects);
        (visits, baseline)
    }

    #[test]
    fn empty_feedback_skips_sampled_scene_walk() {
        let root = Node::default();
        let viewport = Rect::new(0, 0, 128, 32);
        for x in 0..128 {
            color(&root, Rect::new(x, 0, 1, 32));
        }
        let mut submission = PresentationSubmission::default();
        FLATTEN_VISITS.set(0);
        remove_occluded_presentation_in_viewport(&root, viewport, &mut submission);
        assert_eq!(FLATTEN_VISITS.get(), 0);

        let participant = Rc::new(PresentationContent::default());
        submission.add(Some(&participant), false);
        remove_occluded_presentation_in_viewport(&root, viewport, &mut submission);
        assert!(FLATTEN_VISITS.get() > 0);
        assert!(submission.contains(Some(&participant)));
    }

    #[test]
    fn warm_off_output_projection_avoids_visiting_ordinary_descendants() {
        let root = Node::default();
        let viewport = Rect::new(0, 0, 100, 100);
        color(&root, viewport);
        let group = Node::default();
        group.set_position(Point::new(300, 20));
        let mut last = None;
        for i in 0..256 {
            last = Some(color(&group, Rect::new(i, 0, 2, 2)));
        }
        root.add_child(group).unwrap();
        let last = last.unwrap();
        // The same root and viewport are queried again; count real flatten
        // visits independently of the cost of constructing the projection.
        for committed in [false, true] {
            equal_plan(&root, viewport, committed);
            let misses = NodeView::projection_misses();
            assert_eq!(equal_plan(&root, viewport, committed), (3, 259));
            last.with(|n| n.notify_damage(&Region::from(Rect::new(0, 0, 1, 1))))
                .unwrap();
            assert_eq!(equal_plan(&root, viewport, committed), (3, 259));
            assert_eq!(NodeView::projection_misses(), misses);
        }
    }

    #[test]
    fn projection_keeps_protruding_children_order_and_old_new_placements() {
        let root = Node::default();
        let left = Rect::new(-100, 0, 100, 100);
        let right = Rect::new(0, 0, 100, 100);
        color(&root, left);
        color(&root, right);
        let group = Node::default();
        group.set_geometry(Rect::new(300, 0, 10, 10));
        let inner = color(&group, Rect::new(-325, 1, 20, 20));
        let extra = color(&group, Rect::new(-305, 10, 10, 10));
        let group = root.add_child(group).unwrap();
        // Generated operation histories: each move/visibility/reorder and
        // repeated query is checked against the uncached traversal.
        let mut seed = 529u32;
        for _ in 0..128 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let x = (seed % 600) as i32 - 300;
            group.with(|n| n.set_position(Point::new(x, 0))).unwrap();
            inner.with(|n| n.set_visible(seed & 1 == 0)).unwrap();
            inner
                .with(|n| n.notify_damage(&Region::from(Rect::new(1, 1, 1, 1))))
                .unwrap();
            if seed & 2 != 0 {
                group.with(|n| n.raise(&inner)).unwrap();
            } else {
                group.with(|n| n.lower(&inner)).unwrap();
            }
            for viewport in [left, right] {
                for committed in [true, false] {
                    equal_plan(&root, viewport, committed);
                }
            }
        }
        // Removed child retained elsewhere; reattachment changes ancestry,
        // not the cached subtree's local geometry.
        let detached = group.with(|n| n.remove_child(&extra)).flatten().unwrap();
        root.add_child(detached).unwrap();
        for viewport in [left, right] {
            for committed in [true, false] {
                equal_plan(&root, viewport, committed);
            }
        }
    }

    #[test]
    fn client_effects_and_unknown_dynamic_bounds_keep_committed_walk() {
        let root = Node::default();
        let viewport = Rect::new(0, 0, 100, 100);
        color(&root, viewport);
        let group = Node::default();
        group.set_position(Point::new(300, 0));
        let surface = SurfaceNode::create("surface outside output");
        surface.set_geometry(Rect::new(0, 0, 40, 40));
        let surface = group.add_child(surface).unwrap();
        let group = root.add_child(group).unwrap();
        // Plane planning cannot assume surfaces contain no backdrop reads.
        assert_eq!(equal_plan(&root, viewport, true), (4, 4));
        assert_eq!(equal_plan(&root, viewport, false), (3, 4));
        surface
            .with(|node| {
                SurfaceNode::set_background_blur(
                    node,
                    Blur {
                        rect: Rect::new(0, 0, 40, 40),
                        glass: GlassParams {
                            plain_sigma: 8.,
                            ignores_opaque_backdrop: true,
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                )
            })
            .unwrap();
        // Live effect barriers still come from the current SurfaceNode.
        assert_eq!(equal_plan(&root, viewport, true), (4, 4));
        group
            .with(|node| node.set_position(Point::new(50, 0)))
            .unwrap();
        assert_eq!(equal_plan(&root, viewport, true), (4, 4));
        assert!(collect::<true>(&root, viewport, true).1[0]);

        struct Dynamic(Cell<bool>);
        impl NodeBehavior for Dynamic {
            fn content(&self) -> Content {
                Content::Opaque
            }
            fn absolute_paint_bounds(&self, node: &NodeView) -> Rect {
                if self.0.get() {
                    Rect::new(0, 0, 30, 30)
                } else {
                    node.absolute_geometry()
                }
            }
        }
        let dynamic = Rc::new(Dynamic(Cell::new(false)));
        let far = Node::default();
        far.set_position(Point::new(1000, 0));
        let body = Node::with_behavior("dynamic", dynamic.clone());
        body.set_geometry(Rect::new(0, 0, 10, 10));
        far.add_child(body).unwrap();
        root.add_child(far).unwrap();
        for visible in [false, true] {
            dynamic.0.set(visible); // No notify_changed, generic behavior.
            equal_plan(&root, viewport, true);
            equal_plan(&root, viewport, false);
        }
    }
}
