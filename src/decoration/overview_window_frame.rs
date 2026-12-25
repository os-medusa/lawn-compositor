// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use super::{
    decoration_theme::Theme,
    raster::Corners,
    shadow::{ShadowGeometry, paint_shadow, paint_stretched_shadow},
    shadow_node::ShadowNode,
};
use crate::{
    render::{renderer::Renderer, rounded_shape::RoundedShape},
    scene::{
        node::{NodeRef, NodeView},
        overview_node::desk_bar::OverviewDeskBarNode,
        overview_node::{OverviewNode, OverviewTextPainter, OverviewWindowFrame},
        window_visual_node::{WindowVisualState, paint_window_outline},
    },
    wm::shadow_types::ShadowElevation,
};
use lawn_toolkit::{
    base::geometry::{PointF, Rect, Size},
    ui::bitmap::{Bitmap, Format},
};
use std::rc::Rc;
pub fn overview_window_frame(theme: &Rc<Theme>) -> OverviewWindowFrame {
    let weak = Rc::downgrade(theme);
    let outline_theme = weak.clone();
    OverviewWindowFrame {
        radius: theme.visual_style().radius as f64,
        shadow: Some(Rc::new(
            move |renderer: &mut dyn Renderer,
                  window: &NodeView,
                  body: RoundedShape,
                  uniform: f64,
                  opacity: f32,
                  moving: bool| {
                let Some(theme) = weak.upgrade() else {
                    return;
                };
                let b = body.bounds;
                let (x, y) = (b.left().ceil() as i32, b.top().ceil() as i32);
                let content = Rect::new(
                    x,
                    y,
                    b.right().floor() as i32 - x,
                    b.bottom().floor() as i32 - y,
                );
                if content.is_empty() {
                    return;
                }
                let mut paint = |elevation, radius, alpha: f32| {
                    if elevation == ShadowElevation::None || alpha <= 0. {
                        return;
                    }
                    let style = theme.metrics().shadow_for(elevation);
                    let scale = renderer.state().raster_scale().ceil() as i32;
                    let mut size = content.size();
                    if moving {
                        let least = ShadowGeometry::new(
                            Size::new(4096, 4096),
                            radius,
                            style,
                            scale,
                            Corners::all(),
                            Default::default(),
                        )
                        .canonical_size();
                        let step = |value: i32, min: i32| {
                            if value >= min || value <= 0 {
                                return value;
                            }
                            let k = ((value as f64 / min as f64).ln() / 0.9f64.ln()).floor();
                            value.max((min as f64 * 0.9f64.powf(k)).ceil() as i32)
                        };
                        size = Size::new(
                            step(size.width, least.width),
                            step(size.height, least.height),
                        );
                    }
                    let g = ShadowGeometry::new(
                        size,
                        radius,
                        style,
                        scale,
                        Corners::all(),
                        Default::default(),
                    );
                    if size == content.size() {
                        paint_shadow(renderer, &g, content.top_left(), alpha, PointF::default());
                    } else {
                        paint_stretched_shadow(renderer, &g, content, alpha);
                    }
                };
                let mut own = ShadowElevation::None;
                let mut own_radius = 0;
                for child in window.children() {
                    child.with(|n| {
                        if n.is_visible() {
                            if let Some(s) = n.behavior::<ShadowNode>() {
                                own = s.elevation();
                                own_radius = s.radius();
                            }
                        }
                    });
                }
                let radius = theme.visual_style().radius;
                if own == ShadowElevation::Active && own_radius == radius {
                    paint(own, own_radius, opacity);
                } else {
                    paint(own, own_radius, opacity * (1. - uniform) as f32);
                    paint(ShadowElevation::Active, radius, opacity * uniform as f32);
                }
            },
        )),
        outline: Some(Rc::new(move |r, body, opacity| {
            if let Some(t) = outline_theme.upgrade() {
                let style = t.visual_style();
                let s = WindowVisualState {
                    shape: body,
                    draw_outline: true,
                    outline_width_px: style.outline_width_px,
                    outline_color: style.active_outline,
                    highlight_color: style.highlight,
                    ..Default::default()
                };
                paint_window_outline(r, body, &s, opacity);
            }
        })),
    }
}
/// The original shell passes this same painter to its overview and desk bar.
pub fn overview_text_painter(theme: &Rc<Theme>) -> OverviewTextPainter {
    let weak = Rc::downgrade(theme);
    Rc::new(move |text, pixels, color, density, max| {
        let Some(theme) = weak.upgrade() else {
            return Bitmap::default();
        };
        let r = theme.text_renderer();
        let image = r.render_text(&r.elide_text(text, pixels, max), pixels, color, density);
        if image.size().is_empty() {
            return Bitmap::default();
        }
        Bitmap::copy_of(
            image.bits(),
            image.size().width,
            image.size().height,
            image.stride() as usize,
            Format::Rgba8888Premultiplied,
        )
    })
}
/// Before the overview's node handles are passed to OverviewController,
/// attach the source theme-dependent functions to the actual scene objects.
pub fn configure_overview(theme: &Rc<Theme>, node: &NodeRef, bar: Option<&NodeRef>) {
    let text = overview_text_painter(theme);
    node.with(|v| {
        if let Some(n) = v.behavior::<OverviewNode>() {
            n.set_text_painter(Some(text.clone()));
            n.set_window_frame(overview_window_frame(theme));
        }
    });
    if let Some(bar) = bar {
        bar.with(|v| {
            if let Some(n) = v.behavior::<OverviewDeskBarNode>() {
                n.set_text_painter(Some(text));
            }
        });
    }
}
