// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use super::{
    node::{Content, Node, NodeView},
    node_behavior::NodeBehavior,
    wallpaper_picture::WallpaperPicture,
};
use crate::render::{
    renderer::{Color, Renderer},
    texture::{PixelFormat, Texture, labelled},
};
use lawn_toolkit::{
    base::geometry::{PointF, Rect, RectF, Size},
    ui::geometry::Color as UiColor,
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gradient {
    pub color: UiColor,
    pub height: i32,
}
fn gradient_strength(position: f64) -> f64 {
    const STOPS: [f64; 6] = [1., 0.896, 0.648, 0.352, 0.104, 0.];
    let at = position.clamp(0., 1.) * 5.;
    let index = (at as usize).min(4);
    let t = at - index as f64;
    STOPS[index] + (STOPS[index + 1] - STOPS[index]) * t
}
struct GradientTexture {
    owner: Weak<()>,
    gradient: Gradient,
    rows: i32,
    texture: Rc<dyn Texture>,
}
#[derive(Default)]
pub struct WallpaperNode {
    picture: RefCell<Option<Rc<WallpaperPicture>>>,
    color: Cell<Color>,
    gradient: Cell<Option<Gradient>>,
    gradient_texture: RefCell<Option<GradientTexture>>,
}
impl WallpaperNode {
    pub fn create() -> Node {
        Node::with_behavior("wallpaper", Rc::new(Self::default()))
    }
    pub fn picture(&self) -> Option<Rc<WallpaperPicture>> {
        self.picture.borrow().clone()
    }
    pub fn color(&self) -> Color {
        self.color.get()
    }
    pub fn gradient(&self) -> Option<Gradient> {
        self.gradient.get()
    }
    pub fn set_picture(node: &NodeView, picture: Option<Rc<WallpaperPicture>>) -> bool {
        let Some(behavior) = node.behavior::<Self>() else {
            return false;
        };
        let same = match (&*behavior.picture.borrow(), &picture) {
            (None, None) => true,
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            _ => false,
        };
        if !same {
            behavior.picture.replace(picture);
            node.notify_changed();
        }
        true
    }
    pub fn set_color(node: &NodeView, color: Color) -> bool {
        let Some(behavior) = node.behavior::<Self>() else {
            return false;
        };
        if behavior.color.get() != color {
            behavior.color.set(color);
            if behavior.picture.borrow().is_none() {
                node.notify_changed();
            }
        }
        true
    }
    pub fn set_gradient(node: &NodeView, gradient: Option<Gradient>) -> bool {
        let Some(behavior) = node.behavior::<Self>() else {
            return false;
        };
        if behavior.gradient.get() != gradient {
            behavior.gradient.set(gradient);
            node.notify_changed();
        }
        true
    }
    fn gradient_texture(&self, renderer: &mut dyn Renderer) -> Option<Rc<dyn Texture>> {
        let gradient = self.gradient.get().filter(|gradient| gradient.height > 0)?;
        let rows =
            ((f64::from(gradient.height) * renderer.state().raster_scale()).round() as i32).max(1);
        let owner = renderer.state().identity();
        if let Some(cached) = self.gradient_texture.borrow().as_ref() {
            if cached.owner.ptr_eq(&owner) && cached.gradient == gradient && cached.rows == rows {
                return Some(cached.texture.clone());
            }
        }
        let bytes = usize::try_from(rows).ok()?.checked_mul(4)?;
        let mut pixels = vec![0u8; bytes];
        for (row, texel) in pixels.chunks_exact_mut(4).enumerate() {
            let alpha = f64::from(gradient.color.a) / 255.
                * gradient_strength((row as f64 + 0.5) / f64::from(rows));
            texel[0] = (f64::from(gradient.color.r) * alpha).round() as u8;
            texel[1] = (f64::from(gradient.color.g) * alpha).round() as u8;
            texel[2] = (f64::from(gradient.color.b) * alpha).round() as u8;
            texel[3] = (255. * alpha).round() as u8;
        }
        let texture = labelled(
            renderer.create_owned_texture(Size::new(1, rows), &pixels, 4, PixelFormat::Rgba8888),
            "wallpaper gradient",
        )
        .map(Rc::<dyn Texture>::from);
        self.gradient_texture
            .replace(texture.as_ref().map(|texture| GradientTexture {
                owner,
                gradient,
                rows,
                texture: texture.clone(),
            }));
        texture
    }
    fn paint_into(
        &self,
        node: &NodeView,
        renderer: &mut dyn Renderer,
        target: RectF,
        mapped: bool,
    ) {
        let scale = renderer.state().opacity_scale;
        if let Some(texture) = self.picture().and_then(|picture| picture.texture(renderer)) {
            renderer.draw_texture_f(texture.as_ref(), target, scale);
        } else {
            let mut color = self.color.get();
            if renderer.state().overwrite_opaque && color.a >= 1. {
                color.r *= scale;
                color.g *= scale;
                color.b *= scale;
            } else {
                color.a *= scale;
            }
            renderer.fill_rect_f(target, color);
        }
        if let (Some(gradient), Some(texture)) =
            (self.gradient.get(), self.gradient_texture(renderer))
        {
            let height = if mapped {
                f64::from(gradient.height) * target.height()
                    / f64::from(node.geometry().height().max(1))
            } else {
                f64::from(gradient.height)
            };
            let black = gradient.color.r == 0 && gradient.color.g == 0 && gradient.color.b == 0;
            renderer.draw_texture_f(
                texture.as_ref(),
                RectF::new(target.x(), target.y(), target.width(), height),
                if black { 1. } else { scale },
            );
        }
    }
    pub fn render_mapped(node: &NodeView, renderer: &mut dyn Renderer, target: RectF) {
        if !node.is_visible() || target.is_empty() {
            return;
        }
        if let Some(behavior) = node.behavior::<Self>() {
            behavior.paint_into(node, renderer, target, true);
        }
    }
}
impl NodeBehavior for WallpaperNode {
    fn honors_output_subtree_clips(&self) -> bool {
        true // normal render_subtree traversal; effects need a separate proof
    }
    fn sparse_repaint_safe(&self) -> bool {
        true
    }
    fn content(&self) -> Content {
        Content::Opaque
    }
    fn accepts_input(&self, _: PointF) -> bool {
        false
    }
    fn release_render_resources(&self, _: &NodeView) {
        if let Some(picture) = self.picture() {
            picture.release_texture();
        }
        self.gradient_texture.take();
    }
    fn paint(&self, node: &NodeView, renderer: &mut dyn Renderer, absolute: Rect) {
        if absolute.is_empty() || !renderer.draws_into(absolute) {
            return;
        }
        self.paint_into(node, renderer, RectF::from(absolute), false);
    }
}
