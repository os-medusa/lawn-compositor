// SPDX-License-Identifier: BSD-3-Clause

//! Output-local plane exclusions in paint order. A sampled input must remain
//! on the primary. A visible foreground write must stay above its input even
//! when it samples nothing. Neither barrier proves opacity for presentation.
use super::{NodeView, Rect, RectF, Size, SurfaceNode};
use crate::render::{
    damage::BackdropFootprint,
    glass::{BackdropItem, GlassParams},
};
use lawn_toolkit::{
    base::geometry::{Point, PointF},
    ui::path::Path,
};

enum EffectBarrier {
    /// Device pixels on this output, not the effect's clipped writes.
    BackdropReads(Rect),
    /// Pixels possibly written by an effect, independently of its body.
    MayWrite(Rect),
    /// The behavior may read other primary pixels; no smaller bound is proved.
    Unknown,
}

/// The traversal owns ordering. A background or content effect additionally
/// needs a body sample, which may be uploaded between planning and painting.
pub(super) struct SurfacePaintOrder {
    pub backdrop: Option<usize>,
    pub subsurface: usize,
    pub content_glass: Option<usize>,
}

pub(super) struct EffectPlan {
    viewport: Rect,
    source: Option<Rect>,
    scale: f64,
    barriers: Vec<(usize, EffectBarrier)>,
}

impl EffectPlan {
    pub(super) fn new(viewport: Rect, pixels: Size, scale: f64) -> Self {
        // Same origin as BackdropSource::source_rect on this untransformed output.
        let origin = PointF::from(viewport.top_left()) * scale;
        // Very distant, greatly scaled global coordinates may not fit an EGL
        // source rect. A truncated origin is not a non-intersection proof.
        let fits = |v: f64, extent: i32| {
            v.round() >= f64::from(i32::MIN) && v.round() + f64::from(extent) <= f64::from(i32::MAX)
        };
        Self {
            viewport,
            source: (fits(origin.x, pixels.width) && fits(origin.y, pixels.height)).then(|| {
                Rect::from_origin_size(
                    Point::new(origin.x.round() as i32, origin.y.round() as i32),
                    pixels,
                )
            }),
            scale,
            barriers: Vec::new(),
        }
    }

    pub(super) fn skips_output(&self, node: &NodeView) -> bool {
        node.skips_output_for_clip(self.viewport)
    }

    pub(super) fn off_output_animation_leaf(&self, node: &NodeView, bounds: Rect) -> bool {
        // is_window_animation is an explicit WindowAnimation role contract:
        // its leaf has no live client backdrop effects; its Launchpad underlay
        // path rejects an off-output absolute_paint_bounds before sampling
        // siblings. A child-bearing replacement still has unknown reads.
        node.is_window_animation()
            && node.children().is_empty()
            && !bounds.is_empty()
            && !bounds.intersects(self.viewport)
    }

    pub(super) fn unknown(&mut self, before: usize) {
        self.barriers.push((before, EffectBarrier::Unknown));
    }

    pub(super) fn blocks(&self, index: usize, display: Rect) -> bool {
        self.barriers.iter().any(|(before, reads)| {
            index < *before
                && match reads {
                    EffectBarrier::Unknown => true,
                    EffectBarrier::BackdropReads(r) | EffectBarrier::MayWrite(r) => {
                        r.intersects(display)
                    }
                }
        })
    }

    pub(super) fn surface(
        &mut self,
        before: usize,
        order: SurfacePaintOrder,
        node: &NodeView,
        surface: &SurfaceNode,
    ) {
        let mut add = |local: Rect,
                       shape: Option<&Path>,
                       items: &[BackdropItem],
                       glass: &GlassParams,
                       samples: bool,
                       write_at: Option<usize>| {
            // Both backdrop shaders multiply premultiplied RGBA by uOpacity.
            // Exact zero is a no-op under source-over blending. This says
            // nothing about sampling dependencies; keep E2's read barriers.
            // Item opacity multiplies the material's opacity, too. Don't
            // treat an unknown item opacity as a proof that the result is 0.
            let write_at = write_at.filter(|_| {
                glass.opacity != 0. || items.iter().any(|item| !item.opacity.is_finite())
            });
            if !samples && write_at.is_none() {
                return;
            }
            let Some(source) = self.source else {
                // The read barrier conservatively covers the entire subtree;
                // a write alone still occurs before above-parent children.
                if samples {
                    self.unknown(before)
                } else if let Some(at) = write_at {
                    self.unknown(at)
                }
                return;
            };
            let absolute = node.absolute_geometry();
            let scale = self.scale;
            let anchor = PointF::from(absolute.top_left());
            let viewport_origin = PointF::from(self.viewport.top_left());
            let p = (anchor - viewport_origin) * scale;
            // Match EglRenderer::draw_backdrop_common's pixel_aligned(anchor).
            let snap = viewport_origin + PointF::new(p.x.round(), p.y.round()) / scale - anchor;
            let geometric_clip = RectF::from(absolute).scaled(scale).to_enclosing_rect();
            let lens = RectF::from(local.translated(absolute.x(), absolute.y()))
                .translated(snap.x, snap.y)
                .scaled(scale);
            let shape = shape
                .filter(|shape| glass.enabled && !shape.is_empty())
                .map(|shape| {
                    let shape = shape
                        .translated(anchor.x, anchor.y)
                        .translated(snap.x, snap.y);
                    RectF::from(shape.bounding_rect()).scaled(scale)
                });
            let Some(area) = BackdropFootprint::new(lens, shape, geometric_clip, source) else {
                return;
            };
            // Capture and GL scissor use BackdropSource::framebuffer_rect
            // (integer origin). The draw quad uses the pass's precise offset.
            // At a fractional origin, an integer global edge can cross a
            // local device pixel which the rounded origin does not include.
            let capture_local = |r: Rect| {
                Rect::from_origin_size(
                    Point::new(
                        r.x().saturating_sub(source.x()),
                        r.y().saturating_sub(source.y()),
                    ),
                    r.size(),
                )
            };
            if let Some(at) = write_at {
                let exact_origin = viewport_origin * scale;
                let physical_output = RectF::from(Rect::from(source.size()));
                let quad_pixels = |bounds: RectF| {
                    bounds
                        .translated(-exact_origin.x, -exact_origin.y)
                        .intersected(physical_output)
                        .to_enclosing_rect()
                };
                // Only the physical scissor and the rasterized quad prove a
                // write bound. Shader masks can touch in a pixel even if
                // their logical intersection is empty. CPU viewport rejection
                // was already handled by traversal; ignore the remaining
                // logical masks here rather than guess at shader precision.
                let target_clip = capture_local(geometric_clip.intersected(source));
                let mut add_write = |pixels: Rect| {
                    if !pixels.is_empty() {
                        self.barriers.push((at, EffectBarrier::MayWrite(pixels)));
                    }
                };
                // Ordinary backdrop and optional aura draw the enclosed
                // capture bounds. Item draws use their individual exact
                // rectangles and rounded framebuffer scissors, not the
                // aggregate capture bounds or the gaps between items.
                if items.is_empty() || (samples && glass.aura_spread > 0.) {
                    add_write(quad_pixels(RectF::from(area.bounds)).intersected(target_clip));
                }
                for item in items {
                    if (glass.opacity * item.opacity).clamp(0., 1.) <= 0.001 || item.rect.is_empty()
                    {
                        continue;
                    }
                    let place = |r: RectF| {
                        r.translated(anchor.x, anchor.y)
                            .translated(snap.x, snap.y)
                            .scaled(scale)
                    };
                    let clip = if item.clip.is_empty() {
                        target_clip
                    } else {
                        target_clip.intersected(capture_local(
                            place(item.clip).to_enclosing_rect().intersected(source),
                        ))
                    };
                    add_write(quad_pixels(place(item.rect)).intersected(clip));
                }
            }
            // The sample is issued before restoring ancestor shader clips;
            // it is not conditioned on write coverage or body occupancy.
            if samples && let Some(reads) = area.reads(scale, glass) {
                self.barriers
                    .push((before, EffectBarrier::BackdropReads(capture_local(reads))));
            }
        };
        if surface.has_background_blur() {
            let b = surface.background_blur();
            add(
                b.rect,
                b.items.is_empty().then_some(&b.shape),
                &b.items,
                &b.glass,
                surface.reads_background_blur(),
                order.backdrop,
            );
        }
        if surface.has_subsurface_blur() {
            let b = surface.subsurface_blur();
            add(
                b.rect,
                Some(&b.shape),
                &[],
                &b.glass,
                surface.reads_subsurface_blur(),
                Some(order.subsurface),
            );
        }
        // Unlike the first two phases, paint_content_glass skips the effect
        // entirely when the backdrop is substituted by an opaque color.
        if surface.reads_content_glass() {
            let b = surface.content_glass();
            add(b.rect, None, &b.items, &b.glass, true, order.content_glass);
        }
    }
}
