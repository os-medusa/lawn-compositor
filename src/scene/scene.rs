// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Original root/size/background and scene traversal contracts. DamageTracker
//! and full output frame integration will attach to this exact owned root.
use super::node::{Node, NodeView};
use crate::render::{
    output_render_context::OutputRenderContext,
    renderer::{Color, Renderer},
};
use lawn_toolkit::base::geometry::{Rect, Size};

pub struct Scene {
    root: Node,
    background: Color,
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            root: Node::new("root"),
            background: Color::default(),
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

    /// The original Scene::render's drawing portion. The caller still owns
    /// damage preparation and presentation removal until the full frame
    /// path is connected; this does not implicitly submit a GPU frame.
    pub fn draw_tree(&self, renderer: &mut dyn Renderer) {
        if !self.root.subtree_occludes_output(renderer) {
            renderer.clear(self.background);
        }
        self.root.render(renderer);
        if !renderer.state().capturing {
            self.root.collect_retired();
        }
    }
}
