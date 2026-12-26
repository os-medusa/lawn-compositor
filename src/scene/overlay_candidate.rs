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
use super::{
    node::{Content, NodeRef, NodeView},
    surface_node::SurfaceNode,
};
use crate::{
    compositor::surface::SurfaceBuffer,
    render::{
        damage::K_BACKDROP_BLUR_SUPPORT,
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
#[derive(Clone, Copy)]
enum ContentSource {
    Committed,
    Sampled,
}
fn flatten(node: &NodeView, output: Rect, items: &mut Vec<SceneItem>, source: ContentSource) {
    let output = node
        .overview_clip()
        .map_or(output, |clip| clip.intersected(output));
    if output.is_empty() {
        return;
    }
    if !node.is_visible() && !node.paints_when_hidden() {
        return;
    }
    let bounds = node.absolute_paint_bounds().intersected(output);
    if node.paints_subtree() {
        if !bounds.is_empty() {
            items.push(SceneItem {
                bounds,
                opaque: false,
                surface: None,
                presentation: None,
            });
        }
        return;
    }
    let children = node.children();
    let split = node.children_below_parent().min(children.len());
    for child in children.iter().take(split) {
        child.with(|node| flatten(node, output, items, source));
    }
    let surface = node.behavior::<SurfaceNode>();
    let content = match (&source, &surface) {
        (ContentSource::Committed, Some(surface)) => surface.committed_content(),
        _ => node.content(),
    };
    if content != Content::None && !bounds.is_empty() {
        items.push(SceneItem {
            bounds,
            opaque: content == Content::Opaque,
            surface: (bounds == node.absolute_geometry()
                && surface
                    .as_ref()
                    .is_some_and(|s| s.scanout_buffer().is_some()))
            .then(|| node.reference()),
            presentation: surface.and_then(|s| s.presentation_content()),
        });
    }
    for child in children.iter().skip(split) {
        child.with(|node| flatten(node, output, items, source));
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
    let mut items = Vec::new();
    flatten(root, viewport, &mut items, ContentSource::Sampled);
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
    let viewport = node
        .overview_clip()
        .map_or(viewport, |clip| clip.intersected(viewport));
    if viewport.is_empty() {
        return false;
    }
    if !node.is_visible() && !node.paints_when_hidden() {
        return false;
    }
    (node.is_window_animation()
        && node.paints_subtree()
        && node.absolute_paint_bounds().intersects(viewport))
        || node.children().iter().any(|child| {
            child
                .with(|node| has_animation(node, viewport))
                .unwrap_or(false)
        })
}

fn collect_blur_samples(node: &NodeView, output: Rect, samples: &mut Vec<Rect>) {
    let output = node
        .overview_clip()
        .map_or(output, |clip| clip.intersected(output));
    if output.is_empty() {
        return;
    }
    if !node.is_visible() {
        return;
    }
    if let Some(surface) = node.behavior::<SurfaceNode>() {
        let absolute = node.absolute_geometry();
        let position = node.absolute_position();
        let mut add = |rect: Rect| {
            let visible = rect.intersected(absolute).intersected(output);
            if visible.is_empty() {
                return;
            }
            // Match the original BackdropFilter edge-clamped capture coverage.
            let halo = K_BACKDROP_BLUR_SUPPORT + 2;
            let mut coverage = visible.adjusted(-halo, -halo, halo, halo);
            coverage.move_left(coverage.left().clamp(
                output.left(),
                output.left().max(output.right() - coverage.width()),
            ));
            coverage.move_top(coverage.top().clamp(
                output.top(),
                output.top().max(output.bottom() - coverage.height()),
            ));
            samples.push(coverage.intersected(output));
        };
        if surface.reads_background_blur() {
            let blur = surface.background_blur();
            add(blur.rect.translated(position.x, position.y).united(
                RectF::from(blur.shape.bounding_rect())
                    .translated(f64::from(position.x), f64::from(position.y))
                    .to_enclosing_rect(),
            ));
        }
        if surface.reads_subsurface_blur() {
            add(surface
                .subsurface_blur()
                .rect
                .translated(position.x, position.y));
        }
        if surface.reads_content_glass() {
            add(surface
                .content_glass()
                .rect
                .translated(position.x, position.y));
        }
    }
    for child in node.children() {
        child.with(|node| collect_blur_samples(node, output, samples));
    }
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
fn device_pixels_around(bounds: Rect, scale: f64) -> Rect {
    const EPSILON: f64 = 0.01;
    let far_edge = |start: i32, extent: i32| {
        (((f64::from(start) + f64::from(extent)) * scale - EPSILON).ceil() as i32)
            .max(((f64::from(start) * scale).round() + (f64::from(extent) * scale).round()) as i32)
    };
    Rect::from_edges(
        (f64::from(bounds.left()) * scale + EPSILON).floor() as i32,
        (f64::from(bounds.top()) * scale + EPSILON).floor() as i32,
        far_edge(bounds.left(), bounds.width()),
        far_edge(bounds.top(), bounds.height()),
    )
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
    let local =
        |rect: Rect| rect.translated(output.x().saturating_neg(), output.y().saturating_neg());
    let mut items = Vec::new();
    flatten(root, output, &mut items, ContentSource::Committed);

    if let Some(item) = items.last() {
        if item.opaque && item.bounds == output && item_is_unscaled(item, output_pixels) {
            plan.primary = make_candidate(item, Rect::from(output_pixels), 0);
            if plan.has_direct_scanout() {
                return plan;
            }
        }
    }

    if max_overlays == 0 {
        return plan;
    }
    let mut blur_samples = Vec::new();
    collect_blur_samples(root, output, &mut blur_samples);
    let mut promoted = Vec::new();
    for (i, item) in items.iter().enumerate().rev() {
        if promoted.len() == max_overlays {
            break;
        }
        if item.surface.is_none() || !item.opaque {
            continue;
        }
        let Some(display) = overlay_display_rect(local(item.bounds), output_pixels, scale) else {
            continue;
        };
        if !item_is_unscaled(item, display.size()) {
            continue;
        }
        let occluded = items[i + 1..]
            .iter()
            .any(|above| device_pixels_around(local(above.bounds), scale).intersects(display))
            || blur_samples
                .iter()
                .any(|sample| sample.intersects(item.bounds));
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
