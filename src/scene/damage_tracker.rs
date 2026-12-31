// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Original scene/damage_tracker.h; coverage history follows Chromium
//! cc/trees/damage_tracker at revision 7acd40ddefff.
use super::{
    node::{DamageId, Node, NodeView},
    node_behavior::ColorNode,
    surface_node::{SurfaceNode, SurfaceTexture},
    window_visual_node::WindowVisualNode,
};
use crate::render::{
    damage::{
        BackdropReach, K_BACKDROP_BLUR_SUPPORT, SurfaceBackdropFootprint, backdrop_reach,
        backdrop_reach_with_items, backdrop_support,
    },
    glass::GlassParams,
    renderer::{KeptBackdrop, Renderer, opaque_backdrop},
};
use lawn_toolkit::base::{
    geometry::{Point, Rect, RectF},
    region::Region,
    transform::AffineTransform,
};
use lawn_toolkit::ui::path::Path;
use std::{
    cell::{OnceCell, RefCell},
    collections::BTreeMap,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_SCOPE: AtomicU64 = AtomicU64::new(0);
pub type BackdropChanged<'a> = dyn Fn(u64, Rect) -> Rect + 'a;

#[derive(Clone, Copy)]
struct Entry {
    bounds: Rect,
    revision: u64,
    content_revision: u64,
    content_glass_revision: u64,
    live_dim_snapshot: bool,
}
struct Blur {
    sampled: Rect,
    owner: u64,
    stale: bool,
    reach: BackdropReach,
    changed: Rect,
    read: Rect,
    outside: Rect,
}
#[derive(Default)]
struct Frame {
    damage: Region,
    history: BTreeMap<DamageId, Entry>,
    blurs: Vec<Blur>,
    body_coverage: Vec<BodyCoverage>,
}
/// Current-frame rectangular paint proof; independent of accumulated display
/// debt and never cached before buffer upload.
pub(super) struct BodyCoverage {
    pub id: u64,
    pub bounds: Rect,
    pub uncovered: Region,
}
/// A physical layout has a stable identity independent of whether this
/// particular renderer can prove its root source geometry.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum BackdropProjection {
    Proven(Rect),
    Unproved(Rect),
}
impl BackdropProjection {
    fn layout(self) -> Rect {
        match self {
            Self::Proven(rect) | Self::Unproved(rect) => rect,
        }
    }
    fn read_source(self) -> Option<Rect> {
        match self {
            Self::Proven(rect) => Some(rect),
            Self::Unproved(_) => None,
        }
    }
}

/// Only the normal scene-output traversal has the same viewport as the CPU
/// clip in Node::render. Capture/snapshot callers supply geometry, not that
/// proof, even when their Rect happens to equal a live output's viewport.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum DamageViewport {
    Geometry(Rect),
    SceneOutput(Rect, Option<BackdropProjection>),
}
impl DamageViewport {
    pub(super) fn rect(self) -> Rect {
        match self {
            Self::Geometry(r) | Self::SceneOutput(r, _) => r,
        }
    }
    fn backdrop_projection(self) -> Option<BackdropProjection> {
        match self {
            Self::SceneOutput(_, projection) => projection,
            Self::Geometry(_) => None,
        }
    }
    pub(super) fn verify_backdrop(self, actual: Option<Rect>) -> Self {
        match self {
            Self::SceneOutput(viewport, Some(BackdropProjection::Proven(source)))
                if actual != Some(source) =>
            {
                Self::SceneOutput(viewport, Some(BackdropProjection::Unproved(source)))
            }
            _ => self,
        }
    }
    fn remember_backdrop_proof(self, previous: Option<BackdropProjection>) -> Self {
        // A renderer that could not certify this layout's source must not
        // inherit a tighter scheduling footprint merely from context geometry.
        match self {
            Self::SceneOutput(viewport, Some(BackdropProjection::Proven(source)))
                if previous == Some(BackdropProjection::Unproved(source)) =>
            {
                Self::SceneOutput(viewport, previous)
            }
            _ => self,
        }
    }
}

struct Cached {
    mutations: u64,
    root: DamageId,
    viewport: DamageViewport,
    scale: f64,
    transform: u32,
    opaque_backdrop: bool,
    frame: Frame,
}
impl Cached {
    fn matches(
        &self,
        root: &NodeView,
        viewport: DamageViewport,
        scale: f64,
        transform: u32,
    ) -> bool {
        self.mutations == Node::control_mutation_epoch()
            && self.root == root.damage_id()
            && self.viewport == viewport
            && self.scale == scale
            && self.transform == transform
            && self.opaque_backdrop == opaque_backdrop().is_some()
    }
}
enum Step {
    Damage {
        region: Region,
        // Only ordinary incremental body damage can be removed. Structural
        // old/new damage and removed nodes have independent repair obligations.
        ordinary: Option<Rect>,
        stable_opaque: Option<Rect>,
        body: Option<(u64, Rect)>,
    },
    Blur {
        blurred: Rect,
        index: usize,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum FrameOutcome {
    #[default]
    Staged,
    Accepted,
    Discarded,
}

#[derive(Default)]
struct DamageDebt {
    damage: Region,
    outcome: FrameOutcome,
    local_paint: bool,
}

/// Output-local display debt is independent of the scene observation history
/// and EGL's buffer-age history. Every newer staged image covers all older
/// unpaid changes, even when a scene mutation subsequently reverts itself.
#[derive(Default)]
struct DisplayDamageLedger {
    frames: BTreeMap<u64, DamageDebt>,
    presented: u64,
}

impl DisplayDamageLedger {
    fn can_stage(&self, token: u64) -> bool {
        token != 0
            && token > self.presented
            && self
                .frames
                .last_key_value()
                .is_none_or(|(&latest, _)| token >= latest)
            && self
                .frames
                .get(&token)
                .is_none_or(|entry| entry.outcome == FrameOutcome::Staged)
    }

    fn stage(&mut self, token: u64, damage: Region, local_paint: bool) -> bool {
        if !self.can_stage(token) {
            return false;
        }
        let entry = self.frames.entry(token).or_insert_with(|| DamageDebt {
            local_paint,
            ..Default::default()
        });
        if entry.outcome != FrameOutcome::Staged {
            return false;
        }
        entry.damage += damage;
        entry.local_paint &= local_paint;
        true
    }

    fn accept(&mut self, token: u64) -> bool {
        let Some(entry) = self.frames.get_mut(&token) else {
            return false;
        };
        if entry.outcome == FrameOutcome::Discarded {
            return false;
        }
        entry.outcome = FrameOutcome::Accepted;
        true
    }

    fn present(&mut self, token: u64) -> bool {
        if !self
            .frames
            .get(&token)
            .is_some_and(|entry| entry.outcome == FrameOutcome::Accepted)
        {
            return false;
        }
        self.frames.retain(|&serial, _| serial > token);
        self.presented = token;
        true
    }

    fn discard(&mut self, token: u64) -> bool {
        let Some(entry) = self.frames.get_mut(&token) else {
            return false;
        };
        entry.outcome = FrameOutcome::Discarded;
        // Compact terminally discarded frames towards the most recent debt
        // identity. Moving older debt forward can over-repaint if an older
        // accepted frame later presents, but never pays newer damage early.
        let newest = self
            .frames
            .iter()
            .rev()
            .find(|(_, entry)| entry.outcome == FrameOutcome::Discarded)
            .map(|(&serial, _)| serial)
            .expect("marked discarded");
        let old: Vec<_> = self
            .frames
            .iter()
            .filter(|(serial, entry)| {
                **serial != newest && entry.outcome == FrameOutcome::Discarded
            })
            .map(|(&serial, _)| serial)
            .collect();
        let mut debt = Region::default();
        let mut local_paint = true;
        for serial in old {
            if let Some(entry) = self.frames.remove(&serial) {
                debt += entry.damage;
                local_paint &= entry.local_paint;
            }
        }
        let newest = self.frames.get_mut(&newest).expect("newest retained");
        newest.damage += debt;
        newest.local_paint &= local_paint;
        true
    }

    fn debt_through(&self, token: u64) -> Region {
        let mut debt = Region::default();
        for (_, entry) in self.frames.range(..=token) {
            debt += entry.damage.clone();
        }
        debt
    }

    fn has_uncovered_debt(&self, viewport: Rect) -> bool {
        let latest_accepted = self
            .frames
            .iter()
            .rev()
            .find(|(_, entry)| entry.outcome == FrameOutcome::Accepted)
            .map_or(self.presented, |(&serial, _)| serial);
        // Accepted queued/committed frames suppress redundant redraws, but
        // do not retire debt until their actual page flip has been observed.
        self.frames
            .range((
                std::ops::Bound::Excluded(latest_accepted),
                std::ops::Bound::Unbounded,
            ))
            .any(|(_, entry)| entry.damage.intersects_rect(viewport))
    }
}

/// History is stored relative to this output's logical origin, independently
/// of other outputs and of look-ahead has_damage checks.
pub struct DamageTracker {
    scope: u64,
    root_is_viewport: bool,
    child_begin: usize,
    child_end: usize,
    history: BTreeMap<DamageId, Entry>,
    viewport: Rect,
    backdrop_projection: Option<BackdropProjection>,
    scale: f64,
    transform: u32,
    blurs: Vec<Blur>,
    cached: RefCell<Option<Cached>>,
    display_damage: DisplayDamageLedger,
}
impl Default for DamageTracker {
    fn default() -> Self {
        Self::new(false)
    }
}
impl DamageTracker {
    pub fn new(root_is_viewport: bool) -> Self {
        Self {
            scope: NEXT_SCOPE.fetch_add(1, Ordering::Relaxed).wrapping_add(1),
            root_is_viewport,
            child_begin: 0,
            child_end: usize::MAX,
            history: BTreeMap::new(),
            viewport: Rect::default(),
            backdrop_projection: None,
            scale: 1.0,
            transform: 0,
            blurs: Vec::new(),
            cached: RefCell::new(None),
            display_damage: DisplayDamageLedger::default(),
        }
    }
    /// Source scopes are the stable address of a tracker in an output map;
    /// a monotonic identity avoids stale pointer reuse if the Rust map moves.
    pub fn scope(&self) -> u64 {
        self.scope
    }
    /// Texture history is stored relative to the tracked root viewport.
    /// A caller which has independently established a same-size whole-device
    /// pixel translation can retain the local history. Ordinary output
    /// viewport changes still invalidate all damage.
    pub(super) fn rebase_root_viewport(&mut self, viewport: Rect) {
        if self.root_is_viewport
            && self.viewport.size() == viewport.size()
            && self.viewport != viewport
        {
            self.viewport = viewport;
            self.cached.get_mut().take();
        }
    }
    pub fn set_child_range(&mut self, begin: usize, end: usize) {
        self.child_begin = begin;
        self.child_end = end;
        self.cached.get_mut().take();
    }
    pub fn update(
        &mut self,
        root: &NodeView,
        viewport: Rect,
        scale: f64,
        transform: u32,
        backdrop_changed: Option<&BackdropChanged<'_>>,
    ) -> Region {
        self.update_for_draw(
            root,
            DamageViewport::Geometry(viewport),
            scale,
            transform,
            backdrop_changed,
            None,
        )
        .0
    }
    pub(super) fn update_for_draw(
        &mut self,
        root: &NodeView,
        viewport: DamageViewport,
        scale: f64,
        transform: u32,
        backdrop_changed: Option<&BackdropChanged<'_>>,
        regional_draw: Option<&dyn Renderer>,
    ) -> (Region, Vec<BodyCoverage>) {
        let cached = self.cached.get_mut().take();
        let frame = match cached {
            Some(cached)
                // The scheduling look-ahead predates buffer upload; opacity
                // proof must use the actually ready sampled texture instead.
                if regional_draw.is_none()
                    && backdrop_changed.is_none()
                    && cached.matches(root, viewport, scale, transform) =>
            {
                cached.frame
            }
            _ => self.collect(root, viewport, scale, transform, backdrop_changed, regional_draw),
        };
        self.history = frame.history;
        self.viewport = viewport.rect();
        self.backdrop_projection = viewport.backdrop_projection();
        self.scale = scale;
        self.transform = transform;
        self.blurs = frame.blurs;
        (frame.damage, frame.body_coverage)
    }
    /// Stage a composited frame or direct-scanout image. The returned region
    /// is what the image must cover, not what was observed only in this draw.
    pub(super) fn stage_output(
        &mut self,
        token: u64,
        root: &NodeView,
        viewport: DamageViewport,
        scale: f64,
        transform: u32,
    ) -> Region {
        self.stage_output_for_draw(token, root, viewport, scale, transform, None, false)
            .0
    }
    pub(super) fn stage_output_for_draw(
        &mut self,
        token: u64,
        root: &NodeView,
        viewport: DamageViewport,
        scale: f64,
        transform: u32,
        regional_draw: Option<&dyn Renderer>,
        local_paint: bool,
    ) -> (Region, Vec<BodyCoverage>) {
        if !self.display_damage.can_stage(token) {
            // Stale or already accepted token; never damage a new frame's
            // credit. Conservative full redraw if a caller violates ordering.
            return (Region::from(viewport.rect()), Vec::new());
        }
        let old_debt = self.display_damage.debt_through(token);
        let (changed, body_coverage) =
            self.update_for_draw(root, viewport, scale, transform, None, regional_draw);
        let staged =
            self.display_damage
                .stage(token, changed, local_paint && self.blurs.is_empty());
        debug_assert!(staged);
        // A failed attempt may not have actually updated retained blur
        // textures. Re-read every sampled area touched by unpaid older debt.
        for blur in &mut self.blurs {
            if old_debt.intersects_rect(blur.sampled) {
                blur.stale = true;
            }
        }
        (
            self.display_damage
                .debt_through(token)
                .intersected(&Region::from(viewport.rect())),
            body_coverage,
        )
    }

    pub(super) fn staged_display_damage(&self, token: u64) -> Option<(u64, Region)> {
        // Until physical backdrop read-set qualification is complete, don't
        // add partial scanout hints for an output with cross-pixel effects.
        if self
            .display_damage
            .frames
            .range(..=token)
            .any(|(_, entry)| !entry.local_paint)
        {
            return None;
        }
        self.display_damage
            .frames
            .get(&token)
            .filter(|entry| entry.outcome == FrameOutcome::Staged)?;
        Some((
            self.display_damage.presented,
            self.display_damage
                .debt_through(token)
                .intersected(&Region::from(self.viewport)),
        ))
    }

    pub(crate) fn accept_output(&mut self, token: u64) -> bool {
        self.display_damage.accept(token)
    }

    pub(crate) fn present_output(&mut self, token: u64) -> bool {
        self.display_damage.present(token)
    }

    pub(crate) fn discard_output(&mut self, token: u64) -> bool {
        self.display_damage.discard(token)
    }

    pub(super) fn output_has_damage(
        &self,
        root: &NodeView,
        viewport: DamageViewport,
        scale: f64,
        transform: u32,
    ) -> bool {
        self.display_damage.has_uncovered_debt(viewport.rect())
            || self.has_damage_in(root, viewport, scale, transform)
    }

    pub fn has_damage(&self, root: &NodeView, viewport: Rect, scale: f64, transform: u32) -> bool {
        self.has_damage_in(root, DamageViewport::Geometry(viewport), scale, transform)
    }

    fn has_damage_in(
        &self,
        root: &NodeView,
        viewport: DamageViewport,
        scale: f64,
        transform: u32,
    ) -> bool {
        let viewport = viewport.remember_backdrop_proof(self.backdrop_projection);
        let frame = self.collect(root, viewport, scale, transform, None, None);
        let damaged = !frame.damage.is_empty();
        *self.cached.borrow_mut() = Some(Cached {
            mutations: Node::control_mutation_epoch(),
            root: root.damage_id(),
            viewport,
            scale,
            transform,
            opaque_backdrop: opaque_backdrop().is_some(),
            frame,
        });
        damaged
    }
    pub fn samples(&self, kept: Option<&dyn Fn(u64) -> bool>) -> Vec<Rect> {
        let mut result = Vec::new();
        for blur in &self.blurs {
            if blur.stale || !kept.is_some_and(|kept| kept(blur.owner)) {
                result.push(blur.sampled);
            } else if !blur.read.is_empty() {
                result.push(blur.read);
            }
        }
        result
    }
    pub fn kept_backdrops(&self, kept: &dyn Fn(u64) -> bool) -> Vec<KeptBackdrop> {
        self.blurs
            .iter()
            .filter(|blur| kept(blur.owner))
            .map(|blur| KeptBackdrop {
                owner: blur.owner,
                changed: if blur.stale {
                    Rect::default()
                } else {
                    blur.changed
                },
                stale: blur.stale,
            })
            .collect()
    }
    fn collect(
        &self,
        root: &NodeView,
        viewport: DamageViewport,
        scale: f64,
        transform: u32,
        backdrop_changed: Option<&BackdropChanged<'_>>,
        regional_draw: Option<&dyn Renderer>,
    ) -> Frame {
        // A renderer-independent proof exists only where Node::render would
        // not enter a subtree at all. A partial shader clip is NOT a tighter
        // damage bound. Keep the original path when another pass might sample
        // the subtree (backdrop, snapshot, fractional/rotated output, etc.).
        let scene_output = matches!(viewport, DamageViewport::SceneOutput(..));
        let projection = viewport.backdrop_projection();
        let viewport = viewport.rect();
        let ordinary = OnceCell::new();
        let can_skip = || {
            *ordinary.get_or_init(|| {
                scene_output
                    && !self.root_is_viewport
                    && scale == 1.0
                    && transform == 0
                    && !viewport.is_empty()
                    && root.ordinary_rect_damage_tree()
            })
        };
        let mut collector = Collector {
            can_skip: &can_skip,
            tracker: self,
            root: root.damage_id(),
            track_snapshot_dim: !scene_output,
            viewport,
            scene_output,
            projection,
            origin: viewport.top_left(),
            scale,
            transform,
            backdrop_changed,
            frame: Frame::default(),
            steps: Vec::new(),
            filtered: false,
            regional_draw: if self.root_is_viewport {
                None
            } else {
                regional_draw
            },
        };
        collector.visit(root, false, false, false);
        collector.finish()
    }
}

fn local(rect: Rect, origin: Point) -> Rect {
    rect.translated(origin.x.saturating_neg(), origin.y.saturating_neg())
}
fn absolute(rect: Rect, origin: Point) -> Rect {
    rect.translated(origin.x, origin.y)
}
fn grown(rect: Rect, by: i32) -> Rect {
    rect.adjusted(by.saturating_neg(), by.saturating_neg(), by, by)
}

struct Collector<'a> {
    can_skip: &'a dyn Fn() -> bool,
    tracker: &'a DamageTracker,
    root: DamageId,
    track_snapshot_dim: bool,
    viewport: Rect,
    scene_output: bool,
    projection: Option<BackdropProjection>,
    origin: Point,
    scale: f64,
    transform: u32,
    backdrop_changed: Option<&'a BackdropChanged<'a>>,
    frame: Frame,
    steps: Vec<Step>,
    filtered: bool,
    regional_draw: Option<&'a dyn Renderer>,
}

impl Collector<'_> {
    /// A native output's logical damage samples the same source rectangle
    /// as GLES and its plane exclusions. Captures without this projection
    /// still need the existing external-parent damage callback's envelope.
    fn sampled_read(
        &mut self,
        node: &NodeView,
        lens: Rect,
        shape: Option<&Path>,
        glass: &GlassParams,
        fallback: Rect,
        redrawn: bool,
    ) -> Rect {
        if !self.scene_output || self.tracker.root_is_viewport || redrawn {
            return fallback;
        }
        if let Some(source) = self.projection.and_then(BackdropProjection::read_source) {
            if let Some(reads) = SurfaceBackdropFootprint::new(
                lens,
                shape.filter(|_| glass.enabled),
                node.absolute_geometry(),
                self.viewport,
                source,
                self.scale,
            )
            .and_then(|geometry| geometry.logical_reads(self.viewport, source, self.scale, glass))
            {
                return reads;
            }
        } else {
            // Without a proved native source, don't certify a regional read.
            // The complete redraw still depends on actual scene damage.
            if node.absolute_geometry().intersects(self.viewport) {
                self.filtered = true;
                return self.viewport.united(fallback);
            }
        }
        fallback
    }

    fn push_blur(
        &mut self,
        blurred: Rect,
        sampled: Rect,
        owner: u64,
        stale: bool,
        reach: BackdropReach,
    ) {
        let outside = self.backdrop_changed.map_or(Rect::default(), |changed| {
            changed(owner, sampled).intersected(sampled)
        });
        self.steps.push(Step::Blur {
            blurred: grown(blurred, 1),
            index: self.frame.blurs.len(),
        });
        self.frame.blurs.push(Blur {
            sampled,
            owner,
            stale: stale || outside == sampled,
            reach,
            changed: Rect::default(),
            read: Rect::default(),
            outside,
        });
    }

    fn visit(&mut self, node: &NodeView, ancestor_changed: bool, redrawn: bool, hidden: bool) {
        if !node.is_visible() && !node.paints_when_hidden() {
            return;
        }
        if node.damage_id() != self.root
            && node.skips_output_for_clip(self.viewport)
            && (self.can_skip)()
        {
            // The whole subtree inherits this CPU rejection. Its old entries
            // remain in tracker.history until finish() damages them as removed.
            // Do not remove display debt, backdrop reads or buffer-age repair.
            return;
        }
        let children = node.children();
        if self.tracker.root_is_viewport && node.damage_id() == self.root {
            for child in children
                .iter()
                .take(self.tracker.child_end)
                .skip(self.tracker.child_begin)
            {
                child.with(|node| self.visit(node, false, false, false));
            }
            return;
        }
        let bounds = node.absolute_paint_bounds();
        let surface = node.behavior::<SurfaceNode>();
        let current = Entry {
            bounds: local(bounds, self.origin),
            revision: node.revision(),
            content_revision: node.content_revision(),
            content_glass_revision: surface
                .as_ref()
                .map_or(0, |surface| surface.content_glass_revision()),
            live_dim_snapshot: self.track_snapshot_dim
                && node
                    .behavior::<WindowVisualNode>()
                    .is_some_and(|visual| visual.dim_is_animating()),
        };
        let previous = self.tracker.history.get(&node.damage_id()).copied();
        // A retained intermediate has no authoritative output sample. Until
        // a normal draw settles the dim, never reuse it after a read-only
        // capture at a different clock slot. Also repair any intermediate
        // whose last draw preceded that terminal slot.
        let changed = ancestor_changed
            || current.live_dim_snapshot
            || previous.is_none_or(|old| {
                old.bounds != current.bounds
                    || old.revision != current.revision
                    || (self.track_snapshot_dim
                        && old.live_dim_snapshot != current.live_dim_snapshot)
            });
        let mut damage = Region::default();
        if changed {
            damage += Region::from(current.bounds);
            if let Some(old) = previous {
                damage += Region::from(old.bounds);
            }
        } else {
            let offset = node.absolute_position() - self.origin;
            damage += expanded_content_damage(
                node,
                &node.damage_since(previous.expect("unchanged previous").content_revision),
            )
            .translated(offset.x, offset.y);
        }
        self.frame.history.insert(node.damage_id(), current);
        self.filtered |=
            !hidden && node.requires_full_repaint() && bounds.intersects(self.viewport);
        let redraws_children = redrawn
            || (node.damage_id() != self.root && node.redraws_subtree(self.viewport, self.scale));
        if redraws_children {
            self.regional_draw = None;
        }
        let split = node.children_below_parent().min(children.len());
        let first = children
            .iter()
            .rposition(|child| {
                child
                    .with(|n| n.is_visible() && n.occludes_viewport(self.viewport))
                    .unwrap_or(false)
            })
            .unwrap_or(0);
        for (i, child) in children.iter().enumerate().take(split) {
            child.with(|n| self.visit(n, changed, redraws_children, hidden || i < first));
        }

        if !hidden {
            if let Some(surface) = &surface {
                if surface.reads_subsurface_blur() {
                    if self.transform != 0 || self.scale <= 0.0 {
                        self.filtered |= bounds.intersects(self.viewport);
                    } else {
                        let blur = surface.subsurface_blur();
                        let blurred = absolute(blur.rect, node.absolute_position());
                        let halo = K_BACKDROP_BLUR_SUPPORT
                            .saturating_add((2.0 / self.scale).ceil() as i32);
                        let sampled = self.sampled_read(
                            node,
                            blur.rect,
                            Some(&blur.shape),
                            &blur.glass,
                            grown(blurred, halo),
                            redrawn,
                        );
                        self.push_blur(
                            blurred,
                            sampled,
                            surface.subsurface_blur_id(),
                            changed || redrawn,
                            backdrop_reach(&blur.glass, self.scale),
                        );
                    }
                }
                if surface.reads_background_blur() {
                    let blur = surface.background_blur();
                    let position = node.absolute_position();
                    let blurred = absolute(blur.rect, position)
                        .united(
                            RectF::from(blur.shape.bounding_rect())
                                .translated(f64::from(position.x), f64::from(position.y))
                                .to_enclosing_rect(),
                        )
                        .intersected(bounds);
                    if !blurred.is_empty() {
                        if self.transform != 0 || self.scale <= 0.0 {
                            self.filtered |= blurred.intersects(self.viewport);
                        } else {
                            let halo = K_BACKDROP_BLUR_SUPPORT
                                .saturating_add((2.0 / self.scale).ceil() as i32);
                            let sampled = self.sampled_read(
                                node,
                                blur.rect,
                                blur.items.is_empty().then_some(&blur.shape),
                                &blur.glass,
                                grown(blurred, halo),
                                redrawn,
                            );
                            self.push_blur(
                                blurred,
                                sampled,
                                node.damage_id().value(),
                                changed || redrawn,
                                backdrop_reach_with_items(&blur.glass, &blur.items, self.scale),
                            );
                        }
                    }
                }
            }
            let mut ordinary = None;
            let mut stable_opaque = None;
            let mut body = None;
            if let Some(renderer) = self.regional_draw.filter(|_| {
                // Match Node::render_subtree: an opaque child above the body
                // can suppress the body's own paint. Such a body is not a
                // valid contributor to a rectangular draw-coverage proof.
                first <= split
                    && !changed
                    && !redrawn
                    && bounds == node.absolute_geometry()
                    && !bounds.is_empty()
                    && !node.has_non_default_color_description()
            }) {
                let (admissible, opaque) = ordinary_body(node, surface.as_deref(), renderer);
                // Intersect in scene coordinates before translating so an
                // off-output extreme coordinate cannot saturate into coverage.
                let clipped = local(bounds.intersected(self.viewport), self.origin);
                if admissible && !clipped.is_empty() {
                    ordinary = Some(clipped);
                    body = Some((node.damage_id().value(), bounds));
                    if opaque {
                        stable_opaque = Some(clipped);
                    }
                }
            }
            self.steps.push(Step::Damage {
                region: damage,
                ordinary,
                stable_opaque,
                body,
            });
            if let Some(surface) = &surface {
                if surface.reads_content_glass() {
                    if self.transform != 0 || self.scale <= 0.0 {
                        self.filtered |= bounds.intersects(self.viewport);
                    } else {
                        let glass = surface.content_glass();
                        let lens = absolute(glass.rect, node.absolute_position());
                        let halo = (backdrop_support(&glass.glass).ceil() as i32)
                            .saturating_add((2.0 / self.scale).ceil() as i32);
                        let remade = previous.is_none_or(|old| {
                            old.content_glass_revision != surface.content_glass_revision()
                        });
                        let sampled = self.sampled_read(
                            node,
                            glass.rect,
                            None,
                            &glass.glass,
                            grown(lens, halo),
                            redrawn,
                        );
                        self.push_blur(
                            lens,
                            sampled,
                            surface.content_glass_id(),
                            changed || remade || redrawn,
                            backdrop_reach_with_items(&glass.glass, &glass.items, self.scale),
                        );
                    }
                }
            }
        }
        for (i, child) in children.iter().enumerate().skip(split) {
            child.with(|n| self.visit(n, changed, redraws_children, hidden || i < first));
        }
    }

    fn finish(mut self) -> Frame {
        // Traverse the existing paint-order steps backwards. A union of
        // stable later opaque paints covers only fresh incremental damage.
        // This uses no additional scene owner and never changes visibility,
        // buffer upload, protocol feedback, snapshot history or old debt.
        if self.regional_draw.is_some() && !self.filtered && self.frame.blurs.is_empty() {
            self.frame.body_coverage = subtract_covered_body_damage(&mut self.steps, self.origin);
        }
        let damage = &mut self.frame.damage;
        for (id, previous) in &self.tracker.history {
            if !self.frame.history.contains_key(id) {
                *damage += Region::from(previous.bounds);
            }
        }
        let full = self.tracker.history.is_empty()
            || self.viewport != self.tracker.viewport
            || (!self.frame.blurs.is_empty()
                && self.projection.map(BackdropProjection::layout)
                    != self
                        .tracker
                        .backdrop_projection
                        .map(BackdropProjection::layout))
            || self.scale != self.tracker.scale
            || self.transform != self.tracker.transform;
        for step in self.steps {
            match step {
                Step::Damage { region, .. } => *damage += region,
                Step::Blur { blurred, index } => {
                    let blur = &mut self.frame.blurs[index];
                    let sampled = local(blur.sampled, self.origin);
                    blur.stale |= full;
                    if blur.stale {
                        *damage += Region::from(local(blurred, self.origin));
                        continue;
                    }
                    let changed = damage
                        .intersected(&Region::from(sampled))
                        .bounding_rect()
                        .united(local(blur.outside, self.origin));
                    if changed.is_empty() {
                        continue;
                    }
                    let redone =
                        grown(changed, blur.reach.shown).intersected(local(blurred, self.origin));
                    if redone.is_empty() {
                        continue;
                    }
                    blur.changed = absolute(changed, self.origin);
                    blur.read = absolute(
                        grown(changed, blur.reach.read).intersected(sampled),
                        self.origin,
                    );
                    *damage += Region::from(redone);
                }
            }
        }
        let local_viewport = Region::from(Rect::from(self.viewport.size()));
        *damage = damage.intersected(&local_viewport);
        if full || (self.filtered && !damage.is_empty()) {
            *damage = local_viewport;
            for blur in &mut self.frame.blurs {
                blur.stale = true;
            }
        }
        // A retry/repair can visit an effect even without new display
        // damage. An unproved native source must not certify retained pixels,
        // and the first proved draw after it must start a fresh capture.
        // This changes private texture validity, not whether an output wakes.
        if self.scene_output
            && (self
                .projection
                .and_then(BackdropProjection::read_source)
                .is_none()
                || matches!(
                    self.tracker.backdrop_projection,
                    Some(BackdropProjection::Unproved(_))
                ))
        {
            for blur in &mut self.frame.blurs {
                blur.stale = true;
            }
        }
        *damage = damage.translated(self.origin.x, self.origin.y);
        self.frame
    }
}

/// An exact rectangular paint, not merely a node claiming Content::Opaque.
/// In particular imported/shared images may carry independent availability
/// and GPU-sample obligations. Only private, ready, same-renderer copies are
/// admitted here. Color nodes have no sampled-resource obligation.
fn ordinary_body(
    node: &NodeView,
    surface: Option<&SurfaceNode>,
    renderer: &dyn Renderer,
) -> (bool, bool) {
    if let Some(color) = node.behavior::<ColorNode>() {
        let color = color.color();
        let finite = [color.r, color.g, color.b, color.a]
            .iter()
            .all(|v| v.is_finite());
        return (finite, finite && color.a == 1.0);
    }
    if let Some(surface) = surface {
        if surface.alpha().is_finite()
            && surface.texture_mapping() == AffineTransform::default()
            && !surface.has_content_shape()
            && !surface.has_background_blur()
            && !surface.has_subsurface_blur()
            && !surface.reads_content_glass()
            && let Some(SurfaceTexture::Copied(texture)) = surface.texture()
            && !texture.size().is_empty()
            && renderer.can_reuse_texture(texture.as_ref())
        {
            return (
                true,
                surface.alpha() == 1.0
                    && surface.is_opaque()
                    && (!texture.format().has_alpha() || texture.metadata().content_opaque.get()),
            );
        }
    }
    (false, false)
}

fn subtract_covered_body_damage(steps: &mut [Step], origin: Point) -> Vec<BodyCoverage> {
    // Region fragmentation is client-influenced. Stop accumulating a proof
    // rather than falling back to an over-covering bounding rectangle.
    const MAX_COVER_RECTS: usize = 64;
    let mut covered = Region::default();
    let mut cover_budget = MAX_COVER_RECTS;
    // Limit transient proof storage too. Unproved paints follow the source
    // traversal even if a later opaque union might have hidden them.
    const MAX_BODY_PROOFS: usize = 128;
    let mut body_coverage = Vec::new();
    for step in steps.iter_mut().rev() {
        let Step::Damage {
            region,
            ordinary,
            stable_opaque,
            body,
        } = step
        else {
            continue;
        };
        if let Some(bounds) = *ordinary
            && covered.intersects_rect(bounds)
        {
            let cover = covered.intersected(&Region::from(bounds));
            if !region.is_empty() && region.rect_count() <= MAX_COVER_RECTS {
                let remainder = region.subtracted(&cover);
                if remainder.rect_count() <= MAX_COVER_RECTS {
                    *region = remainder;
                }
            }
            if body_coverage.len() < MAX_BODY_PROOFS
                && let Some((id, bounds_absolute)) = *body
            {
                let uncovered = Region::from(bounds).subtracted(&cover);
                if uncovered.rect_count() <= MAX_COVER_RECTS {
                    body_coverage.push(BodyCoverage {
                        id,
                        bounds: bounds_absolute,
                        uncovered: uncovered.translated(origin.x, origin.y),
                    });
                }
            }
        }
        if let Some(bounds) = *stable_opaque
            && cover_budget > 0
        {
            cover_budget -= 1;
            let union = covered.united(&Region::from(bounds));
            if union.rect_count() <= MAX_COVER_RECTS {
                covered = union;
            }
        }
    }
    body_coverage
}

fn expanded_content_damage(node: &NodeView, damage: &Region) -> Region {
    let Some(surface) = node.behavior::<SurfaceNode>() else {
        return damage.clone();
    };
    let Some(texture) = surface.texture() else {
        return damage.clone();
    };
    if node.geometry().is_empty() || damage.is_empty() {
        return damage.clone();
    }
    let size = node.geometry().size();
    let pixels = texture.texture().size();
    let to_buffer =
        AffineTransform::from_scale(1.0 / f64::from(size.width), 1.0 / f64::from(size.height))
            * surface.texture_mapping()
            * AffineTransform::from_scale(f64::from(pixels.width), f64::from(pixels.height));
    let (to_surface, invertible) = to_buffer.inverted();
    let bounds = Rect::from(size);
    if !invertible {
        return Region::from(bounds);
    }
    let mut result = Region::default();
    for rect in damage.intersected(&Region::from(bounds)).rects() {
        let source = to_buffer
            .map_rect_f(RectF::from(*rect))
            .adjusted(-1.0, -1.0, 1.0, 1.0);
        result += Region::from(
            to_surface
                .map_rect_f(source)
                .to_enclosing_rect()
                .intersected(bounds),
        );
    }
    result
}

#[cfg(test)]
mod rect_clip_tests;
