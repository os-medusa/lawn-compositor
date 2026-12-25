// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use super::{caption_button::CaptionButtonType, decoration::Decoration, decoration_theme::Theme};
use crate::{
    render::{
        renderer::{Color, Renderer},
        texture::{PixelFormat, Texture, labelled},
    },
    scene::{
        node::{Content, Node, NodeView},
        node_behavior::NodeBehavior,
    },
    wm::types::center_pixel,
};
use lawn_toolkit::{
    base::{
        geometry::{Rect, Size},
        transform::AffineTransform,
    },
    ui::{bitmap::Format, window_controls},
};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};
struct Caption {
    scale: f64,
    key: String,
    texture: Box<dyn Texture>,
    renderer: Weak<()>,
}
pub struct DecorationNode {
    decoration: Weak<Decoration>,
    theme: Weak<Theme>,
    captions: RefCell<Vec<Caption>>,
}
impl DecorationNode {
    pub fn create(d: &Rc<Decoration>, theme: &Rc<Theme>) -> Node {
        Node::with_behavior(
            "decoration",
            Rc::new(Self {
                decoration: Rc::downgrade(d),
                theme: Rc::downgrade(theme),
                captions: Default::default(),
            }),
        )
    }
    fn paint_frame(&self, r: &mut dyn Renderer, b: Rect, d: &Decoration, theme: &Theme) {
        let Some(w) = d.window() else {
            return;
        };
        let i = w.frame_insets();
        let color = theme.palette().title_bar;
        let frame = if d.is_active() {
            theme.visual_style().active_outline
        } else {
            theme.visual_style().inactive_outline
        };
        let frame = Color { a: 1., ..frame };
        let top = b.height().min(i.top);
        let bottom = (b.height() - top).min(i.bottom);
        for (rect, c) in [
            (Rect::new(b.x(), b.y(), b.width(), top), color),
            (
                Rect::new(b.x(), b.y() + top, i.left, b.height() - top - bottom),
                frame,
            ),
            (
                Rect::new(
                    b.right() - i.right,
                    b.y() + top,
                    i.right,
                    b.height() - top - bottom,
                ),
                frame,
            ),
            (
                Rect::new(b.x(), b.bottom() - bottom, b.width(), bottom),
                frame,
            ),
        ] {
            if !rect.is_empty() {
                r.fill_rect(rect, c)
            }
        }
    }
    fn paint_caption(&self, r: &mut dyn Renderer, b: Rect, d: &Decoration, theme: &Theme) {
        let m = theme.metrics();
        let area = d.caption_area().translated(b.x(), b.y());
        let title = d.title();
        if area.width() <= 0 || title.is_empty() {
            return;
        }
        let color = theme.caption_color(d.is_active());
        let scale = r.state().raster_scale();
        let key = format!(
            "{title}\n{:.3},{:.3},{:.3},{:.3}\n{}:{}",
            color.r,
            color.g,
            color.b,
            color.a,
            m.text_pixel_size,
            area.width()
        );
        let renderer = r.state().identity();
        let mut entries = self.captions.borrow_mut();
        entries.retain(|e| e.renderer.ptr_eq(&renderer));
        let mut index = entries.iter().position(|e| e.scale == scale);
        if index.is_none_or(|i| entries[i].key != key) {
            let text = theme
                .text_renderer()
                .elide_text(&title, m.text_pixel_size, area.width());
            let image = theme
                .text_renderer()
                .render_text(&text, m.text_pixel_size, color, scale);
            if image.size().is_empty() {
                return;
            }
            let logical = Size::new(
                (image.size().width as f64 / scale).ceil() as i32,
                (image.size().height as f64 / scale).ceil() as i32,
            );
            let pixels = Size::new(
                (logical.width as f64 * scale).round() as i32,
                (logical.height as f64 * scale).round() as i32,
            );
            if pixels.width < image.size().width || pixels.height < image.size().height {
                return;
            }
            let stride = (pixels.width as usize) * 4;
            let mut padded = vec![0; stride * pixels.height as usize];
            for row in 0..image.size().height as usize {
                let iw = image.stride() as usize;
                padded[row * stride..row * stride + iw]
                    .copy_from_slice(&image.bits()[row * iw..row * iw + iw]);
            }
            let Some(texture) = labelled(
                r.create_owned_texture(pixels, &padded, stride as i32, PixelFormat::Rgba8888),
                "decoration",
            ) else {
                return;
            };
            let entry = Caption {
                scale,
                key,
                texture,
                renderer,
            };
            if let Some(i) = index {
                entries[i] = entry;
            } else {
                if entries.len() >= 2 {
                    entries.remove(0);
                }
                entries.push(entry);
                index = Some(entries.len() - 1)
            }
        }
        let texture = &*entries[index.unwrap()].texture;
        let size = Size::new(
            (texture.size().width as f64 / scale).round() as i32,
            (texture.size().height as f64 / scale).round() as i32,
        );
        let mut target = Rect::from(size);
        target.move_left(b.left() + (b.width() - size.width) / 2);
        if target.left() < area.left() {
            target.move_left(area.left());
        } else if target.right() > area.right() {
            target.move_right(area.right());
        }
        target.move_top(b.top() + (b.height().min(m.title_bar_height) - size.height) / 2);
        r.draw_texture_mapped(texture, target, 1., &AffineTransform::default());
    }
    fn paint_buttons(&self, r: &mut dyn Renderer, b: Rect, d: &Decoration, t: &Theme) {
        let scale = r.state().raster_scale();
        for button in d.buttons() {
            let geometry = button.geometry().translated(b.x(), b.y());
            if !b.contains(center_pixel(geometry)) {
                continue;
            }
            let artwork = match button.kind() {
                CaptionButtonType::Close => "close",
                CaptionButtonType::Minimize => "minimize",
                CaptionButtonType::Maximize if d.is_restore_button() => "restore",
                CaptionButtonType::Maximize => "maximize",
            };
            let state = window_controls::State {
                artwork,
                dark: t.dark_mode(),
                active: d.is_active(),
                colored: t.colored_window_controls(),
                hovered: button.is_hovered() || t.colored_window_controls() && d.controls_hovered(),
                pressed: button.is_pressed(),
                ..Default::default()
            };
            let key = format!(
                "control:{scale}:{artwork}:{}{}{}{}{}",
                state.dark as u8,
                state.active as u8,
                state.hovered as u8,
                state.pressed as u8,
                state.colored as u8
            );
            if let Some(texture) = t.texture(r, &key, || {
                window_controls::render(&state, scale, Format::Rgba8888Premultiplied)
            }) {
                let m = window_controls::SHADOW_MARGIN as i32;
                r.draw_texture_mapped(
                    &*texture,
                    geometry.adjusted(-m, -m, m, m),
                    1.,
                    &AffineTransform::default(),
                );
            }
        }
    }
}
impl NodeBehavior for DecorationNode {
    fn sparse_repaint_safe(&self) -> bool {
        true
    }
    fn content(&self) -> Content {
        Content::Translucent
    }
    fn paint(&self, _: &NodeView, r: &mut dyn Renderer, b: Rect) {
        let (Some(d), Some(t)) = (self.decoration.upgrade(), self.theme.upgrade()) else {
            return;
        };
        if d.window().is_none() || b.is_empty() || !r.draws_into(b) {
            return;
        }
        self.paint_frame(r, b, &d, &t);
        self.paint_caption(r, b, &d, &t);
        self.paint_buttons(r, b, &d, &t);
    }
    fn release_render_resources(&self, node: &NodeView) {
        self.captions.borrow_mut().clear();
        for c in node.children() {
            c.with(NodeView::release_render_resources);
        }
    }
}
