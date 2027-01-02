//! Original scene/node.h and node.cpp: parent-owned trees, child stacking,
//! accumulated geometry, visibility, change notification and damage history.
//! Original virtual node behavior is connected through NodeBehavior.
mod composition_projection;
use super::{
    node_behavior::{ColorNode, NodeBehavior, PlainNode, TextureNode},
    surface_node::SurfaceNode,
    wallpaper_node::WallpaperNode,
    window_animation::{AnimationStyle, WindowAnimation},
};
use crate::render::renderer::Renderer;
use composition_projection::RectangularProjection;
use lawn_toolkit::base::{
    geometry::{Point, PointF, Rect},
    region::Region,
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    fmt,
    ops::Deref,
    rc::{Rc, Weak},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_DAMAGE_ID: AtomicU64 = AtomicU64::new(0);
static MUTATIONS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    static CONTROL_MUTATION_EPOCH: Cell<u64> = const { Cell::new(0) };
}

fn record_mutation() {
    let ticket = MUTATIONS.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
    CONTROL_MUTATION_EPOCH.set(ticket);
}

#[cfg(test)]
thread_local! {
    static PROJECTION_MISSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct DamageId(u64);

impl DamageId {
    pub fn value(self) -> u64 {
        self.0
    }
}

/// A rejected output never visits the subtree. A shader clip draws the
/// subtree and attenuates fragments; its logical edges are not scissors.
#[derive(Clone, Copy)]
pub(super) enum OutputClip {
    Rejected,
    Unclipped,
    Shader(Rect),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Content {
    #[default]
    None,
    Opaque,
    Translucent,
}

/// Non-owning reference, replacing the original raw Node pointer. Observers
/// do not prolong a detached node's lifetime.
#[derive(Clone)]
pub struct NodeRef {
    id: DamageId,
    inner: Weak<RefCell<State>>,
}

impl PartialEq for NodeRef {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}
impl Eq for NodeRef {}
impl fmt::Debug for NodeRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeRef")
            .field("id", &self.id)
            .field("alive", &self.is_alive())
            .finish()
    }
}
impl NodeRef {
    pub fn damage_id(&self) -> DamageId {
        self.id
    }
    pub fn is_alive(&self) -> bool {
        self.inner.strong_count() != 0
    }
    /// Hold a live reference for this operation only. No strong owner escapes
    /// through the API; stale handles are explicitly rejected.
    pub fn with<R>(&self, operation: impl FnOnce(&NodeView) -> R) -> Option<R> {
        let inner = self.inner.upgrade()?;
        Some(operation(&NodeView { inner }))
    }
}

type Changed = Rc<dyn Fn()>;

#[derive(Clone, Copy, Default)]
enum ProjectionCache {
    #[default]
    Dirty,
    Unknown,
    Rectangular(RectangularProjection),
}

struct State {
    id: DamageId,
    color_tag_count: usize,
    color_tagged: bool,
    revision: u64,
    content_revision: u64,
    damage_history: VecDeque<(u64, Region)>,
    changed: Option<Changed>,
    frame_requested: Option<Changed>,
    name: String,
    parent: Option<NodeRef>,
    children: Vec<Node>,
    child_order: Vec<NodeRef>,
    geometry: Rect,
    visible: bool,
    promoted_to_overlay: bool,
    event_targeting_blocked: bool,
    overview_clip: Option<Rect>,
    overview_input_blocked: bool,
    excluded_from_capture: bool,
    children_below_parent: usize,
    projection: ProjectionCache,
    behavior: Rc<dyn NodeBehavior>,
}

/// The unique owning handle, analogous to the original unique_ptr<Node>.
/// Moving children transfers ownership rather than cloning it.
pub struct Node {
    view: NodeView,
}

impl fmt::Debug for Node {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Node")
            .field("id", &self.damage_id())
            .field("name", &self.name())
            .finish()
    }
}
impl Default for Node {
    fn default() -> Self {
        Self::new("")
    }
}
impl Deref for Node {
    type Target = NodeView;
    fn deref(&self) -> &Self::Target {
        &self.view
    }
}
impl Node {
    pub fn new(name: impl Into<String>) -> Self {
        Self::with_behavior(name, Rc::new(PlainNode))
    }
    pub fn with_behavior(name: impl Into<String>, behavior: Rc<dyn NodeBehavior>) -> Self {
        Self {
            view: NodeView {
                inner: Rc::new(RefCell::new(State {
                    id: Self::next_damage_id(),
                    color_tag_count: 0,
                    color_tagged: false,
                    revision: 0,
                    content_revision: 0,
                    damage_history: VecDeque::new(),
                    changed: None,
                    frame_requested: None,
                    name: name.into(),
                    parent: None,
                    children: Vec::new(),
                    child_order: Vec::new(),
                    geometry: Rect::default(),
                    visible: true,
                    promoted_to_overlay: false,
                    event_targeting_blocked: false,
                    overview_clip: None,
                    overview_input_blocked: false,
                    excluded_from_capture: false,
                    children_below_parent: 0,
                    projection: ProjectionCache::Dirty,
                    behavior,
                })),
            },
        }
    }
    pub(super) fn next_damage_id() -> DamageId {
        DamageId(
            NEXT_DAMAGE_ID
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_add(1),
        )
    }
    /// Process-wide count of notified node mutations across control owners.
    pub fn mutations() -> u64 {
        MUTATIONS.load(Ordering::Relaxed)
    }

    /// Equality witness for notified node mutations on this control thread.
    /// All its Rc-owned trees share the witness, so even a different local
    /// root invalidates it. Other threads cannot access these nodes.
    /// This is not an epoch for unnotified state or global renderer settings.
    pub(crate) fn control_mutation_epoch() -> u64 {
        CONTROL_MUTATION_EPOCH.get()
    }
}

/// Borrow-scoped access to a Node. Its contents stay thread-local and
/// change callbacks are dispatched without holding mutable borrows.
pub struct NodeView {
    inner: Rc<RefCell<State>>,
}

impl NodeView {
    pub fn reference(&self) -> NodeRef {
        NodeRef {
            id: self.damage_id(),
            inner: Rc::downgrade(&self.inner),
        }
    }
    pub fn damage_id(&self) -> DamageId {
        self.inner.borrow().id
    }
    pub fn name(&self) -> String {
        self.inner.borrow().name.clone()
    }
    pub fn parent(&self) -> Option<NodeRef> {
        self.inner.borrow().parent.clone().filter(NodeRef::is_alive)
    }
    pub fn children(&self) -> Vec<NodeRef> {
        self.inner.borrow().child_order.clone()
    }
    pub(crate) fn last_child_id(&self) -> Option<DamageId> {
        self.inner
            .borrow()
            .child_order
            .last()
            .map(NodeRef::damage_id)
    }
    fn ancestors(&self) -> Ancestors {
        Ancestors {
            next: Some(self.reference()),
        }
    }

    /// Transfer detached child ownership on success, or return the original owner on
    /// invalid attachment (self/ancestor cycles or a child already attached).
    pub fn add_child(&self, child: Node) -> Result<NodeRef, Node> {
        let reference = child.reference();
        if child.parent().is_some() || self.ancestors().any(|ancestor| ancestor == reference) {
            return Err(child);
        }
        self.adjust_color_tags(child.inner.borrow().color_tag_count as isize);
        child.inner.borrow_mut().parent = Some(self.reference());
        {
            let mut state = self.inner.borrow_mut();
            state.children.push(child);
            state.child_order.push(reference.clone());
        }
        self.invalidate_projection();
        reference.with(NodeView::notify_changed);
        Ok(reference)
    }

    pub fn remove_child(&self, child: &NodeRef) -> Option<Node> {
        let result = {
            let mut state = self.inner.borrow_mut();
            let index = state
                .children
                .iter()
                .position(|owned| owned.damage_id() == child.id)?;
            state.child_order.retain(|node| node != child);
            state.children.remove(index)
        };
        self.invalidate_projection();
        // As in the original, removal notifies the old ancestry before the
        // parent pointer and colour counts are detached.
        result.notify_changed();
        self.adjust_color_tags(-(result.inner.borrow().color_tag_count as isize));
        result.inner.borrow_mut().parent = None;
        Some(result)
    }

    pub fn raise(&self, child: &NodeRef) {
        let mut state = self.inner.borrow_mut();
        let Some(index) = state.child_order.iter().position(|node| node == child) else {
            return;
        };
        if index + 1 == state.child_order.len() {
            return;
        }
        state.child_order[index..].rotate_left(1);
        drop(state);
        child.with(NodeView::notify_changed);
    }
    pub fn lower(&self, child: &NodeRef) {
        let mut state = self.inner.borrow_mut();
        let Some(index) = state.child_order.iter().position(|node| node == child) else {
            return;
        };
        if index == 0 {
            return;
        }
        state.child_order[..=index].rotate_right(1);
        drop(state);
        child.with(NodeView::notify_changed);
    }

    /// Keep a longest increasing subsequence of current positions (patience
    /// sorting), notifying only the original nodes that move.
    pub fn reorder_children(&self, order: &[NodeRef]) {
        let old = self.children();
        if order.len() != old.len() {
            return;
        }
        let positions: HashMap<_, _> = old
            .iter()
            .enumerate()
            .map(|(i, node)| (node.id, i))
            .collect();
        let mut sequence = Vec::with_capacity(order.len());
        let mut listed = vec![false; order.len()];
        for child in order {
            let Some(&index) = positions.get(&child.id) else {
                return;
            };
            if listed[index] {
                return;
            }
            listed[index] = true;
            sequence.push(index);
        }
        let mut tails: Vec<usize> = Vec::new();
        let mut previous = vec![None; sequence.len()];
        for (i, &value) in sequence.iter().enumerate() {
            let slot = tails.partition_point(|&index| sequence[index] < value);
            if slot > 0 {
                previous[i] = Some(tails[slot - 1]);
            }
            if slot == tails.len() {
                tails.push(i);
            } else {
                tails[slot] = i;
            }
        }
        let mut kept = vec![false; sequence.len()];
        let mut current = tails.last().copied();
        while let Some(i) = current {
            kept[i] = true;
            current = previous[i];
        }
        self.inner.borrow_mut().child_order = order.to_vec();
        for (i, child) in order.iter().enumerate() {
            if !kept[i] {
                child.with(NodeView::notify_changed);
            }
        }
    }

    pub fn children_below_parent(&self) -> usize {
        self.inner.borrow().children_below_parent
    }
    pub fn set_children_below_parent(&self, count: usize) {
        let mut state = self.inner.borrow_mut();
        if state.children_below_parent == count {
            return;
        }
        state.children_below_parent = count;
        drop(state);
        self.notify_changed();
    }

    fn invalidate_projection(&self) {
        for ancestor in self.ancestors() {
            let old = ancestor.with(|node| std::mem::take(&mut node.inner.borrow_mut().projection));
            // A valid ancestor projection requires every member to have
            // been projected. A dirty child cannot leave a valid proof above.
            if matches!(old, Some(ProjectionCache::Dirty) | None) {
                break;
            }
        }
    }

    fn composition_projection(&self) -> Option<RectangularProjection> {
        let (geometry, paints, has_surface, children) = {
            let state = self.inner.borrow();
            match state.projection {
                ProjectionCache::Rectangular(projection) => return Some(projection),
                ProjectionCache::Unknown => return None,
                ProjectionCache::Dirty => {}
            }
            #[cfg(test)]
            PROJECTION_MISSES.set(PROJECTION_MISSES.get() + 1);
            let behavior = &*state.behavior;
            let plain = behavior.downcast_ref::<PlainNode>().is_some();
            let surface = behavior.downcast_ref::<SurfaceNode>().is_some();
            // These types have fixed rectangular bounds and never replace
            // their subtree. Generic behavior and animation state are live.
            let paints = surface
                || behavior.downcast_ref::<ColorNode>().is_some()
                || behavior.downcast_ref::<TextureNode>().is_some()
                || behavior.downcast_ref::<WallpaperNode>().is_some();
            if !plain && !paints {
                drop(state);
                self.inner.borrow_mut().projection = ProjectionCache::Unknown;
                return None;
            }
            (state.geometry, paints, surface, state.child_order.clone())
        };
        let projection = (|| {
            let mut projected = RectangularProjection::new(geometry, paints, has_surface)?;
            for child in children {
                let child = child.with(Self::composition_projection)??;
                projected.include(child, geometry.top_left())?;
            }
            Some(projected)
        })();
        self.inner.borrow_mut().projection =
            projection.map_or(ProjectionCache::Unknown, ProjectionCache::Rectangular);
        projection
    }

    #[cfg(test)]
    pub(super) fn projection_misses() -> usize {
        PROJECTION_MISSES.get()
    }

    /// A rectangular group cannot require an animation/full-repaint walk.
    /// Leaves are cheaper to query directly. This is metadata only: it
    /// carries no buffer readiness, opacity or effect-state assertion.
    pub(super) fn rectangular_group(&self) -> bool {
        let branch = !self.inner.borrow().child_order.is_empty();
        branch && self.composition_projection().is_some()
    }

    pub(super) fn projection_excludes_output(&self, viewport: Rect, committed: bool) -> bool {
        let branch = !self.inner.borrow().child_order.is_empty();
        if !branch {
            return false;
        }
        let Some(projection) = self.composition_projection() else {
            return false;
        };
        // Even a surface outside the output may issue live nonlocal reads.
        // The sampled traversal only counts its body. Committed planning
        // still needs every live surface's effect barrier.
        if committed && projection.has_surface {
            return false;
        }
        projection.excludes_output(
            viewport,
            self.ancestors()
                .skip(1)
                .filter_map(|node| node.with(NodeView::position)),
        )
    }

    pub fn geometry(&self) -> Rect {
        self.inner.borrow().geometry
    }
    pub fn set_geometry(&self, geometry: Rect) {
        let mut state = self.inner.borrow_mut();
        if state.geometry == geometry {
            return;
        }
        state.geometry = geometry;
        drop(state);
        self.invalidate_projection();
        self.notify_changed();
    }
    pub fn position(&self) -> Point {
        self.geometry().top_left()
    }
    pub fn set_position(&self, position: Point) {
        self.set_geometry(Rect::from_origin_size(position, self.geometry().size()));
    }
    pub fn absolute_position(&self) -> Point {
        self.ancestors()
            .filter_map(|n| n.with(NodeView::position))
            .fold(Point::default(), |a, b| a + b)
    }
    pub fn absolute_geometry(&self) -> Rect {
        Rect::from_origin_size(self.absolute_position(), self.geometry().size())
    }

    pub fn is_visible(&self) -> bool {
        self.inner.borrow().visible
    }
    pub fn is_effectively_visible(&self) -> bool {
        self.ancestors()
            .all(|n| n.with(NodeView::is_visible).unwrap_or(false))
    }
    pub fn set_visible(&self, visible: bool) {
        if self.is_visible() == visible {
            return;
        }
        self.notify_changed();
        self.inner.borrow_mut().visible = visible;
        if visible {
            self.notify_changed();
        }
    }

    /// Callbacks queue work; they must not mutate or render the scene inline.
    /// Copy the callback handles before invoking them, never a RefCell borrow.
    pub fn change_callback(&self) -> Option<Rc<dyn Fn()>> {
        self.inner.borrow().changed.clone()
    }
    pub fn set_change_callback(&self, callback: Option<Rc<dyn Fn()>>) {
        self.inner.borrow_mut().changed = callback;
    }
    /// Explicit source clock requests need not have changed pixels yet.
    /// Native output-demand routing may distinguish them from ordinary
    /// scene mutations; existing observers keep their legacy callback.
    pub fn set_frame_requested_callback(&self, callback: Option<Rc<dyn Fn()>>) {
        self.inner.borrow_mut().frame_requested = callback;
    }
    fn dispatch_changed(&self, explicit_frame: bool) {
        if !self.is_effectively_visible() {
            return;
        }
        let callbacks: Vec<_> = self
            .ancestors()
            .filter_map(|n| {
                n.with(|view| {
                    let state = view.inner.borrow();
                    if explicit_frame {
                        state
                            .frame_requested
                            .clone()
                            .or_else(|| state.changed.clone())
                    } else {
                        state.changed.clone()
                    }
                })
                .flatten()
            })
            .collect();
        for callback in callbacks {
            callback();
        }
    }
    pub fn notify_changed(&self) {
        {
            let mut state = self.inner.borrow_mut();
            state.revision = state.revision.wrapping_add(1);
        }
        record_mutation();
        self.dispatch_changed(false);
    }
    pub fn request_frame(&self) {
        self.dispatch_changed(true);
    }
    pub fn notify_damage(&self, damage: &Region) {
        if damage.is_empty() {
            return;
        }
        {
            let mut state = self.inner.borrow_mut();
            state.content_revision = state.content_revision.wrapping_add(1);
            let revision = state.content_revision;
            state.damage_history.push_back((revision, damage.clone()));
            if state.damage_history.len() > 32 {
                state.damage_history.pop_front();
            }
        }
        record_mutation();
        self.dispatch_changed(false);
    }
    pub fn revision(&self) -> u64 {
        self.inner.borrow().revision
    }
    pub fn content_revision(&self) -> u64 {
        self.inner.borrow().content_revision
    }
    pub fn damage_since(&self, revision: u64) -> Region {
        let state = self.inner.borrow();
        if revision == state.content_revision {
            return Region::default();
        }
        if state
            .damage_history
            .front()
            .is_none_or(|(first, _)| revision.wrapping_add(1) < *first)
        {
            return Region::from(Rect::from(state.geometry.size()));
        }
        state
            .damage_history
            .iter()
            .filter(|(serial, _)| *serial > revision)
            .fold(Region::default(), |result, (_, damage)| {
                result.united(damage)
            })
    }

    fn adjust_color_tags(&self, delta: isize) {
        if delta != 0 {
            for ancestor in self.ancestors() {
                ancestor.with(|node| {
                    let mut state = node.inner.borrow_mut();
                    state.color_tag_count = state
                        .color_tag_count
                        .checked_add_signed(delta)
                        .expect("balanced scene color tags");
                });
            }
        }
    }
    pub fn set_color_tagged(&self, tagged: bool) {
        let mut state = self.inner.borrow_mut();
        if state.color_tagged == tagged {
            return;
        }
        state.color_tagged = tagged;
        drop(state);
        self.adjust_color_tags(if tagged { 1 } else { -1 });
    }
    pub fn has_non_default_color_description(&self) -> bool {
        self.inner.borrow().color_tagged
    }
    pub fn subtree_has_color_tags(&self) -> bool {
        self.inner.borrow().color_tag_count != 0
    }

    fn virtual_behavior(&self) -> Rc<dyn NodeBehavior> {
        self.inner.borrow().behavior.clone()
    }

    pub fn behavior<T: NodeBehavior>(&self) -> Option<Rc<T>> {
        self.virtual_behavior().downcast_rc::<T>().ok()
    }

    pub fn absolute_paint_bounds(&self) -> Rect {
        self.virtual_behavior().absolute_paint_bounds(self)
    }
    pub fn content(&self) -> Content {
        self.virtual_behavior().content()
    }
    pub(super) fn is_window_animation(&self) -> bool {
        self.virtual_behavior().is_window_animation()
    }
    pub fn paints_subtree(&self) -> bool {
        self.virtual_behavior().paints_subtree()
    }
    pub fn requires_full_repaint(&self) -> bool {
        self.virtual_behavior().requires_full_repaint()
    }
    fn idle_render_leaf_with(&self, behavior: &dyn NodeBehavior) -> bool {
        behavior.idle_render_noop()
            && !behavior.paints_subtree()
            && !behavior.paints_when_hidden()
            && self.children().is_empty()
    }
    /// An own paint with no non-local background reads. A subtree replacement
    /// needs an independent proof; the plane planner never descends through it.
    pub(super) fn proven_local_backdrop_behavior(&self) -> bool {
        let b = self.virtual_behavior();
        self.idle_render_leaf_with(b.as_ref()) || b.sparse_repaint_safe()
    }
    fn ordinary_geometry(&self, behavior: &dyn NodeBehavior) -> bool {
        !behavior.paints_subtree()
            && !behavior.paints_when_hidden()
            && !self.is_promoted_to_overlay()
            && !self.is_excluded_from_capture()
            && behavior
                .downcast_ref::<WindowAnimation>()
                .is_none_or(|animation| animation.style() == AnimationStyle::None)
            && behavior
                .downcast_ref::<SurfaceNode>()
                .is_none_or(|surface| !surface.has_content_shape())
    }

    /// A clip may bound writes to the real output, not reads from a retained
    /// intermediate or sibling-scene capture. Unknown effects keep full bounds.
    pub(super) fn ordinary_rect_damage_tree(&self) -> bool {
        let behavior = self.virtual_behavior();
        if (!self.is_visible() && !behavior.paints_when_hidden())
            || self.idle_render_leaf_with(behavior.as_ref())
        {
            return true;
        }
        self.ordinary_geometry(behavior.as_ref())
            && behavior.honors_output_subtree_clips()
            && behavior.sparse_repaint_safe()
            && self
                .children()
                .iter()
                .all(|child| child.with(Self::ordinary_rect_damage_tree).unwrap_or(false))
    }

    /// The existing explicit source no-paint proof, also usable for
    /// conservative private scratch retention (never a capture grant).
    #[cfg(feature = "vulkan")]
    pub(crate) fn is_idle_render_leaf(&self) -> bool {
        self.idle_render_leaf_with(self.virtual_behavior().as_ref())
    }
    pub(super) fn sparse_repaint_safe(&self, regional: &mut bool) -> bool {
        if !self.is_visible() && !self.paints_when_hidden() {
            return true;
        }
        let behavior = self.virtual_behavior();
        // A source effect can stay attached (including its capture exclusion)
        // while its actual render entry point is completely idle. Only an
        // explicitly inert leaf may leave both repaint proofs unchanged.
        // Geometry/history and capture/presentation policy are not skipped.
        if self.idle_render_leaf_with(behavior.as_ref()) {
            return true;
        }
        // This stricter proof is separate from the existing sparse-scissor
        // opt-in. Retained animation snapshots may change their footprint
        // even after settling; only the explicit direct style is admitted.
        if self.overview_clip().is_some() {
            *regional = false;
            return false;
        }
        if *regional {
            *regional = self.ordinary_geometry(behavior.as_ref());
        }
        behavior.sparse_repaint_safe()
            && self.children().iter().all(|child| {
                child
                    .with(|node| node.sparse_repaint_safe(regional))
                    .unwrap_or(false)
            })
    }
    pub fn paints_when_hidden(&self) -> bool {
        self.virtual_behavior().paints_when_hidden()
    }
    pub fn redraws_subtree(&self, viewport: Rect, scale: f64) -> bool {
        self.virtual_behavior()
            .redraws_subtree_for(self, viewport, scale)
    }
    pub fn accepts_input(&self, point: PointF) -> bool {
        !self.is_event_targeting_blocked()
            && self.overview_clip().is_none_or(|clip| {
                let p = point.to_floored_point();
                p.x >= clip.left() && p.x < clip.right() && p.y >= clip.top() && p.y < clip.bottom()
            })
            && self.virtual_behavior().accepts_input(point)
    }
    pub fn occludes_output(&self, renderer: &dyn Renderer) -> bool {
        self.overview_clip().is_none_or(|clip| {
            let viewport = renderer.state().output_context().logical_viewport;
            !viewport.is_empty() && clip.contains_rect(viewport)
        }) && self.virtual_behavior().occludes_output(self, renderer)
    }
    pub fn occludes_viewport(&self, viewport: Rect) -> bool {
        self.overview_clip()
            .is_none_or(|clip| clip.contains_rect(viewport))
            && self.virtual_behavior().occludes_viewport(self, viewport)
    }

    fn first_unoccluded_child(children: &[NodeRef], renderer: &dyn Renderer) -> usize {
        children
            .iter()
            .rposition(|child| {
                child
                    .with(|node| node.is_visible() && node.occludes_output(renderer))
                    .unwrap_or(false)
            })
            .unwrap_or(0)
    }
    pub fn subtree_occludes_output(&self, renderer: &dyn Renderer) -> bool {
        self.is_visible()
            && self.overview_clip().is_none_or(|clip| {
                let viewport = renderer.state().output_context().logical_viewport;
                !viewport.is_empty() && clip.contains_rect(viewport)
            })
            && (self.occludes_output(renderer)
                || self.children().iter().any(|child| {
                    child
                        .with(|node| node.subtree_occludes_output(renderer))
                        .unwrap_or(false)
                }))
    }
    pub fn render(&self, renderer: &mut dyn Renderer) {
        match self.clip_for_output(|| renderer.state().output_context().logical_viewport) {
            OutputClip::Rejected => (),
            OutputClip::Unclipped => self.virtual_behavior().render(self, renderer),
            OutputClip::Shader(clip) => {
                renderer.push_rounded_clip(crate::render::rounded_shape::RoundedShape {
                    bounds: lawn_toolkit::base::geometry::RectF::from(clip),
                    ..Default::default()
                });
                self.virtual_behavior().render(self, renderer);
                renderer.pop_rounded_clip();
            }
        }
    }

    /// Source Node::renderSubtree: draw backdrop, children below, the body,
    /// then siblings above. Retained/occluding roles may coalesce lower draws.
    pub fn render_subtree(&self, renderer: &mut dyn Renderer) {
        let children = self.children();
        let split = self.children_below_parent().min(children.len());
        let first = Self::first_unoccluded_child(&children, renderer);
        let behavior = self.virtual_behavior();
        if first <= split {
            behavior.paint_backdrop(self, renderer, self.absolute_geometry());
        }
        for child in children.iter().take(split).skip(first) {
            child.with(|node| node.render(renderer));
        }
        if first <= split {
            behavior.paint_over_children_below(self, renderer, self.absolute_geometry());
            behavior.paint(self, renderer, self.absolute_geometry());
        }
        let mut next = split.max(first);
        for i in (next.saturating_add(1)..children.len()).rev() {
            if children[i]
                .with(|node| {
                    node.virtual_behavior()
                        .render_siblings_below(node, renderer, next, i)
                })
                .unwrap_or(false)
            {
                next = i;
                break;
            }
        }
        for child in children.iter().skip(next) {
            child.with(|node| node.render(renderer));
        }
    }

    pub fn render_for_capture(&self, renderer: &mut dyn Renderer) {
        if !self.is_visible() {
            return;
        }
        let children = self.children();
        let split = self.children_below_parent().min(children.len());
        // A protected opaque sibling is not part of this capture. Its
        // normal display occlusion must not erase the allowed scene below.
        let first = children
            .iter()
            .rposition(|child| {
                child
                    .with(|node| {
                        node.is_visible()
                            && !node.is_excluded_from_capture()
                            && node.occludes_output(renderer)
                    })
                    .unwrap_or(false)
            })
            .unwrap_or(0);
        let behavior = self.virtual_behavior();
        if first <= split {
            behavior.paint_backdrop(self, renderer, self.absolute_geometry());
        }
        for (i, child) in children.iter().enumerate().skip(first) {
            if i == split {
                behavior.paint_over_children_below(self, renderer, self.absolute_geometry());
                behavior.paint(self, renderer, self.absolute_geometry());
            }
            child.with(|node| {
                if !node.is_excluded_from_capture() {
                    node.render(renderer);
                }
            });
        }
        if split >= children.len() && first <= split {
            behavior.paint_over_children_below(self, renderer, self.absolute_geometry());
            behavior.paint(self, renderer, self.absolute_geometry());
        }
    }

    pub fn is_retired(&self) -> bool {
        self.virtual_behavior().is_retired()
    }
    pub fn finish_retiring(&self) {
        self.virtual_behavior().finish_retiring(self);
    }
    pub fn release_render_resources(&self) {
        self.virtual_behavior().release_render_resources(self);
    }
    pub fn collect_retired(&self) {
        for child in self.children() {
            if child
                .with(|node| {
                    node.collect_retired();
                    node.is_retired()
                })
                .unwrap_or(false)
            {
                self.remove_child(&child);
            }
        }
    }

    pub fn is_promoted_to_overlay(&self) -> bool {
        self.inner.borrow().promoted_to_overlay
    }
    pub fn set_promoted_to_overlay(&self, promoted: bool) {
        let mut state = self.inner.borrow_mut();
        if state.promoted_to_overlay != promoted {
            record_mutation();
            state.promoted_to_overlay = promoted;
        }
    }
    pub fn is_event_targeting_blocked(&self) -> bool {
        let state = self.inner.borrow();
        state.event_targeting_blocked || state.overview_input_blocked
    }
    /// Logical clipping only. Not a physical write or opacity proof at
    /// fractionally placed antialiased edges.
    pub(super) fn clipped_area(&self, inherited: Rect) -> Rect {
        self.overview_clip()
            .map_or(inherited, |clip| inherited.intersected(clip))
    }
    pub(super) fn clip_for_output(&self, viewport: impl FnOnce() -> Rect) -> OutputClip {
        let Some(clip) = self.overview_clip() else {
            return OutputClip::Unclipped;
        };
        let viewport = viewport();
        if !viewport.is_empty() && !clip.intersects(viewport) {
            OutputClip::Rejected
        } else if viewport.is_empty() || !clip.contains_rect(viewport) {
            OutputClip::Shader(clip)
        } else {
            OutputClip::Unclipped
        }
    }
    pub(super) fn skips_output_for_clip(&self, viewport: Rect) -> bool {
        matches!(self.clip_for_output(|| viewport), OutputClip::Rejected)
    }
    pub(crate) fn overview_clip(&self) -> Option<Rect> {
        self.inner.borrow().overview_clip
    }
    pub(crate) fn set_overview_presentation(&self, clip: Option<Rect>, blocked: bool) {
        let changed = {
            let mut state = self.inner.borrow_mut();
            state.overview_input_blocked = blocked;
            std::mem::replace(&mut state.overview_clip, clip) != clip
        };
        if changed {
            self.notify_changed();
        }
    }
    pub fn set_event_targeting_blocked(&self, blocked: bool) {
        self.inner.borrow_mut().event_targeting_blocked = blocked;
    }
    pub fn is_excluded_from_capture(&self) -> bool {
        self.inner.borrow().excluded_from_capture
    }
    pub fn set_excluded_from_capture(&self, excluded: bool) {
        let mut inner = self.inner.borrow_mut();
        if inner.excluded_from_capture != excluded {
            super::preview_privacy::invalidate();
            inner.excluded_from_capture = excluded;
        }
    }
}

struct Ancestors {
    next: Option<NodeRef>,
}
impl Iterator for Ancestors {
    type Item = NodeRef;
    fn next(&mut self) -> Option<Self::Item> {
        let current = self.next.take()?;
        self.next = current.with(NodeView::parent).flatten();
        Some(current)
    }
}

#[cfg(test)]
mod mutation_tests {
    use super::*;

    #[test]
    fn notified_changes_advance_the_owner_ticket_before_callbacks() {
        let n = Node::default();
        let observed = Rc::new(Cell::new(None));
        let record = observed.clone();
        n.set_change_callback(Some(Rc::new(move || {
            record.set(Some(Node::control_mutation_epoch()));
        })));
        let mut previous = Node::control_mutation_epoch();
        let damage = Region::from(Rect::new(0, 0, 2, 2));
        n.notify_changed();
        let changed = Node::control_mutation_epoch();
        assert_ne!(changed, previous);
        assert_eq!(observed.take(), Some(changed));

        n.notify_damage(&damage);
        previous = Node::control_mutation_epoch();
        assert_ne!(previous, changed);
        assert_eq!(observed.take(), Some(previous));

        // Different root, same owner. A plane toggle has no change callback
        // but must invalidate old scene proofs on this owner too.
        let other = Node::default();
        other.set_promoted_to_overlay(true);
        let promoted = Node::control_mutation_epoch();
        assert_ne!(promoted, previous);
        n.notify_damage(&Region::default());
        other.set_promoted_to_overlay(true);
        n.request_frame();
        assert_eq!(Node::control_mutation_epoch(), promoted);
        assert_eq!(observed.take(), Some(promoted));
        other.set_promoted_to_overlay(false);
        assert_ne!(Node::control_mutation_epoch(), promoted);
    }
}
