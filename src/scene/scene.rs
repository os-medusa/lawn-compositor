// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Original scene root/size, per-output damage and draw traversal.
use super::{
    damage_tracker::{BackdropProjection, DamageTracker, DamageViewport},
    node::{Node, NodeView},
    overlay_candidate::remove_occluded_presentation_in_viewport,
};
use crate::render::{
    damage::backdrop_output_source,
    output_render_context::OutputRenderContext,
    renderer::{BackdropPass, Color, Renderer},
};
use lawn_toolkit::base::{
    geometry::{Rect, Size},
    region::Region,
};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

/// Cloneable output damage owner, containing no scene nodes. The binding
/// can settle a later frame event without retaining a borrowed Scene.
#[derive(Clone)]
pub struct SceneDamageHandle(Rc<RefCell<BTreeMap<String, DamageTracker>>>);

pub(crate) struct StagedDisplayDamage {
    pub token: u64,
    pub scope: u64,
    pub presented: u64,
    pub damage: Region,
}

impl SceneDamageHandle {
    pub(crate) fn staged_display_damage(
        &self,
        output_id: &str,
        scope: u64,
        token: u64,
    ) -> Option<StagedDisplayDamage> {
        let trackers = self.0.try_borrow().ok()?;
        let tracker = trackers.get(output_id)?;
        if tracker.scope() != scope {
            return None;
        }
        let (presented, damage) = tracker.staged_display_damage(token)?;
        Some(StagedDisplayDamage {
            token,
            scope,
            presented,
            damage,
        })
    }
    pub fn same_owner(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
    pub fn accept_frame(&self, output_id: &str, token: u64) -> bool {
        self.0
            .borrow_mut()
            .get_mut(output_id)
            .is_some_and(|tracker| tracker.accept_output(token))
    }
    pub fn present_frame(&self, output_id: &str, token: u64) -> bool {
        self.0
            .borrow_mut()
            .get_mut(output_id)
            .is_some_and(|tracker| tracker.present_output(token))
    }
    pub fn discard_frame(&self, output_id: &str, token: u64) -> bool {
        self.0
            .borrow_mut()
            .get_mut(output_id)
            .is_some_and(|tracker| tracker.discard_output(token))
    }
    pub fn tracker_scope(&self, output_id: &str) -> Option<u64> {
        self.0.borrow().get(output_id).map(DamageTracker::scope)
    }
    pub fn forget_output(&self, output_id: &str) {
        self.0.borrow_mut().remove(output_id);
    }
    /// A retired binding must not delete a replacement binding's tracker
    /// if a connector name was reused before the old owner was dropped.
    pub fn forget_output_if_scope(&self, output_id: &str, scope: u64) -> bool {
        let mut trackers = self.0.borrow_mut();
        if trackers
            .get(output_id)
            .is_none_or(|tracker| tracker.scope() != scope)
        {
            return false;
        }
        trackers.remove(output_id);
        true
    }
}

pub struct Scene {
    root: Node,
    background: Color,
    damage_trackers: Rc<RefCell<BTreeMap<String, DamageTracker>>>,
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            root: Node::new("root"),
            background: Color::default(),
            damage_trackers: Rc::default(),
        }
    }
}
impl Scene {
    pub fn root(&self) -> &NodeView {
        &self.root
    }
    pub fn set_size(&self, size: Size) {
        self.root.set_geometry(Rect::from(size));
    }
    pub fn size(&self) -> Size {
        self.root.geometry().size()
    }
    pub fn background(&self) -> Color {
        self.background
    }
    pub fn set_background(&mut self, color: Color) {
        self.background = color;
        self.root.notify_changed();
    }
    fn damage_viewport(&self, context: &OutputRenderContext) -> DamageViewport {
        if context.logical_viewport.is_empty() {
            DamageViewport::Geometry(self.root.geometry())
        } else {
            let viewport = context.logical_viewport;
            let scale = context.scale;
            let overhang = if scale.fract() == 0. { 0. } else { 1. };
            // Logical repaint mapping must cover every source pixel. Keep
            // alternate content rectangles and unproved maps conservative.
            let source = if context.transform == 0
                && (context.native_content_rect.is_empty()
                    || context.native_content_rect == Rect::from(context.native_target_size))
                && (f64::from(viewport.width()) * scale + overhang).ceil()
                    >= f64::from(context.native_target_size.width)
                && (f64::from(viewport.height()) * scale + overhang).ceil()
                    >= f64::from(context.native_target_size.height)
            {
                backdrop_output_source(
                    context.logical_viewport,
                    context.native_target_size,
                    context.scale,
                )
            } else {
                None
            };
            DamageViewport::SceneOutput(
                context.logical_viewport,
                source.map(BackdropProjection::Proven),
            )
        }
    }
    pub fn viewport_for(&self, context: &OutputRenderContext) -> Rect {
        if context.logical_viewport.is_empty() {
            self.root.geometry()
        } else {
            context.logical_viewport
        }
    }

    pub fn requires_full_repaint(&self, viewport: Rect) -> bool {
        fn visit(node: &NodeView, viewport: Rect) -> bool {
            (node.is_visible() || node.paints_when_hidden())
                && !node.rectangular_group()
                && ((node.requires_full_repaint() && node.absolute_geometry().intersects(viewport))
                    || node
                        .children()
                        .iter()
                        .any(|child| child.with(|node| visit(node, viewport)).unwrap_or(false)))
        }
        visit(&self.root, viewport)
    }

    /// Color path for this display, not for ordinary hidden windows.
    /// Snapshot-transforming ancestors may intentionally display hidden
    /// descendants; keep those conservative while their effect is active.
    pub fn has_color_managed_content(&self, viewport: Rect) -> bool {
        fn visit(node: &NodeView, viewport: Rect, mut transformed: bool) -> bool {
            if !node.subtree_has_color_tags()
                || (!transformed && !node.is_visible() && !node.paints_when_hidden())
            {
                return false;
            }
            if !transformed && node.paints_subtree() {
                if !viewport.is_empty() && !node.absolute_paint_bounds().intersects(viewport) {
                    return false;
                }
                transformed = true;
            }
            (node.has_non_default_color_description()
                && (transformed
                    || viewport.is_empty()
                    || node.absolute_geometry().intersects(viewport)))
                || node.children().iter().any(|child| {
                    child
                        .with(|node| visit(node, viewport, transformed))
                        .unwrap_or(false)
                })
        }
        visit(&self.root, viewport, false)
    }
    pub fn retire_closing(&self) {
        self.root.finish_retiring();
        self.root.collect_retired();
    }

    pub fn has_damage(&self, context: &OutputRenderContext) -> bool {
        self.damage_trackers
            .borrow()
            .get(&context.output_id)
            .is_none_or(|tracker| {
                tracker.output_has_damage(
                    &self.root,
                    self.damage_viewport(context),
                    context.scale,
                    context.transform,
                )
            })
    }

    /// Scheduling look-ahead may certify idle only against the live
    /// history owned by this exact bound output, not a replaced connector
    /// with the same name. A busy or unknown tracker is not idle proof.
    pub(crate) fn try_has_owned_damage(
        &self,
        context: &OutputRenderContext,
        scope: u64,
    ) -> Option<bool> {
        let trackers = self.damage_trackers.try_borrow().ok()?;
        let tracker = trackers.get(&context.output_id)?;
        (tracker.scope() == scope).then(|| {
            tracker.output_has_damage(
                &self.root,
                self.damage_viewport(context),
                context.scale,
                context.transform,
            )
        })
    }

    /// An accepted direct-scanout frame has no Scene::render call, but it
    /// still observes and covers the output's scene damage. The host must
    /// separately invalidate its EGL target when leaving direct scanout.
    pub fn stage_scanout(&self, context: &OutputRenderContext) {
        if context.frame == 0 {
            return;
        }
        self.damage_trackers
            .borrow_mut()
            .entry(context.output_id.clone())
            .or_default()
            .stage_output(
                context.frame,
                &self.root,
                self.damage_viewport(context),
                context.scale,
                context.transform,
            );
    }

    pub fn damage_handle(&self) -> SceneDamageHandle {
        SceneDamageHandle(self.damage_trackers.clone())
    }

    /// Accepted (including DRM queued) is not the same as displayed.
    pub fn accept_frame(&self, output_id: &str, token: u64) -> bool {
        self.damage_handle().accept_frame(output_id, token)
    }

    pub fn present_frame(&self, output_id: &str, token: u64) -> bool {
        self.damage_handle().present_frame(output_id, token)
    }

    pub fn discard_frame(&self, output_id: &str, token: u64) -> bool {
        self.damage_handle().discard_frame(output_id, token)
    }

    /// Removed or reconnected output names must not inherit old tracker state.
    pub fn forget_output(&self, output_id: &str) {
        self.damage_handle().forget_output(output_id);
    }

    fn paint_tree(&self, renderer: &mut dyn Renderer) {
        if !self.root.subtree_occludes_output(renderer) {
            renderer.clear(self.background);
        }
        self.root.render(renderer);
    }

    /// Drawing-only helper; render is the full output damage/presentation pass.
    pub fn draw_tree(&self, renderer: &mut dyn Renderer) {
        self.paint_tree(renderer);
        if !renderer.state().capturing {
            self.root.collect_retired();
        }
    }

    fn finish_tree(
        &self,
        renderer: &mut dyn Renderer,
        evidence: Option<super::ordinary_presentation::Evidence>,
    ) {
        let viewport = self.viewport_for(renderer.state().output_context());
        if !evidence.is_some_and(|e| e.finish(&self.root, renderer, viewport)) {
            if let Some(submission) = &mut renderer.state_mut().presentation_submission {
                remove_occluded_presentation_in_viewport(&self.root, viewport, submission);
            }
        }
        if !renderer.state().capturing {
            self.root.collect_retired();
        }
    }

    /// Original Scene::render. Capture neither changes per-output damage
    /// history nor drops retained scene nodes. Renderer owns frame submission.
    pub fn render(&self, renderer: &mut dyn Renderer) {
        if renderer.state().capturing {
            self.paint_tree(renderer);
            self.finish_tree(renderer, None);
            return;
        }
        let context = renderer.state().output_context().clone();
        let mut regional = true;
        let sparse = self.root.sparse_repaint_safe(&mut regional);
        let state = renderer.state();
        let target_size = context.native_target_size;
        // Only exact integer device coverage admits a rectangular proof.
        // Leave rotated/fractional/letterboxed outputs, nested passes and
        // color-managed paints on their original conservative damage path.
        let regional_draw = (sparse
            && regional
            && context.transform == 0
            && context.scale.is_finite()
            && context.scale > 0.0
            && context.scale.fract() == 0.0
            && !context.logical_viewport.is_empty()
            && context.logical_viewport.x() != i32::MIN
            && context.logical_viewport.y() != i32::MIN
            && !target_size.is_empty()
            && renderer.viewport_size() == target_size
            && (context.native_content_rect.is_empty()
                || context.native_content_rect == Rect::from(target_size))
            && context.logical_viewport.width() as f64 * context.scale == target_size.width as f64
            && context.logical_viewport.height() as f64 * context.scale
                == target_size.height as f64
            && state.raster_scale() == context.scale
            && state.paint_clip.is_none()
            && state.rounded_clips().is_empty()
            && state.opacity_scale == 1.0
            && !state.overwrite_opaque
            && state.window_corners.is_none()
            && !state.reveal_hidden_surfaces
            && !state.suppress_background_blur
            && !state.suppress_window_outlines
            && !state.color_managed())
        .then_some(&*renderer);
        let mutations = Node::control_mutation_epoch();
        let ((damage, body_coverage), samples, scope, kept) = {
            let mut trackers = self.damage_trackers.borrow_mut();
            let tracker = trackers.entry(context.output_id.clone()).or_default();
            let viewport = self
                .damage_viewport(&context)
                .verify_backdrop(renderer.output_backdrop_source());
            let damage = if context.frame == 0 {
                // Stand-alone renderer/tests have no display submission token.
                tracker.update_for_draw(
                    &self.root,
                    viewport,
                    context.scale,
                    context.transform,
                    None,
                    regional_draw,
                )
            } else {
                tracker.stage_output_for_draw(
                    context.frame,
                    &self.root,
                    viewport,
                    context.scale,
                    context.transform,
                    regional_draw,
                    sparse,
                )
            };
            let scope = tracker.scope();
            let keeps = |owner| renderer.keeps_backdrop(scope, owner);
            (
                damage,
                tracker.samples(Some(&keeps)),
                scope,
                tracker.kept_backdrops(&keeps),
            )
        };
        renderer.prepare_scene_damage(&damage, &samples, sparse);
        let mut pass = BackdropPass::new(renderer, scope, &kept);
        // Use the backend's actual repair bounds, not planned damage: EGL
        // may need age/debt repair, and Vulkan currently repaints everything.
        // Sparse scissor gaps inside this bounding clip remain conservative.
        if Node::control_mutation_epoch() == mutations {
            let clip = pass.renderer().state().paint_clip;
            pass.set_culled_bodies(
                body_coverage
                    .into_iter()
                    .filter_map(|proof| {
                        clip.map_or(proof.uncovered.is_empty(), |clip| {
                            !proof.uncovered.intersects_rect(clip)
                        })
                        .then_some((proof.id, proof.bounds))
                    })
                    .collect(),
            );
        }
        let evidence = super::ordinary_presentation::Evidence::before(
            &self.root,
            pass.renderer(),
            self.viewport_for(&context),
        );
        self.paint_tree(pass.renderer());
        // No incomplete image may escape if a source callback unexpectedly
        // mutates the scene after a lower paint has already been skipped.
        if pass.used_body_culling() && Node::control_mutation_epoch() != mutations {
            pass.renderer().fail_frame();
        }
        self.finish_tree(pass.renderer(), evidence);
    }
}
