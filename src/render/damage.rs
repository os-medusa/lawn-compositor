// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Original src/render/damage.h: backdrop sampling and output damage geometry.
//! Geometry and canonical regions are supplied by the real Lawn Toolkit.
use super::glass::{BackdropItem, GlassParams, GlassRim};
use super::output_render_context::OutputRenderContext;
use lawn_toolkit::base::{
    geometry::{Rect, RectF, Size},
    region::Region,
};
use std::collections::VecDeque;

pub const K_BACKDROP_BLUR_SUPPORT: i32 = 90;
pub const K_GAUSSIAN_MAX_REACH: i32 = 30;
pub const K_MAX_GLASS_SIGMA: f32 = 4.0;
pub const K_PLAIN_BLUR_QUALITY: f32 = 0.33;
pub const K_RIM_REFLECTION_REACH: i32 = 160;

/// How far the lens bends what it shows, in logical pixels.
pub fn lens_bend(glass: &GlassParams) -> f64 {
    if glass.enabled {
        f64::from(glass.displacement) / 0.45 * f64::from(1.0 + glass.chroma.clamp(0.0, 1.0))
    } else {
        0.0
    }
}

pub fn backdrop_support(glass: &GlassParams) -> f32 {
    if !glass.enabled {
        (3.0 * glass.plain_sigma).min(K_BACKDROP_BLUR_SUPPORT as f32)
    } else if glass.sample_reach > 0.0 {
        glass.sample_reach.min(K_BACKDROP_BLUR_SUPPORT as f32)
    } else {
        K_BACKDROP_BLUR_SUPPORT as f32
    }
}

/// Backdrop geometry in framebuffer pixels. The shader's final write mask is
/// not a clip on its source image. Both GLES and plane admission use the same
/// fractional capture sizing and source-edge clamping.
pub(crate) struct BackdropFootprint {
    pub bounds: Rect,
    visible: Rect,
    exact: RectF,
    output: Rect,
}

impl BackdropFootprint {
    pub fn new(exact_lens: RectF, shape: Option<RectF>, clip: Rect, output: Rect) -> Option<Self> {
        let lens = exact_lens.to_enclosing_rect();
        let bounds = shape.map_or(lens, |s| lens.united(s.to_enclosing_rect()));
        let visible = bounds.intersected(clip).intersected(output);
        if visible.is_empty() {
            return None;
        }
        let exact = if bounds != lens {
            exact_lens.united(shape?)
        } else {
            exact_lens
        };
        Some(Self {
            bounds,
            visible,
            exact,
            output,
        })
    }

    /// Only a sampling effect needs a halo. Its clipped writes never become
    /// an opacity proof or a clip on the source image.
    pub fn reads(&self, scale: f64, glass: &GlassParams) -> Option<Rect> {
        let Self {
            visible,
            exact,
            output,
            ..
        } = *self;
        let halo = (f64::from(backdrop_support(glass)) * scale).ceil() as i32;
        // Wider arithmetic keeps the final intersection inside the output even
        // for a lens much larger than the viewport.
        let axis = |pos: i32, visible: i32, exact: f64, lo: i32, hi: i32| {
            let captured = if scale.fract() != 0. {
                i64::from(visible).max(i64::from(exact.ceil() as i32) + 1)
            } else {
                i64::from(visible)
            };
            let width = captured + 2 * i64::from(halo);
            let lo = i64::from(lo);
            let hi = i64::from(hi);
            let start = (i64::from(pos) - i64::from(halo)).clamp(lo, lo.max(hi - width));
            (start as i32, (start + width).min(hi) as i32)
        };
        let (x, r) = axis(
            visible.x(),
            visible.width(),
            exact.width(),
            output.left(),
            output.right(),
        );
        let (y, b) = axis(
            visible.y(),
            visible.height(),
            exact.height(),
            output.top(),
            output.bottom(),
        );
        let reads = Rect::from_edges(x, y, r, b);
        (!reads.is_empty()).then_some(reads)
    }
}

/// Samples per output pixel until the glass sigma passes Skia's kMaxLinearSigma.
/// The original caller supplies a valid positive output scale.
pub fn backdrop_quality(glass: &GlassParams, scale: f64) -> f32 {
    if !glass.enabled {
        return K_PLAIN_BLUR_QUALITY / scale as f32;
    }
    let sigma = (f64::from(glass.blur_sigma.max(0.05)) * scale) as f32;
    let mut quality = 1.0;
    while sigma * quality > K_MAX_GLASS_SIGMA {
        quality /= 2.0;
    }
    quality
}

pub fn backdrop_kernel_reach(glass: &GlassParams, scale: f64) -> i32 {
    let sigma = if glass.enabled {
        glass.blur_sigma.max(0.05)
    } else {
        glass.plain_sigma.max(0.05)
    } * scale as f32;
    let scaled_sigma = sigma * backdrop_quality(glass, scale);
    ((3.5 * scaled_sigma).ceil() as i32).clamp(0, K_GAUSSIAN_MAX_REACH)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BackdropReach {
    pub shown: i32,
    pub read: i32,
}

pub fn backdrop_reach(glass: &GlassParams, scale: f64) -> BackdropReach {
    let texel = 1.0 / (f64::from(backdrop_quality(glass, scale)) * scale);
    let reach = K_GAUSSIAN_MAX_REACH.min(backdrop_kernel_reach(glass, scale) + 1);
    let bend = lens_bend(glass);
    let reflects = glass.enabled && glass.rim > 0.0 && glass.rim_style == GlassRim::Reflection;
    let across = if reflects {
        f64::from(K_RIM_REFLECTION_REACH)
    } else {
        0.0
    };
    BackdropReach {
        shown: (f64::from(reach + 5) * texel + bend.max(across)).ceil() as i32,
        read: (f64::from(2 * reach + 4) * texel).ceil() as i32,
    }
}

pub fn backdrop_reach_with_items(
    glass: &GlassParams,
    items: &[BackdropItem],
    scale: f64,
) -> BackdropReach {
    let mut reach = backdrop_reach(glass, scale);
    if !glass.enabled {
        return reach;
    }
    for item in items {
        if let Some(material) = item.material_override() {
            let own = GlassParams {
                // Items shade the shared blurred capture with their own lens
                // and rim. Their individual sigma never changes that capture.
                blur_sigma: glass.blur_sigma,
                ..*material
            };
            reach.shown = reach.shown.max(backdrop_reach(&own, scale).shown);
        }
    }
    if glass.aura_spread > 0.0 && glass.aura_sigma > 0.0 {
        reach.shown = reach
            .shown
            .max(((3.0 * glass.aura_sigma).ceil() as i32).saturating_add(1));
    }
    reach
}

fn content_rect(context: &OutputRenderContext, target: Rect) -> Rect {
    if context.native_content_rect.is_empty() {
        target
    } else {
        context.native_content_rect
    }
}

/// Exact output pixel region; do not collapse separated logical damage.
pub fn physical_damage_region(
    damage: &Region,
    context: &OutputRenderContext,
    target_size: Size,
) -> Region {
    let target = Rect::from(target_size);
    let content = content_rect(context, target);
    if context.transform > 3 || !context.scale.is_finite() || context.scale <= 0.0 {
        return Region::from(target);
    }
    // Origin/size are rounded separately when a native-density texture is drawn.
    let overhang = if context.scale == context.scale.floor() {
        0.0
    } else {
        1.0
    };
    let mut result = Region::default();
    let clipped = damage.intersected(&Region::from(context.logical_viewport));
    for rect in clipped.rects() {
        let local = RectF::from(*rect).translated(
            -f64::from(context.logical_viewport.x()),
            -f64::from(context.logical_viewport.y()),
        );
        let mut local = RectF::new(
            local.x() * context.scale,
            local.y() * context.scale,
            local.width() * context.scale + overhang,
            local.height() * context.scale + overhang,
        );
        let (w, h) = (f64::from(content.width()), f64::from(content.height()));
        local = match context.transform {
            1 => RectF::new(
                local.y(),
                h - local.x() - local.width(),
                local.height(),
                local.width(),
            ),
            2 => RectF::new(
                w - local.x() - local.width(),
                h - local.y() - local.height(),
                local.width(),
                local.height(),
            ),
            3 => RectF::new(
                w - local.y() - local.height(),
                local.x(),
                local.height(),
                local.width(),
            ),
            _ => local,
        };
        let enclosed = local
            .translated(f64::from(content.x()), f64::from(content.y()))
            .to_enclosing_rect()
            .intersected(content);
        result = result.united(&Region::from(enclosed));
    }
    result.intersected(&Region::from(target))
}

/// Compatibility boundary for renderers exposing a single physical scissor.
pub fn physical_damage(damage: &Region, context: &OutputRenderContext, target_size: Size) -> Rect {
    physical_damage_region(damage, context, target_size).bounding_rect()
}

/// Inverse coverage; flipped outputs use a full repaint.
pub fn logical_repaint(
    repaint: Rect,
    context: &OutputRenderContext,
    target_size: Size,
) -> Option<Rect> {
    if context.transform > 3 || !context.scale.is_finite() || context.scale <= 0.0 {
        return None;
    }
    let content = content_rect(context, Rect::from(target_size));
    let local = RectF::from(repaint).translated(-f64::from(content.x()), -f64::from(content.y()));
    let (w, h) = (f64::from(content.width()), f64::from(content.height()));
    let local = match context.transform {
        1 => RectF::new(
            h - local.y() - local.height(),
            local.x(),
            local.height(),
            local.width(),
        ),
        2 => RectF::new(
            w - local.x() - local.width(),
            h - local.y() - local.height(),
            local.width(),
            local.height(),
        ),
        3 => RectF::new(
            local.y(),
            w - local.x() - local.width(),
            local.height(),
            local.width(),
        ),
        _ => local,
    };
    let local = RectF::new(
        local.x() / context.scale,
        local.y() / context.scale,
        local.width() / context.scale,
        local.height() / context.scale,
    );
    Some(
        local
            .to_enclosing_rect()
            .adjusted(-1, -1, 1, 1)
            .translated(context.logical_viewport.x(), context.logical_viewport.y()),
    )
}

/// A blur reads all of its sampled pixels; repeatedly grow the repaint.
pub fn cover_samples(mut repaint: Rect, samples: &[Rect]) -> Rect {
    let mut grown = true;
    while grown && !repaint.is_empty() {
        grown = false;
        for sampled in samples.iter().copied() {
            if repaint.intersects(sampled) && !repaint.contains_rect(sampled) {
                repaint = repaint.united(sampled);
                grown = true;
            }
        }
    }
    repaint
}

/// True region closure for a renderer that can clip to multiple rectangles.
/// Nearby dependencies extend the repaint without spanning unrelated gaps.
pub fn cover_samples_region(mut repaint: Region, samples: &[Rect]) -> Region {
    let mut grown = true;
    while grown && !repaint.is_empty() {
        grown = false;
        for sample in samples {
            let region = Region::from(*sample);
            if repaint.intersects_rect(*sample) && !region.subtracted(&repaint).is_empty() {
                repaint += region;
                grown = true;
            }
        }
    }
    repaint
}

pub fn cover_samples_physical_region(
    repaint: Region,
    samples: &[Rect],
    context: &OutputRenderContext,
    target_size: Size,
) -> Region {
    let physical: Vec<_> = samples
        .iter()
        .flat_map(|rect| {
            physical_damage_region(&Region::from(*rect), context, target_size)
                .rects()
                .to_vec()
        })
        .collect();
    cover_samples_region(repaint, &physical)
}

pub fn cover_samples_physical(
    repaint: Rect,
    samples: &[Rect],
    context: &OutputRenderContext,
    target_size: Size,
) -> Rect {
    let physical: Vec<_> = samples
        .iter()
        .map(|rect| physical_damage(&Region::from(*rect), context, target_size))
        .collect();
    cover_samples(repaint, &physical)
}

#[derive(Debug, Default)]
pub struct BufferDamageHistory {
    history: VecDeque<Region>,
}

impl BufferDamageHistory {
    pub fn repair_region(&self, damage: &Region, age: i32, full: Rect) -> Region {
        let full = Region::from(full);
        if age <= 0 || (age - 1) as usize > self.history.len() {
            return full;
        }
        let mut result = damage.clone();
        for past in self.history.iter().take((age - 1) as usize) {
            result += past.clone();
        }
        result.intersected(&full)
    }

    pub fn repair(&self, damage: Rect, age: i32, full: Rect) -> Rect {
        self.repair_region(&Region::from(damage), age, full)
            .bounding_rect()
    }

    pub fn presented_region(&mut self, damage: Region) {
        self.history.push_front(damage);
        if self.history.len() > 16 {
            self.history.pop_back();
        }
    }

    pub fn presented(&mut self, damage: Rect) {
        self.presented_region(Region::from(damage));
    }

    pub fn reset(&mut self) {
        self.history.clear();
    }
}
