// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Original scene root/size, per-output damage and draw traversal.
use super::{
    damage_tracker::DamageTracker,
    node::{Node, NodeView},
    overlay_candidate::remove_occluded_presentation,
};
use crate::render::{
    output_render_context::OutputRenderContext,
    renderer::{BackdropPass, Color, Renderer},
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::{cell::RefCell, collections::BTreeMap};

pub struct Scene {
    root: Node,
    background: Color,
    damage_trackers: RefCell<BTreeMap<String, DamageTracker>>,
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            root: Node::new("root"),
            background: Color::default(),
            damage_trackers: RefCell::default(),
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
    pub fn viewport_for(&self, context: &OutputRenderContext) -> Rect {
        if context.logical_viewport.is_empty() {
            self.root.geometry()
        } else {
            context.logical_viewport
        }
    }

    pub fn requires_full_repaint(&self, viewport: Rect) -> bool {
        fn visit(node: &NodeView, viewport: Rect) -> bool {
            node.is_visible()
                && ((node.requires_full_repaint() && node.absolute_geometry().intersects(viewport))
                    || node
                        .children()
                        .iter()
                        .any(|child| child.with(|node| visit(node, viewport)).unwrap_or(false)))
        }
        visit(&self.root, viewport)
    }

    /// Original color-tag count short-circuit; include hidden nodes because
    /// they can be revealed by capture/animation.
    pub fn has_color_managed_content(&self, viewport: Rect) -> bool {
        fn visit(node: &NodeView, viewport: Rect, mut transformed: bool) -> bool {
            if !node.subtree_has_color_tags() {
                return false;
            }
            if !transformed && !viewport.is_empty() && node.paints_subtree() {
                transformed = node.absolute_paint_bounds().intersects(viewport);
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
                tracker.has_damage(
                    &self.root,
                    self.viewport_for(context),
                    context.scale,
                    context.transform,
                )
            })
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

    fn render_tree_and_finish(&self, renderer: &mut dyn Renderer) {
        self.paint_tree(renderer);
        if let Some(submission) = &mut renderer.state_mut().presentation_submission {
            remove_occluded_presentation(&self.root, self.size(), submission);
        }
        if !renderer.state().capturing {
            self.root.collect_retired();
        }
    }

    /// Original Scene::render. Capture neither changes per-output damage
    /// history nor drops retained scene nodes. Renderer owns frame submission.
    pub fn render(&self, renderer: &mut dyn Renderer) {
        if renderer.state().capturing {
            self.render_tree_and_finish(renderer);
            return;
        }
        let context = renderer.state().output_context().clone();
        let (damage, samples, scope, kept) = {
            let mut trackers = self.damage_trackers.borrow_mut();
            let tracker = trackers.entry(context.output_id.clone()).or_default();
            let damage = tracker.update(
                &self.root,
                self.viewport_for(&context),
                context.scale,
                context.transform,
                None,
            );
            let scope = tracker.scope();
            let keeps = |owner| renderer.keeps_backdrop(scope, owner);
            (
                damage,
                tracker.samples(Some(&keeps)),
                scope,
                tracker.kept_backdrops(&keeps),
            )
        };
        renderer.prepare_damage(&damage, &samples);
        let mut pass = BackdropPass::new(renderer, scope, &kept);
        self.render_tree_and_finish(pass.renderer());
    }
}
