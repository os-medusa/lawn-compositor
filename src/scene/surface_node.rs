// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Original SurfaceNode texture ownership, blur regions and draw ordering.
//! Actual EGL texture/scanout imports and SurfaceHierarchy attachment follow.
use super::{
    node::{Content, Node, NodeView},
    node_behavior::NodeBehavior,
};
use crate::{
    compositor::{dmabuf_buffer::ImportedTexture, surface::SurfaceBuffer},
    render::{
        color_description::ColorDescription,
        glass::{BackdropItem, GlassParams, samples_alike},
        presentation::PresentationContent,
        renderer::{Renderer, uses_opaque_backdrop},
        rounded_shape::RoundedShape,
        sync_fence::SyncFence,
        texture::Texture,
    },
};
use lawn_toolkit::{
    base::{
        geometry::{Point, Rect, RectF},
        region::Region,
        transform::AffineTransform,
    },
    ui::path::Path,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

/// The imported variant keeps the client's fd ownership alongside its
/// texture; the draw call sees the real underlying texture.
#[derive(Clone)]
pub enum SurfaceTexture {
    Texture(Rc<dyn Texture>),
    Imported(Rc<ImportedTexture>),
}
impl SurfaceTexture {
    pub fn texture(&self) -> &dyn Texture {
        match self {
            Self::Texture(texture) => texture.as_ref(),
            Self::Imported(imported) => imported.texture(),
        }
    }
}

#[derive(Clone, Default, PartialEq)]
pub struct Blur {
    pub rect: Rect,
    pub radius: i32,
    pub glass: GlassParams,
    pub shape: Path,
    pub items: Vec<BackdropItem>,
}
#[derive(Clone, Default, PartialEq)]
pub struct SubsurfaceBlur {
    pub rect: Rect,
    pub radius: i32,
    pub glass: GlassParams,
    pub shape: Path,
}
#[derive(Clone, Default, PartialEq)]
pub struct ContentGlass {
    pub rect: Rect,
    pub glass: GlassParams,
    pub items: Vec<BackdropItem>,
}
pub struct SurfaceNode {
    texture: RefCell<Option<SurfaceTexture>>,
    scanout: RefCell<Option<Rc<dyn SurfaceBuffer>>>,
    acquire_fence: RefCell<Rc<SyncFence>>,
    presentation: RefCell<Option<Rc<PresentationContent>>>,
    mapping: RefCell<AffineTransform>,
    color: Cell<ColorDescription>,
    alpha: Cell<f32>,
    opaque: Cell<bool>,
    content_shape: RefCell<Option<Region>>,
    hidden_with_window: Cell<bool>,
    background: RefCell<Blur>,
    subsurface: RefCell<SubsurfaceBlur>,
    content_glass: RefCell<ContentGlass>,
    subsurface_blur_id: Cell<u64>,
    content_glass_id: Cell<u64>,
    content_glass_revision: Cell<u64>,
}

impl SurfaceNode {
    pub fn create(name: impl Into<String>) -> Node {
        let behavior = Rc::new(Self {
            texture: RefCell::default(),
            scanout: RefCell::default(),
            acquire_fence: RefCell::new(Rc::new(SyncFence::default())),
            presentation: RefCell::default(),
            mapping: RefCell::default(),
            color: Cell::default(),
            alpha: Cell::new(1.0),
            opaque: Cell::new(false),
            content_shape: RefCell::default(),
            hidden_with_window: Cell::new(false),
            background: RefCell::default(),
            subsurface: RefCell::default(),
            content_glass: RefCell::default(),
            subsurface_blur_id: Cell::new(0),
            content_glass_id: Cell::new(0),
            content_glass_revision: Cell::new(0),
        });
        let node = Node::with_behavior(name, behavior.clone());
        behavior
            .subsurface_blur_id
            .set(Node::next_damage_id().value());
        behavior
            .content_glass_id
            .set(Node::next_damage_id().value());
        node
    }
    pub fn texture(&self) -> Option<SurfaceTexture> {
        self.texture.borrow().clone()
    }
    pub fn set_texture(node: &NodeView, texture: Option<SurfaceTexture>) {
        let Some(s) = node.behavior::<Self>() else {
            return;
        };
        let changed = s.texture.borrow().is_some() != texture.is_some();
        if let Some(texture) = &texture {
            texture
                .texture()
                .metadata()
                .content_opaque
                .set(s.opaque.get());
        }
        *s.texture.borrow_mut() = texture;
        if changed {
            node.notify_changed();
        }
    }
    pub fn take_texture(node: &NodeView) -> Option<SurfaceTexture> {
        let s = node.behavior::<Self>()?;
        node.notify_changed();
        s.texture.borrow_mut().take()
    }
    pub fn texture_mapping(&self) -> AffineTransform {
        self.mapping.borrow().clone()
    }
    pub fn set_texture_mapping(node: &NodeView, mapping: AffineTransform) {
        let Some(s) = node.behavior::<Self>() else {
            return;
        };
        if *s.mapping.borrow() != mapping {
            *s.mapping.borrow_mut() = mapping;
            node.notify_changed();
        }
    }
    pub fn presentation_content(&self) -> Option<Rc<PresentationContent>> {
        self.presentation.borrow().clone()
    }
    pub fn set_presentation_content(&self, content: Option<Rc<PresentationContent>>) {
        let previous = self.presentation.replace(content);
        drop(previous);
    }
    pub fn set_acquire_fence(&self, fence: SyncFence) {
        *self.acquire_fence.borrow_mut() = Rc::new(fence);
    }
    pub fn acquire_fence(&self) -> Rc<SyncFence> {
        self.acquire_fence.borrow().clone()
    }
    pub fn scanout_buffer(&self) -> Option<Rc<dyn SurfaceBuffer>> {
        self.scanout.borrow().clone()
    }
    pub fn set_scanout_buffer(&self, buffer: Option<Rc<dyn SurfaceBuffer>>) {
        // Only original DMA-BUF-backed buffers have scanout attributes.
        *self.scanout.borrow_mut() = buffer.filter(|b| b.scanout_buffer().is_some());
    }
    pub fn alpha(&self) -> f32 {
        self.alpha.get()
    }
    pub fn set_alpha(node: &NodeView, alpha: f32) {
        let Some(s) = node.behavior::<Self>() else {
            return;
        };
        if s.alpha.get() != alpha {
            s.alpha.set(alpha);
            node.notify_changed();
        }
    }
    pub fn is_opaque(&self) -> bool {
        self.opaque.get() && self.content_shape.borrow().is_none()
    }
    pub fn has_content_shape(&self) -> bool {
        self.content_shape.borrow().is_some()
    }
    pub fn set_opaque(node: &NodeView, opaque: bool) {
        let Some(s) = node.behavior::<Self>() else {
            return;
        };
        if s.opaque.get() != opaque {
            s.opaque.set(opaque);
            if let Some(texture) = s.texture() {
                texture.texture().metadata().content_opaque.set(opaque);
            }
            node.notify_changed();
        }
    }
    pub fn set_content_shape(node: &NodeView, shape: Option<Region>) {
        let Some(s) = node.behavior::<Self>() else {
            return;
        };
        if *s.content_shape.borrow() != shape {
            *s.content_shape.borrow_mut() = shape;
            node.notify_changed();
        }
    }
    pub fn set_hidden_with_window(&self, hidden: bool) {
        self.hidden_with_window.set(hidden);
    }
    pub fn is_hidden_with_window(&self) -> bool {
        self.hidden_with_window.get()
    }
    pub fn set_color_description(node: &NodeView, color: ColorDescription) {
        let Some(s) = node.behavior::<Self>() else {
            return;
        };
        if s.color.get() != color {
            s.color.set(color);
            node.set_color_tagged(color != ColorDescription::default());
            node.notify_changed();
        }
    }
    pub fn background_blur(&self) -> Blur {
        self.background.borrow().clone()
    }
    pub fn subsurface_blur(&self) -> SubsurfaceBlur {
        self.subsurface.borrow().clone()
    }
    pub fn content_glass(&self) -> ContentGlass {
        self.content_glass.borrow().clone()
    }
    pub fn subsurface_blur_id(&self) -> u64 {
        self.subsurface_blur_id.get()
    }
    pub fn content_glass_id(&self) -> u64 {
        self.content_glass_id.get()
    }
    pub fn content_glass_revision(&self) -> u64 {
        self.content_glass_revision.get()
    }
    pub fn has_background_blur(&self) -> bool {
        !self.background.borrow().rect.is_empty()
    }
    pub fn reads_background_blur(&self) -> bool {
        let b = self.background.borrow();
        !b.rect.is_empty() && !uses_opaque_backdrop(&b.glass)
    }
    pub fn has_subsurface_blur(&self) -> bool {
        !self.subsurface.borrow().rect.is_empty()
    }
    pub fn reads_subsurface_blur(&self) -> bool {
        let b = self.subsurface.borrow();
        !b.rect.is_empty() && !uses_opaque_backdrop(&b.glass)
    }
    pub fn reads_content_glass(&self) -> bool {
        let c = self.content_glass.borrow();
        !c.rect.is_empty() && !uses_opaque_backdrop(&c.glass)
    }
    pub fn set_background_blur(node: &NodeView, blur: Blur) {
        let Some(s) = node.behavior::<Self>() else {
            return;
        };
        let old = s.background.borrow();
        if *old == blur {
            return;
        }
        let resampled = old.rect != blur.rect
            || old.shape != blur.shape
            || !samples_alike(&old.glass, &blur.glass);
        drop(old);
        let damage = blur
            .rect
            .united(RectF::from(blur.shape.bounding_rect()).to_enclosing_rect());
        *s.background.borrow_mut() = blur;
        if resampled {
            node.notify_changed();
        } else {
            node.notify_damage(&Region::from(damage));
        }
    }
    pub fn set_subsurface_blur(node: &NodeView, blur: SubsurfaceBlur) {
        let Some(s) = node.behavior::<Self>() else {
            return;
        };
        if *s.subsurface.borrow() != blur {
            *s.subsurface.borrow_mut() = blur;
            node.notify_changed();
        }
    }
    pub fn set_content_glass(node: &NodeView, items: &[BackdropItem], glass: GlassParams) {
        let Some(s) = node.behavior::<Self>() else {
            return;
        };
        let mut bounds = RectF::default();
        let mut shown = Vec::new();
        for item in items {
            let visible = if item.clip.is_empty() {
                item.rect
            } else {
                item.rect.intersected(item.clip)
            };
            if item.opacity <= 0.001 || visible.is_empty() {
                continue;
            }
            shown.push(item.clone());
            bounds = if bounds.is_empty() {
                visible
            } else {
                bounds.united(visible)
            };
        }
        let rect = if bounds.is_empty() {
            Rect::default()
        } else {
            bounds.to_enclosing_rect()
        };
        let new = ContentGlass {
            rect,
            glass,
            items: shown,
        };
        let old = s.content_glass.borrow();
        if *old == new {
            return;
        }
        let repaint = Region::from_rects(&[old.rect, rect]);
        drop(old);
        *s.content_glass.borrow_mut() = new;
        s.content_glass_revision
            .set(s.content_glass_revision.get().wrapping_add(1));
        node.notify_damage(&repaint);
    }

    fn paint_content_glass(&self, renderer: &mut dyn Renderer, absolute: Rect) {
        if !self.reads_content_glass() {
            return;
        }
        let c = self.content_glass();
        let bounds = c.rect.translated(absolute.x(), absolute.y());
        if !renderer.draws_into(bounds) {
            return;
        }
        let owner = if renderer.state().suppress_background_blur {
            0
        } else {
            self.content_glass_id()
        };
        renderer.draw_background_blur_items(
            bounds,
            &translated(c.items, absolute.top_left()),
            absolute,
            &c.glass,
            owner,
        );
    }
}

fn translated(mut items: Vec<BackdropItem>, origin: Point) -> Vec<BackdropItem> {
    for item in &mut items {
        let (x, y) = (f64::from(origin.x), f64::from(origin.y));
        item.rect = item.rect.translated(x, y);
        if !item.clip.is_empty() {
            item.clip = item.clip.translated(x, y);
        }
    }
    items
}

struct RestoreSourceColor<'a> {
    renderer: &'a mut dyn Renderer,
    previous: ColorDescription,
}
impl Drop for RestoreSourceColor<'_> {
    fn drop(&mut self) {
        self.renderer
            .state_mut()
            .set_source_color_description(self.previous);
    }
}

impl NodeBehavior for SurfaceNode {
    fn content(&self) -> Content {
        if self.texture.borrow().is_none() {
            Content::None
        } else if !self.has_background_blur() && self.is_opaque() && self.alpha() >= 1.0 {
            Content::Opaque
        } else {
            Content::Translucent
        }
    }
    fn render(&self, node: &NodeView, renderer: &mut dyn Renderer) {
        if node.is_visible()
            || (self.is_hidden_with_window() && renderer.state().reveal_hidden_surfaces)
        {
            node.render_subtree(renderer);
        }
    }
    fn paint(&self, node: &NodeView, renderer: &mut dyn Renderer, absolute: Rect) {
        let Some(texture) = self.texture() else {
            return;
        };
        if absolute.is_empty() || (node.is_promoted_to_overlay() && !renderer.state().capturing) {
            return;
        }
        let presentation = self.presentation_content();
        if !renderer.draws_into(absolute) {
            if self.alpha() > 0.0 {
                renderer.record_presentation(presentation.as_ref(), absolute);
            }
            return;
        }
        renderer.wait_fence(&self.acquire_fence());
        let alpha = self.alpha() * renderer.state().opacity_scale;
        {
            let previous = renderer.state().source_color_description();
            let restore = RestoreSourceColor { renderer, previous };
            restore
                .renderer
                .state_mut()
                .set_source_color_description(self.color.get());
            let mapping = self.texture_mapping();
            if let Some(shape) = self.content_shape.borrow().clone() {
                let region = shape.intersected(&Region::from(Rect::from(absolute.size())));
                for rect in region.rects() {
                    restore.renderer.push_rounded_clip(RoundedShape {
                        bounds: RectF::from(rect.translated(absolute.x(), absolute.y())),
                        ..Default::default()
                    });
                    restore.renderer.draw_texture_mapped(
                        texture.texture(),
                        absolute,
                        alpha,
                        &mapping,
                    );
                    restore.renderer.pop_rounded_clip();
                }
            } else {
                restore
                    .renderer
                    .draw_texture_mapped(texture.texture(), absolute, alpha, &mapping);
            }
        }
        self.paint_content_glass(renderer, absolute);
        if self.alpha() > 0.0 {
            renderer.record_presentation(presentation.as_ref(), absolute);
        }
    }
    fn paint_backdrop(&self, node: &NodeView, renderer: &mut dyn Renderer, absolute: Rect) {
        if self.texture.borrow().is_none()
            || absolute.is_empty()
            || (node.is_promoted_to_overlay() && !renderer.state().capturing)
        {
            return;
        }
        if !renderer.draws_into(absolute)
            || !self.has_background_blur()
            || renderer.state().suppress_background_blur
        {
            return;
        }
        let blur = self.background_blur();
        let bounds = blur.rect.translated(absolute.x(), absolute.y());
        if !blur.items.is_empty() {
            renderer.draw_background_blur_items(
                bounds,
                &translated(blur.items, absolute.top_left()),
                absolute,
                &blur.glass,
                node.damage_id().value(),
            );
        } else {
            renderer.draw_background_blur(
                bounds,
                blur.radius,
                absolute,
                &blur.glass,
                &blur
                    .shape
                    .translated(f64::from(absolute.x()), f64::from(absolute.y())),
                node.damage_id().value(),
            );
        }
    }
    fn paint_over_children_below(&self, _: &NodeView, renderer: &mut dyn Renderer, absolute: Rect) {
        if !self.has_subsurface_blur() || absolute.is_empty() {
            return;
        }
        let blur = self.subsurface_blur();
        let bounds = blur.rect.translated(absolute.x(), absolute.y());
        if !renderer.draws_into(bounds) {
            return;
        }
        let owner = if renderer.state().suppress_background_blur {
            0
        } else {
            self.subsurface_blur_id()
        };
        renderer.draw_background_blur(
            bounds,
            blur.radius,
            absolute,
            &blur.glass,
            &blur
                .shape
                .translated(f64::from(absolute.x()), f64::from(absolute.y())),
            owner,
        );
    }
}
