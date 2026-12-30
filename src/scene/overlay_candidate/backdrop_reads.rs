// SPDX-License-Identifier: BSD-3-Clause

//! Read dependencies in paint order. A plane above an effect cannot be one of
//! its inputs. Neither a read footprint nor a clipped write proves opacity.
use super::{NodeView, Rect, RectF, Size, SurfaceNode};
use crate::render::{damage::BackdropFootprint, glass::GlassParams};
use lawn_toolkit::{
    base::geometry::{Point, PointF},
    ui::path::Path,
};

enum BackdropReads {
    /// Device pixels on this output, not the effect's clipped writes.
    Bounded(Rect),
    /// The behavior may read other primary pixels; no smaller bound is proved.
    Unknown,
}

pub(super) struct ReadPlan {
    viewport: Rect,
    source: Option<Rect>,
    scale: f64,
    barriers: Vec<(usize, BackdropReads)>,
}

impl ReadPlan {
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
        self.barriers.push((before, BackdropReads::Unknown));
    }

    pub(super) fn blocks(&self, index: usize, display: Rect) -> bool {
        self.barriers.iter().any(|(before, reads)| {
            index < *before
                && match reads {
                    BackdropReads::Unknown => true,
                    BackdropReads::Bounded(reads) => reads.intersects(display),
                }
        })
    }

    pub(super) fn surface(&mut self, before: usize, node: &NodeView, surface: &SurfaceNode) {
        let mut add = |local: Rect, shape: Option<&Path>, glass: &GlassParams| {
            let Some(source) = self.source else {
                self.unknown(before);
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
            let Some(area) =
                BackdropFootprint::new(lens, shape, geometric_clip, source, scale, glass)
            else {
                return;
            };
            // The renderer captures before restoring ancestor shader clips.
            // Even wholly masked writes can issue this read; touching masks
            // can also have partial-pixel coverage. Do not use a rectangle
            // intersection or assume shader precision to delete the read.
            self.barriers.push((
                before,
                BackdropReads::Bounded(Rect::from_origin_size(
                    Point::new(
                        area.reads.x().saturating_sub(source.x()),
                        area.reads.y().saturating_sub(source.y()),
                    ),
                    area.reads.size(),
                )),
            ));
        };
        if surface.reads_background_blur() {
            let b = surface.background_blur();
            add(b.rect, b.items.is_empty().then_some(&b.shape), &b.glass);
        }
        if surface.reads_subsurface_blur() {
            let b = surface.subsurface_blur();
            add(b.rect, Some(&b.shape), &b.glass);
        }
        if surface.reads_content_glass() {
            let b = surface.content_glass();
            add(b.rect, None, &b.glass);
        }
    }
}
