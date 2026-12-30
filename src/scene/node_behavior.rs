// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Original Node virtual render behavior, ColorNode and non-owning TextureNode.
//! Use downcast-rs (already a Smithay dependency) for safe role-specific access.
use super::node::{Content, Node, NodeView};
use crate::render::{
    renderer::{Color, Renderer},
    texture::Texture,
};
use downcast_rs::{Downcast, impl_downcast};
use lawn_toolkit::base::geometry::{PointF, Rect};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

/// Original virtual hooks; each concrete node owns its renderer-specific state.
pub trait NodeBehavior: Downcast {
    fn render(&self, node: &NodeView, renderer: &mut dyn Renderer) {
        if node.is_visible() {
            node.render_subtree(renderer);
        }
    }
    fn paint(&self, _: &NodeView, _: &mut dyn Renderer, _: Rect) {}
    fn paint_backdrop(&self, _: &NodeView, _: &mut dyn Renderer, _: Rect) {}
    fn paint_over_children_below(&self, _: &NodeView, _: &mut dyn Renderer, _: Rect) {}
    fn absolute_paint_bounds(&self, node: &NodeView) -> Rect {
        node.absolute_geometry()
    }
    fn content(&self) -> Content {
        Content::None
    }
    /// True only for the original WindowAnimation role (not generic effects).
    fn is_window_animation(&self) -> bool {
        false
    }
    fn paints_subtree(&self) -> bool {
        false
    }
    fn requires_full_repaint(&self) -> bool {
        self.paints_subtree()
    }
    /// Opt-in only for behaviors whose output writes are ordinary paints,
    /// not framebuffer reads/effects with cross-pixel dependencies.
    fn sparse_repaint_safe(&self) -> bool {
        false
    }
    /// The normal output pass reaches descendants only through their own
    /// NodeView::render entry points, in the same output context. No saved
    /// image, replay or direct child/sibling body paint may bypass a clip.
    /// This is independent of sparse_repaint_safe's local-pixel proof.
    fn honors_output_subtree_clips(&self) -> bool {
        false
    }
    /// Opt in only when the actual render entry point immediately returns:
    /// no pixels, subtree sampling, animation advance or frame callback.
    /// This is a current-state paint fact, not a visibility/capture grant.
    fn idle_render_noop(&self) -> bool {
        false
    }
    fn paints_when_hidden(&self) -> bool {
        false
    }
    fn redraws_subtree(&self, _: Rect, _: f64) -> bool {
        false
    }
    fn redraws_subtree_for(&self, _node: &NodeView, viewport: Rect, scale: f64) -> bool {
        self.redraws_subtree(viewport, scale)
    }
    fn accepts_input(&self, _: PointF) -> bool {
        true
    }
    fn occludes_output(&self, _: &NodeView, _: &dyn Renderer) -> bool {
        false
    }
    fn occludes_viewport(&self, _: &NodeView, _: Rect) -> bool {
        false
    }
    fn render_siblings_below(
        &self,
        _: &NodeView,
        _: &mut dyn Renderer,
        _: usize,
        _: usize,
    ) -> bool {
        false
    }
    fn is_retired(&self) -> bool {
        false
    }
    fn finish_retiring(&self, node: &NodeView) {
        for child in node.children() {
            child.with(NodeView::finish_retiring);
        }
    }
    fn release_render_resources(&self, node: &NodeView) {
        for child in node.children() {
            child.with(NodeView::release_render_resources);
        }
    }
}
impl_downcast!(NodeBehavior);

pub(super) struct PlainNode;
impl NodeBehavior for PlainNode {
    fn honors_output_subtree_clips(&self) -> bool {
        true // default render / render_subtree traversal
    }
    fn sparse_repaint_safe(&self) -> bool {
        true
    }
}

pub struct ColorNode {
    color: Cell<Color>,
}
impl ColorNode {
    pub fn create(color: Color, name: impl Into<String>) -> Node {
        Node::with_behavior(
            name,
            Rc::new(Self {
                color: Cell::new(color),
            }),
        )
    }
    /// Returns false if the supplied node is not a ColorNode.
    pub fn set_color(node: &NodeView, color: Color) -> bool {
        let Some(behavior) = node.behavior::<Self>() else {
            return false;
        };
        if behavior.color.get() != color {
            behavior.color.set(color);
            node.notify_changed();
        }
        true
    }
    pub fn color(&self) -> Color {
        self.color.get()
    }
}
impl NodeBehavior for ColorNode {
    fn honors_output_subtree_clips(&self) -> bool {
        true // default render / render_subtree traversal
    }
    fn sparse_repaint_safe(&self) -> bool {
        true
    }
    fn content(&self) -> Content {
        let alpha = self.color.get().a;
        if alpha <= 0.0 {
            Content::None
        } else if alpha >= 1.0 {
            Content::Opaque
        } else {
            Content::Translucent
        }
    }
    fn paint(&self, node: &NodeView, renderer: &mut dyn Renderer, absolute: Rect) {
        if absolute.is_empty()
            || !renderer.draws_into(absolute)
            || renderer
                .state()
                .body_culled(node.damage_id().value(), absolute)
        {
            return;
        }
        let mut color = self.color.get();
        let state = renderer.state();
        if state.overwrite_opaque && color.a >= 1.0 {
            color.r *= state.opacity_scale;
            color.g *= state.opacity_scale;
            color.b *= state.opacity_scale;
        } else {
            color.a *= state.opacity_scale;
        }
        renderer.fill_rect(absolute, color);
    }
}

/// The original TextureNode does not own the texture. A weak Rust handle
/// safely expires instead of leaving a dangling GL object pointer.
pub struct TextureNode {
    texture: RefCell<Option<Weak<dyn Texture>>>,
    alpha: Cell<f32>,
}
impl TextureNode {
    pub fn create(texture: Option<&Rc<dyn Texture>>, name: impl Into<String>) -> Node {
        Node::with_behavior(
            name,
            Rc::new(Self {
                texture: RefCell::new(texture.map(Rc::downgrade)),
                alpha: Cell::new(1.0),
            }),
        )
    }
    pub fn set_texture(node: &NodeView, texture: Option<&Rc<dyn Texture>>) -> bool {
        let Some(behavior) = node.behavior::<Self>() else {
            return false;
        };
        *behavior.texture.borrow_mut() = texture.map(Rc::downgrade);
        // The source notifies even if the same texture is re-assigned.
        node.notify_changed();
        true
    }
    pub fn texture(&self) -> Option<Rc<dyn Texture>> {
        self.texture.borrow().as_ref().and_then(Weak::upgrade)
    }
    pub fn alpha(&self) -> f32 {
        self.alpha.get()
    }
    pub fn set_alpha(node: &NodeView, alpha: f32) -> bool {
        let Some(behavior) = node.behavior::<Self>() else {
            return false;
        };
        if behavior.alpha.get() != alpha {
            behavior.alpha.set(alpha);
            node.notify_changed();
        }
        true
    }
}
impl NodeBehavior for TextureNode {
    fn honors_output_subtree_clips(&self) -> bool {
        true // default render / render_subtree traversal
    }
    fn sparse_repaint_safe(&self) -> bool {
        true
    }
    fn content(&self) -> Content {
        if self.texture().is_some() {
            Content::Translucent
        } else {
            Content::None
        }
    }
    fn paint(&self, _: &NodeView, renderer: &mut dyn Renderer, absolute: Rect) {
        if !absolute.is_empty() && renderer.draws_into(absolute) {
            if let Some(texture) = self.texture() {
                renderer.draw_texture(texture.as_ref(), absolute, self.alpha.get());
            }
        }
    }
}
