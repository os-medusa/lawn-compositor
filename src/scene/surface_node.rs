// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Original SurfaceNode texture ownership, blur regions and draw ordering.
//! Committed attachment facts are independent of the sampler cache.
use super::{
    node::{Content, Node, NodeView},
    node_behavior::NodeBehavior,
};
use crate::{
    compositor::{dmabuf_buffer::PreparedSample, surface::SurfaceBuffer},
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
    /// Shared shell/producer storage: never overwrite this via a SHM upload.
    Texture(Rc<dyn Texture>),
    /// Private upload backing owned by this node.
    Copied(Rc<dyn Texture>),
    Imported(Rc<PreparedSample>),
}
impl SurfaceTexture {
    pub fn texture(&self) -> &dyn Texture {
        match self {
            Self::Texture(texture) | Self::Copied(texture) => texture.as_ref(),
            Self::Imported(imported) => imported.texture(),
        }
    }
}

/// Facts of the last *applied* wl_surface attachment, never the pending or
/// merely cached subsurface state. Copied storage need not be kept alive to
/// block an occluded plane. A scanout-capable buffer keeps its own acquire
/// dependency even if another surface attaches that same wl_buffer again.
enum CommittedBufferView {
    Empty,
    Composited,
    Scanout {
        buffer: Rc<dyn SurfaceBuffer>,
        acquire: Rc<SyncFence>,
    },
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
    committed: RefCell<Option<CommittedBufferView>>,
    sample_ready: Cell<bool>,
    last_sample_present: Cell<bool>,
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
            committed: RefCell::default(),
            sample_ready: Cell::new(false),
            last_sample_present: Cell::new(false),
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
        if self.sample_ready.get() {
            self.texture.borrow().clone()
        } else {
            None
        }
    }
    pub fn set_texture(node: &NodeView, texture: Option<SurfaceTexture>) {
        let Some(s) = node.behavior::<Self>() else {
            return;
        };
        // Retiring the previous generation at commit must not turn every tiny
        // DMA-BUF update into a full-node invalidation.
        let changed = s.last_sample_present.replace(texture.is_some()) != texture.is_some();
        if let Some(texture) = &texture {
            texture
                .texture()
                .metadata()
                .content_opaque
                .set(s.opaque.get());
        }
        s.sample_ready.set(texture.is_some());
        let previous = s.texture.replace(texture);
        drop(previous);
        if changed {
            node.notify_changed();
        }
    }
    pub fn take_texture(node: &NodeView) -> Option<SurfaceTexture> {
        let s = node.behavior::<Self>()?;
        let texture = s.texture();
        s.texture.borrow_mut().take();
        s.sample_ready.set(false);
        s.last_sample_present.set(false);
        node.notify_changed();
        texture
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
    /// Called exactly once per applied attachment. Do not hold all SHM
    /// wl_buffers here: their copy/release is governed by UploadBuffer.
    pub fn commit_buffer(&self, buffer: Option<Rc<dyn SurfaceBuffer>>) {
        let view = match buffer {
            None => CommittedBufferView::Empty,
            Some(buffer) if buffer.scanout_buffer().is_some() => {
                let acquire = buffer.buffer().acquire_fence();
                CommittedBufferView::Scanout { buffer, acquire }
            }
            Some(_) => CommittedBufferView::Composited,
        };
        let detached = matches!(view, CommittedBufferView::Empty);
        let previous = self.committed.replace(Some(view));
        drop(previous);
        // Never paint a previous client attachment during capture or fallback.
        // A private copied allocation may still be reused by the next upload.
        self.sample_ready.set(false);
        if detached || !matches!(*self.texture.borrow(), Some(SurfaceTexture::Copied(_))) {
            let previous = self.texture.borrow_mut().take();
            drop(previous);
        }
    }
    pub fn scanout_view(&self) -> Option<(Rc<dyn SurfaceBuffer>, Rc<SyncFence>)> {
        match self.committed.borrow().as_ref()? {
            CommittedBufferView::Scanout { buffer, acquire } => {
                Some((buffer.clone(), acquire.clone()))
            }
            _ => None,
        }
    }
    pub fn scanout_buffer(&self) -> Option<Rc<dyn SurfaceBuffer>> {
        self.scanout_view().map(|(buffer, _)| buffer)
    }
    /// Plane planning must see every new SHM/shared surface above the
    /// candidate, even when its texture has never been uploaded. Non-protocol
    /// nodes (e.g. drag snapshots) are still described by their texture.
    pub(super) fn committed_content(&self) -> Content {
        let has_content = match self.committed.borrow().as_ref() {
            Some(CommittedBufferView::Empty) => false,
            Some(_) => true,
            None => self.texture().is_some(),
        };
        self.classify_content(has_content)
    }
    pub(crate) fn reusable_copy(&self) -> Option<SurfaceTexture> {
        match self.texture.borrow().as_ref() {
            Some(SurfaceTexture::Copied(texture)) => Some(SurfaceTexture::Copied(texture.clone())),
            _ => None,
        }
    }
    fn classify_content(&self, has_content: bool) -> Content {
        if !has_content {
            Content::None
        } else if !self.has_background_blur() && self.is_opaque() && self.alpha() >= 1.0 {
            Content::Opaque
        } else {
            Content::Translucent
        }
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

    /// A child's opaque body may hide the parent's texture only if it
    /// paints next. An intervening draw could need the parent as a backdrop.
    fn covering_child(&self, node: &NodeView, renderer: &dyn Renderer) -> Option<SurfaceTexture> {
        let state = renderer.state();
        if state.capturing
            || state.reveal_hidden_surfaces
            || state.opacity_scale != 1.0
            || state.overwrite_opaque
            || !self.content_glass.borrow().rect.is_empty()
        {
            return None;
        }
        let children = node.children();
        let above = children.get(node.children_below_parent()..)?;
        // Non-surface siblings may replace the ordinary draw traversal.
        if !above.iter().all(|child| {
            child
                .with(|node| node.behavior::<Self>().is_some())
                .unwrap_or(false)
        }) {
            return None;
        }
        above.first()?.with(|child| {
            let surface = child.behavior::<Self>()?;
            if !child.is_visible()
                || child.children_below_parent() != 0
                || child.is_promoted_to_overlay()
                || child.is_excluded_from_capture()
                || child.overview_clip().is_some()
                || child.geometry() != Rect::from(node.geometry().size())
                || surface.content() != Content::Opaque
                || surface.alpha() != 1.0
                || surface.has_subsurface_blur()
                || !surface.content_glass.borrow().rect.is_empty()
                || !surface.texture_mapping().is_identity()
                || surface.color.get() != ColorDescription::default()
                || !child.children().iter().all(|grandchild| {
                    grandchild
                        .with(|node| node.behavior::<Self>().is_some())
                        .unwrap_or(false)
                })
            {
                return None;
            }
            let texture = surface.texture()?;
            // Keep the imported child's normal fence wait and GPU read pin
            // in its actual paint. A failure there rejects the frame on GLES.
            renderer
                .can_reuse_texture(texture.texture())
                .then_some(texture)
        })?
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
    fn honors_output_subtree_clips(&self) -> bool {
        true // normal render_subtree traversal; effects need a separate proof
    }
    fn sparse_repaint_safe(&self) -> bool {
        // Opaque-backdrop substitution can still enter the blur drawing
        // path although its dependency tracker reports no sampled pixels.
        !self.has_background_blur() && !self.has_subsurface_blur() && !self.reads_content_glass()
    }
    fn content(&self) -> Content {
        self.classify_content(self.texture().is_some())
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
        if !renderer.draws_into(absolute)
            || (matches!(&texture, SurfaceTexture::Copied(_))
                && renderer
                    .state()
                    .body_culled(node.damage_id().value(), absolute))
        {
            if self.alpha() > 0.0 {
                renderer.record_presentation(presentation.as_ref(), absolute);
            }
            return;
        }
        if let SurfaceTexture::Imported(sample) = &texture {
            if !renderer.wait_fence(sample.acquire()) || !renderer.retain_gpu_sample(sample) {
                return;
            }
        } else if !renderer.wait_fence(&SyncFence::default()) {
            return;
        }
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
                let covered = self
                    .covering_child(node, restore.renderer)
                    .is_some_and(|cover| {
                        restore.renderer.draw_covered_texture(
                            texture.texture(),
                            cover.texture(),
                            absolute,
                            alpha,
                            &mapping,
                        )
                    });
                if !covered {
                    restore.renderer.draw_texture_mapped(
                        texture.texture(),
                        absolute,
                        alpha,
                        &mapping,
                    );
                }
            }
        }
        self.paint_content_glass(renderer, absolute);
        if self.alpha() > 0.0 {
            renderer.record_presentation(presentation.as_ref(), absolute);
        }
    }
    fn paint_backdrop(&self, node: &NodeView, renderer: &mut dyn Renderer, absolute: Rect) {
        if !self.sample_ready.get()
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
