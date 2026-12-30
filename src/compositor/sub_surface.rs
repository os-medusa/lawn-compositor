// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/components/exo/sub_surface.h, sub_surface.cc, display.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original SubSurface role and Surface hierarchy/commit ordering. Stable
//! numeric identities replace raw Surface pointers; a protocol role can survive
//! the destruction of either endpoint. Scene node ownership and native event
//! loop/observer dispatch are integrated separately.
use super::menu_model::{GtkMenuAddress, MenuModel};
use super::output::{OutputView, preferred_scale_for};
use super::output_scale::OutputScale;
use super::surface::{CommitRequest, MenuAddress, Surface, WindowLevel};
use super::surface_observer::{ObserverEntry, ObserverId, RoleState, SurfaceObserver};
use super::texture_upload::{PendingSurfaceUploads, TextureApplyOutcome, TextureUploadWork};
use super::visibility::{ViewportCoverage, VisibilityUse};
use crate::scene::{
    node::{DamageId, Node, NodeRef, NodeView},
    surface_node::SurfaceNode,
};
use lawn_toolkit::base::{
    geometry::{Point, Rect},
    region::Region,
    signal::Signal,
};
use lawn_toolkit::ui::path::Path;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::{Rc, Weak};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct SurfaceId(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct SubSurfaceId(u64);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubSurfaceEntry {
    pub surface: SurfaceId,
    pub position: Point,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum XdgRoleKind {
    Toplevel,
    Popup,
}

/// Cursor and drag-icon roles survive the end of their active use. They may
/// be assigned again only as that same role, just like XDG/subsurface roles.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuxiliaryRoleKind {
    Cursor,
    DragIcon,
}

struct SubSurface {
    surface: Option<SurfaceId>,
    parent: Option<SurfaceId>,
    synchronized: bool,
    managed_status: bool,
}

/// Parent-owned placement as captured by a commit, not surface content. A
/// child surface may outlive its role; the old role can never name its replacement.
enum CapturedPlacement {
    Parent,
    Child { role: SubSurfaceId, position: Point },
}

impl CapturedPlacement {
    fn resolve(
        self,
        parent: SurfaceId,
        roles: &BTreeMap<SubSurfaceId, SubSurface>,
    ) -> Option<SubSurfaceEntry> {
        match self {
            Self::Parent => Some(SubSurfaceEntry {
                surface: parent,
                position: Point::default(),
            }),
            Self::Child { role, position } => {
                let role = roles.get(&role)?;
                if role.parent != Some(parent) {
                    return None;
                }
                Some(SubSurfaceEntry {
                    surface: role.surface?,
                    position,
                })
            }
        }
    }
}

enum Request {
    // Occupies the receiving CU's place while its role state is collected.
    CollectingRoleState,
    Commit {
        state: CommitRequest,
        layout: Vec<CapturedPlacement>,
        role_state: RoleState,
    },
    CommitBehavior {
        role: SubSurfaceId,
        synchronized: bool,
    },
}

struct HeldCommit {
    sequence: u64,
    request: Request,
}

impl HeldCommit {
    fn is_ready(&mut self) -> bool {
        match &mut self.request {
            Request::CollectingRoleState => false,
            Request::Commit { state, .. } => state.is_ready(),
            Request::CommitBehavior { .. } => true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Placement {
    bounds: Rect,
    shown: bool,
}

struct HierarchySurface {
    surface: Surface,
    role: Option<SubSurfaceId>,
    had_subsurface_role: bool,
    xdg_role: Option<XdgRoleKind>,
    had_layer_role: bool,
    had_status_role: bool,
    status_leaf_required: bool,
    layer_role_active: bool,
    auxiliary_role: Option<AuxiliaryRoleKind>,
    auxiliary_users: usize,
    xdg_surface_reserved: bool,
    has_other_role: bool,
    managed_status_slots: BTreeMap<SurfaceId, Point>,
    pending_layout: Vec<SubSurfaceEntry>,
    cached_layout: Vec<SubSurfaceEntry>,
    layout: Vec<SubSurfaceEntry>,
    position: Point,
    moved_ahead_of_content: bool,
    hidden: bool,
    hit_test_region: Region,
    held: VecDeque<HeldCommit>,
    observers: Vec<ObserverEntry>,
    node: Option<NodeRef>,
    detached_node: Option<Node>,
    placement: Placement,
}

impl HierarchySurface {
    fn new(id: SurfaceId, uploads: &PendingSurfaceUploads) -> Self {
        let layout = vec![SubSurfaceEntry {
            surface: id,
            position: Point::default(),
        }];
        Self {
            surface: Surface::indexed(id, uploads),
            role: None,
            had_subsurface_role: false,
            xdg_role: None,
            had_layer_role: false,
            had_status_role: false,
            status_leaf_required: false,
            layer_role_active: false,
            auxiliary_role: None,
            auxiliary_users: 0,
            xdg_surface_reserved: false,
            has_other_role: false,
            managed_status_slots: BTreeMap::new(),
            pending_layout: layout.clone(),
            cached_layout: layout.clone(),
            layout,
            position: Point::default(),
            moved_ahead_of_content: false,
            hidden: false,
            hit_test_region: Region::default(),
            held: VecDeque::new(),
            observers: Vec::new(),
            node: None,
            detached_node: None,
            placement: Placement::default(),
        }
    }
}

/// Native equivalent of Compositor::outputViewsChanged. Receivers get the
/// current hierarchy synchronously without trying to borrow the dispatcher.
pub type OutputViewsObserver = dyn Fn(&SurfaceHierarchy);

/// Owns the compositor's surfaces and protocol-role identities. Only commits
/// through this owner participate in synchronized-group held request ordering.
#[derive(Default)]
pub struct SurfaceHierarchy {
    next_surface: u64,
    next_role: u64,
    commit_sequence: u64,
    // Observers are fail-stop on panic; no catch_unwind recovery is promised.
    // Some while publishing a request and running its observers. Nested
    // drains enqueue surfaces for the same owner, never a second publisher.
    deferred_commit_wakes: Option<BTreeSet<SurfaceId>>,
    next_observer: u64,
    surfaces: BTreeMap<SurfaceId, HierarchySurface>,
    pending_uploads: PendingSurfaceUploads,
    output_scale: OutputScale,
    output_views: Vec<OutputView>,
    output_views_observers: Vec<Weak<OutputViewsObserver>>,
    have_output_views: bool,
    unlit_views: Vec<String>,
    extra_visibility: Option<Rc<dyn Fn(&NodeRef, VisibilityUse) -> bool>>,
    pub repaint_needed: Signal<bool>,
    pub output_visibility_changed: Signal<()>,
    destroying: BTreeMap<SurfaceId, HierarchySurface>,
    roles: BTreeMap<SubSurfaceId, SubSurface>,
    surface_container: Option<NodeRef>,
    input_method_container: Option<NodeRef>,
    placement_index: usize,
    surface_by_node: BTreeMap<DamageId, SurfaceId>,
}

impl SurfaceHierarchy {
    /// Original Compositor optionally receives the scene's surface container.
    /// It is parent-owned by the scene; the compositor retains a weak handle.
    pub fn with_surface_container(container: &NodeView) -> Self {
        let mut result = Self::default();
        result.surface_container = Some(container.reference());
        result
    }

    pub fn surface_container(&self) -> Option<NodeRef> {
        self.surface_container
            .as_ref()
            .filter(|n| n.is_alive())
            .cloned()
    }
    /// The actual input-method layer is provided by the scene owner, not
    /// independently constructed by hit testing.
    pub fn set_input_method_container(&mut self, container: Option<&NodeView>) {
        self.input_method_container = container.map(NodeView::reference);
    }
    pub fn input_method_container(&self) -> Option<NodeRef> {
        self.input_method_container
            .as_ref()
            .filter(|n| n.is_alive())
            .cloned()
    }

    pub fn create_surface(&mut self) -> SurfaceId {
        self.next_surface += 1;
        let id = SurfaceId(self.next_surface);
        self.surfaces
            .insert(id, HierarchySurface::new(id, &self.pending_uploads));
        if let Some(container) = &self.surface_container {
            if let Some(Ok(reference)) =
                container.with(|parent| parent.add_child(SurfaceNode::create("surface")))
            {
                // Cutefish Compositor::createSurfaceNode: 40 px, eight steps.
                let step = (self.placement_index % 8) as i32 * 40;
                self.placement_index = self.placement_index.wrapping_add(1);
                let state = self.surfaces.get_mut(&id).expect("live surface");
                state.position = Point::new(step, step);
                self.surface_by_node.insert(reference.damage_id(), id);
                state.node = Some(reference);
            }
        }
        self.update_scene_geometry(id);
        id
    }

    /// The upload guard outlives the &mut Surface map entry. The actual
    /// renderer consumes guarded SHM or adopts the existing native import.
    pub fn update_surface_texture(
        &mut self,
        id: SurfaceId,
        renderer: &mut dyn crate::render::renderer::TextureUploader,
    ) -> bool {
        let Some(node) = self.surface_node(id) else {
            return false;
        };
        let Some(surface) = self.surface_mut(id) else {
            return false;
        };
        let update = surface.begin_texture_update();
        let outcome = node
            .with(|node| super::texture_upload::apply_texture_update(node, update, renderer))
            .unwrap_or(TextureApplyOutcome::NotAccepted);
        if outcome == TextureApplyOutcome::CopiedStorageAccepted {
            self.pending_uploads.copy_accepted();
        }
        outcome.accepted()
    }

    /// One aggregate for this hierarchy, without attributing shared uploads
    /// or capture work to a particular physical output.
    pub fn texture_upload_work(&self) -> TextureUploadWork {
        self.pending_uploads.work()
    }

    pub fn can_defer_texture_upload(&self, id: SurfaceId) -> bool {
        let Some(state) = self.surfaces.get(&id) else {
            return false;
        };
        state.surface.can_defer_copy()
            && state.node.as_ref().is_some_and(|node| {
                node.with(|node| node.parent().is_some() && !node.is_effectively_visible())
                    .unwrap_or(false)
            })
            && self.is_mapped(id)
    }

    fn should_defer_texture_upload(
        &self,
        id: SurfaceId,
        extra_visibility: Option<&dyn Fn(&NodeRef) -> bool>,
    ) -> bool {
        self.can_defer_texture_upload(id)
            && !self.surface_node(id).as_ref().is_some_and(|node| {
                extra_visibility.is_some_and(|visible| visible(node))
                    || self.visible_extra(node, VisibilityUse::TextureUpload)
            })
    }

    /// Early native direct scanout bypasses renderer preparation. It may
    /// do so only when the original shared upload pass owes no required
    /// copied attachment (and consequently no client buffer release).
    /// This is the same dirty index/deferral policy as the actual upload,
    /// not another visibility model or another output repaint request.
    pub(crate) fn has_required_texture_copy(&self) -> bool {
        self.pending_uploads
            .snapshot()
            .into_iter()
            .any(|id| self.requires_texture_copy(id))
    }

    fn requires_texture_copy(&self, id: SurfaceId) -> bool {
        self.surface(id)
            .is_some_and(Surface::has_pending_copy_claim)
            && !self.should_defer_texture_upload(id, None)
    }

    /// Route a mandatory copy-only wake to an existing lit logical view.
    /// Coverage is deliberately not a deferral rule: a covered attachment
    /// still owes its source copy. Off-output/detached copy debt goes to
    /// the first lit view in source order, not every independent head.
    /// Physical clones of that logical viewport share the same eligibility.
    fn copy_wake_view(&self, id: SurfaceId, viewport: Rect) -> bool {
        // Without a live node the existing uploader cannot execute this
        // debt. Keep it indexed for a later real owner or destruction.
        let Some(node) = self.surface_node(id) else {
            return false;
        };
        if !self.have_output_views {
            // Before topology publication there is no better authority.
            return !viewport.is_empty();
        }
        let mut lit = self
            .output_views
            .iter()
            .filter(|view| !view.bounds.is_empty() && !self.unlit_views.contains(&view.id));
        let Some(first) = lit.next() else {
            return false;
        };
        if let Some(geometry) = node
            .with(|node| node.parent().is_some().then(|| node.absolute_geometry()))
            .flatten()
        {
            let mut intersects_lit = false;
            for view in std::iter::once(first).chain(lit) {
                if geometry.intersects(view.bounds) {
                    intersects_lit = true;
                    if view.bounds == viewport {
                        return true;
                    }
                }
            }
            if intersects_lit {
                return false;
            }
        }
        first.bounds == viewport
    }

    pub(crate) fn has_required_texture_copy_for_view(&self, viewport: Rect) -> bool {
        self.pending_uploads
            .snapshot()
            .into_iter()
            .any(|id| self.requires_texture_copy(id) && self.copy_wake_view(id, viewport))
    }

    /// Settle only copied-buffer release debt admitted for this view;
    /// never promote deferred hidden copies or manufacture a frame token.
    /// Ordinary real prepare continues to update the whole hierarchy.
    pub(crate) fn update_required_texture_copies(
        &mut self,
        viewport: Rect,
        renderer: &mut dyn crate::render::renderer::TextureUploader,
    ) {
        for id in self.pending_uploads.snapshot() {
            self.pending_uploads.examined();
            if self.requires_texture_copy(id) && self.copy_wake_view(id, viewport) {
                self.update_surface_texture(id, renderer);
            }
        }
    }

    /// Original Compositor::updateSurfaceTextures. Only hidden, mapped,
    /// single-client copied storage can be deferred. Optional extra output
    /// visibility (animation/capture) can override deferral. As in the
    /// source short circuit, mandatory uploads need no extra visibility
    /// decision: neither a clean texture nor a non-deferrable attachment
    /// queries those owners.
    pub fn update_surface_textures(
        &mut self,
        renderer: &mut dyn crate::render::renderer::TextureUploader,
        extra_visibility: Option<&dyn Fn(&NodeRef) -> bool>,
    ) {
        // Only applied dirty transactions enter this queue. Do not traverse
        // clean surfaces on each output frame, or remove a hidden deferred
        // copy merely because one output cannot sample it.
        for id in self.pending_uploads.snapshot() {
            self.pending_uploads.examined();
            // Recheck live debt before querying the scene/extra visibility.
            if !self
                .surface(id)
                .is_some_and(Surface::texture_update_pending)
            {
                continue;
            }
            if self.should_defer_texture_upload(id, extra_visibility) {
                if let Some(surface) = self.surface_mut(id) {
                    surface.defer_texture_upload();
                    self.pending_uploads.deferred();
                }
            } else {
                self.update_surface_texture(id, renderer);
            }
        }
    }

    pub fn surface_node(&self, id: SurfaceId) -> Option<NodeRef> {
        self.surfaces
            .get(&id)?
            .node
            .clone()
            .filter(NodeRef::is_alive)
    }

    pub fn surface_for_node(&self, node: &NodeRef) -> Option<SurfaceId> {
        if !node.is_alive() {
            return None;
        }
        self.surface_by_node.get(&node.damage_id()).copied()
    }

    pub fn set_surface_position(&mut self, id: SurfaceId, position: Point) {
        if let Some(state) = self.surfaces.get_mut(&id) {
            state.position = position;
            self.update_scene_geometry(id);
        }
    }

    fn update_scene_geometry(&self, id: SurfaceId) {
        let Some(state) = self.surfaces.get(&id) else {
            return;
        };
        if let Some(node) = &state.node {
            node.with(|node| {
                node.set_geometry(Rect::from_origin_size(
                    state.position,
                    state.surface.content_size(),
                ));
                SurfaceNode::set_opaque(node, state.surface.is_fully_opaque());
                if state.status_leaf_required {
                    SurfaceNode::set_background_blur(node, Default::default());
                    SurfaceNode::set_subsurface_blur(node, Default::default());
                    SurfaceNode::set_content_glass(node, &[], Default::default());
                } else {
                    SurfaceNode::set_background_blur(node, state.surface.scene_background_blur());
                    SurfaceNode::set_subsurface_blur(node, state.surface.scene_subsurface_blur());
                    SurfaceNode::set_content_glass(
                        node,
                        state.surface.content_glass_items(),
                        *state.surface.content_glass(),
                    );
                }
            });
        }
    }

    fn sync_applied_scene(&self, id: SurfaceId) {
        let Some(state) = self.surfaces.get(&id) else {
            return;
        };
        self.update_scene_geometry(id);
        if let Some(node) = &state.node {
            node.with(|node| {
                SurfaceNode::set_texture_mapping(
                    node,
                    state
                        .surface
                        .mapping()
                        .texture_mapping(state.surface.buffer_size()),
                );
                SurfaceNode::set_color_description(node, state.surface.color_description());
                if let Some(surface_node) = node.behavior::<SurfaceNode>() {
                    surface_node
                        .set_presentation_content(state.surface.presentation_content().cloned());
                }
                node.notify_damage(state.surface.current_commit_damage());
            });
        }
    }

    fn take_scene_node(&mut self, id: SurfaceId) -> Option<Node> {
        let state = self.surfaces.get_mut(&id)?;
        let node = state.node.clone()?;
        if let Some(parent) = node.with(NodeView::parent).flatten() {
            parent.with(|parent| parent.remove_child(&node)).flatten()
        } else {
            state.detached_node.take()
        }
    }

    /// Original Surface::reparentNode; keeps the detached native node owned
    /// by the surface when no scene parent is provided.
    pub fn reparent_surface_node(&mut self, id: SurfaceId, parent: Option<&NodeRef>) {
        let Some(reference) = self.surface_node(id) else {
            return;
        };
        if parent.is_some() && reference.with(NodeView::parent).flatten().as_ref() == parent {
            return;
        }
        let mut owner = self.take_scene_node(id);
        if owner.is_none() {
            return;
        }
        if let Some(parent) = parent {
            if let Some(Err(node)) = parent.with(|n| n.add_child(owner.take().expect("node owner")))
            {
                owner = Some(node);
            }
        }
        if let Some(node) = owner {
            if let Some(state) = self.surfaces.get_mut(&id) {
                state.detached_node = Some(node);
            }
        }
    }

    fn detach_scene_node(&mut self, id: SurfaceId) {
        if let Some(node) = self.take_scene_node(id) {
            node.set_visible(false);
            if let Some(state) = self.surfaces.get_mut(&id) {
                state.detached_node = Some(node);
            }
        }
    }

    fn attach_scene_subsurface(&mut self, child: SurfaceId, parent: SurfaceId) {
        let Some(parent_node) = self.surface_node(parent) else {
            return;
        };
        let mut child_owner = self.take_scene_node(child);
        if child_owner.is_none() {
            return;
        }
        // Keep the detached owner if a weak parent expires before attachment.
        if let Some(Err(owner)) =
            parent_node.with(|parent| parent.add_child(child_owner.take().expect("child owner")))
        {
            child_owner = Some(owner);
        }
        if let Some(owner) = child_owner {
            if let Some(state) = self.surfaces.get_mut(&child) {
                state.detached_node = Some(owner);
            }
        }
    }

    fn update_subsurface_stacking(&mut self, id: SurfaceId) {
        let Some(state) = self.surfaces.get(&id) else {
            return;
        };
        let layout = state.layout.clone();
        let parent_node = state.node.clone();
        let order: Vec<_> = layout
            .iter()
            .filter(|e| e.surface != id)
            .filter_map(|e| self.surface_node(e.surface))
            .collect();
        let reorder = parent_node
            .as_ref()
            .and_then(|node| node.with(NodeView::children))
            .is_some_and(|children| children != order);
        let mut below = 0;
        let mut found_parent = false;
        for entry in layout {
            if entry.surface == id {
                found_parent = true;
                continue;
            }
            self.set_surface_position(entry.surface, entry.position);
            // The original Surface::updateSubSurfaceStacking raises in
            // list order (not the generic Node LIS reorder).
            if reorder {
                if let (Some(parent), Some(child)) =
                    (&parent_node, self.surface_node(entry.surface))
                {
                    parent.with(|node| node.raise(&child));
                }
            }
            if !found_parent {
                below += 1;
            }
        }
        if let Some(parent) = parent_node {
            parent.with(|node| node.set_children_below_parent(below));
        }
    }
    pub fn surface(&self, id: SurfaceId) -> Option<&Surface> {
        self.surfaces.get(&id).map(|s| &s.surface)
    }
    /// Set pending requests here; call SurfaceHierarchy::commit, not Surface::commit.
    pub fn surface_mut(&mut self, id: SurfaceId) -> Option<&mut Surface> {
        self.surfaces.get_mut(&id).map(|s| &mut s.surface)
    }
    /// Live registrations are weak; a role owner can destroy itself or
    /// another owner without leaving a dangling observer pointer.
    pub fn add_surface_observer(
        &mut self,
        surface: SurfaceId,
        observer: &Rc<dyn SurfaceObserver>,
    ) -> Option<ObserverId> {
        self.prune_surface_observers(surface);
        let state = self.surfaces.get_mut(&surface)?;
        let weak = Rc::downgrade(observer);
        if let Some(entry) = state
            .observers
            .iter()
            .find(|entry| entry.observer.ptr_eq(&weak))
        {
            return Some(entry.id);
        }
        self.next_observer += 1;
        let id = ObserverId(self.next_observer);
        state.observers.push(ObserverEntry { id, observer: weak });
        Some(id)
    }

    /// May be called by a destroying observer. Held role state is discarded
    /// immediately, even if the acquire fence has not signalled.
    pub fn remove_surface_observer(&mut self, surface: SurfaceId, observer: ObserverId) {
        if let Some(state) = self
            .surfaces
            .get_mut(&surface)
            .or_else(|| self.destroying.get_mut(&surface))
        {
            state.observers.retain(|entry| entry.id != observer);
            for held in &mut state.held {
                if let Request::Commit { role_state, .. } = &mut held.request {
                    role_state.retain(|(owner, _)| *owner != observer);
                }
            }
        }
    }

    fn prune_surface_observers(&mut self, surface: SurfaceId) {
        let stale: Vec<_> = self
            .surfaces
            .get(&surface)
            .or_else(|| self.destroying.get(&surface))
            .map(|state| {
                state
                    .observers
                    .iter()
                    .filter(|entry| entry.observer.strong_count() == 0)
                    .map(|entry| entry.id)
                    .collect()
            })
            .unwrap_or_default();
        for id in stale {
            self.remove_surface_observer(surface, id);
        }
    }

    fn observer_ids(&mut self, surface: SurfaceId) -> Vec<ObserverId> {
        self.prune_surface_observers(surface);
        self.surfaces
            .get(&surface)
            .or_else(|| self.destroying.get(&surface))
            .map(|state| state.observers.iter().map(|entry| entry.id).collect())
            .unwrap_or_default()
    }

    fn observer(
        &self,
        surface: SurfaceId,
        observer: ObserverId,
    ) -> Option<Rc<dyn SurfaceObserver>> {
        self.surfaces
            .get(&surface)
            .or_else(|| self.destroying.get(&surface))?
            .observers
            .iter()
            .find(|entry| entry.id == observer)?
            .observer
            .upgrade()
    }

    pub fn has_surface_observer(&self, surface: SurfaceId, observer: ObserverId) -> bool {
        self.observer(surface, observer).is_some()
    }

    /// The surface is no longer in the live compositor list while this
    /// snapshot remains readable by on_surface_destroying.
    pub fn destroying_surface(&self, id: SurfaceId) -> Option<&Surface> {
        self.destroying.get(&id).map(|state| &state.surface)
    }

    /// Original immediate window metadata: callbacks run synchronously, independently of commits and fences.
    fn change_window_hint(&mut self, id: SurfaceId, update: impl FnOnce(&mut Surface) -> bool) {
        if self.surface_mut(id).is_some_and(update) {
            for observer in self.observer_ids(id) {
                if !self.surfaces.contains_key(&id) {
                    return;
                }
                if let Some(observer) = self.observer(id, observer) {
                    observer.on_surface_window_hints_changed(self, id);
                }
            }
        }
    }
    pub fn set_skip_taskbar(&mut self, id: SurfaceId, value: bool) {
        self.change_window_hint(id, |surface| surface.set_skip_taskbar(value));
    }
    pub fn set_level(&mut self, id: SurfaceId, value: WindowLevel) {
        self.change_window_hint(id, |surface| surface.set_level(value));
    }
    pub fn set_body_shape(&mut self, id: SurfaceId, value: Path) {
        self.change_window_hint(id, |surface| surface.set_body_shape(value));
    }
    pub fn set_casts_shadow(&mut self, id: SurfaceId, value: bool) {
        self.change_window_hint(id, |surface| surface.set_casts_shadow(value));
    }
    pub fn set_shadow_opacity(&mut self, id: SurfaceId, value: f32) {
        self.change_window_hint(id, |surface| surface.set_shadow_opacity(value));
    }
    pub fn set_opacity(&mut self, id: SurfaceId, value: f32) {
        self.change_window_hint(id, |surface| surface.set_opacity(value));
    }
    pub fn set_always_on_top(&mut self, id: SurfaceId, value: bool) {
        self.set_level(
            id,
            if value {
                WindowLevel::Floating
            } else {
                WindowLevel::Normal
            },
        );
    }
    pub fn set_fullscreen_bars(&mut self, id: SurfaceId, height: Option<i32>, push: bool) {
        if self
            .surface_mut(id)
            .is_some_and(|surface| surface.set_fullscreen_bars(height, push))
        {
            for observer in self.observer_ids(id) {
                if !self.surfaces.contains_key(&id) {
                    return;
                }
                if let Some(observer) = self.observer(id, observer) {
                    observer.on_surface_fullscreen_bars_changed(self, id);
                }
            }
        }
    }

    fn change_menu(&mut self, id: SurfaceId, update: impl FnOnce(&mut Surface) -> bool) {
        if self.surface_mut(id).is_some_and(update) {
            for observer in self.observer_ids(id) {
                if !self.surfaces.contains_key(&id) {
                    return;
                }
                if let Some(observer) = self.observer(id, observer) {
                    observer.on_surface_menu_changed(self, id);
                }
            }
        }
    }
    pub fn set_menu_address(&mut self, id: SurfaceId, source: u64, address: MenuAddress) {
        self.change_menu(id, |surface| surface.set_menu_address(source, address));
    }
    pub fn remove_menu_source(&mut self, id: SurfaceId, source: u64) {
        self.change_menu(id, |surface| surface.remove_menu_source(source));
    }
    pub fn set_gtk_menu_address(&mut self, id: SurfaceId, address: GtkMenuAddress) {
        self.change_menu(id, |surface| surface.set_gtk_menu_address(address));
    }
    pub fn set_main_menu(&mut self, id: SurfaceId, menu: Option<Rc<dyn MenuModel>>) {
        self.change_menu(id, |surface| surface.set_main_menu(menu));
    }
    pub fn set_dock_menu(&mut self, id: SurfaceId, menu: Option<Rc<dyn MenuModel>>) {
        self.change_menu(id, |surface| surface.set_dock_menu(menu));
    }

    pub fn output_scale(&self) -> OutputScale {
        self.output_scale
    }
    pub fn observe_output_views(&mut self, observer: &Rc<OutputViewsObserver>) {
        self.output_views_observers
            .retain(|weak| weak.strong_count() != 0);
        let weak = Rc::downgrade(observer);
        if !self
            .output_views_observers
            .iter()
            .any(|existing| existing.ptr_eq(&weak))
        {
            self.output_views_observers.push(weak);
        }
    }
    pub fn output_views(&self) -> &[OutputView] {
        &self.output_views
    }
    pub(crate) fn lit_output_views(&self) -> impl Iterator<Item = &OutputView> {
        self.output_views
            .iter()
            .filter(|view| !self.unlit_views.contains(&view.id))
    }
    pub fn have_output_views(&self) -> bool {
        self.have_output_views
    }
    /// Return whether the actual source view state changed, allowing the
    /// top-level output host to issue its visibility/repaint notifications.
    pub fn set_output_scale(&mut self, scale: OutputScale) -> bool {
        if self.output_scale == scale {
            return false;
        }
        self.output_scale = scale;
        self.refresh_output_scales();
        self.schedule_repaint(false);
        true
    }
    pub fn set_output_views(&mut self, views: Vec<OutputView>) -> bool {
        self.have_output_views = true;
        if self.output_views == views {
            return false;
        }
        self.output_views = views;
        // Source emits outputViewsChanged before per-surface scale updates.
        self.output_views_observers
            .retain(|weak| weak.strong_count() != 0);
        for weak in self.output_views_observers.clone() {
            if let Some(observer) = weak.upgrade() {
                observer(self);
            }
        }
        self.output_visibility_changed.emit(());
        self.refresh_output_scales();
        self.schedule_repaint(false);
        true
    }
    pub fn preferred_scale_for(&self, surface: Option<SurfaceId>) -> u32 {
        let geometry = surface
            .and_then(|id| self.surface_node(id))
            .and_then(|node| node.with(NodeView::absolute_geometry));
        preferred_scale_for(geometry, &self.output_views, self.output_scale)
    }
    pub fn refresh_output_scales(&mut self) {
        let ids: Vec<_> = self.surfaces.keys().copied().collect();
        for id in ids {
            self.notify_output_scale_changed(id);
        }
    }

    pub fn notify_output_scale_changed(&mut self, id: SurfaceId) {
        for observer in self.observer_ids(id) {
            if !self.surfaces.contains_key(&id) {
                return;
            }
            if let Some(observer) = self.observer(id, observer) {
                observer.on_scale_factor_changed(self, id);
            }
        }
    }

    pub fn parent_surface(&self, id: SurfaceId) -> Option<SurfaceId> {
        self.surfaces
            .get(&id)?
            .role
            .and_then(|id| self.roles.get(&id)?.parent)
    }
    pub fn role_surface(&self, id: SubSurfaceId) -> Option<SurfaceId> {
        self.roles.get(&id)?.surface
    }
    pub fn role_parent(&self, id: SubSurfaceId) -> Option<SurfaceId> {
        self.roles.get(&id)?.parent
    }
    pub fn has_role(&self, id: SurfaceId) -> bool {
        self.surfaces.get(&id).is_some_and(|s| {
            s.role.is_some()
                || s.has_other_role
                || s.had_subsurface_role
                || s.xdg_role.is_some()
                || s.had_layer_role
                || s.had_status_role
                || s.auxiliary_role.is_some()
                || s.xdg_surface_reserved
        })
    }
    pub fn reserve_xdg_surface(&mut self, id: SurfaceId) -> bool {
        if self.has_role(id) {
            return false;
        }
        let Some(s) = self.surfaces.get_mut(&id) else {
            return false;
        };
        s.xdg_surface_reserved = true;
        true
    }
    pub fn release_xdg_surface(&mut self, id: SurfaceId) {
        if let Some(s) = self.surfaces.get_mut(&id) {
            s.xdg_surface_reserved = false;
        }
    }
    /// The category survives destruction of its role-specific protocol object.
    pub fn claim_xdg_role(&mut self, id: SurfaceId, kind: XdgRoleKind) -> bool {
        let Some(s) = self.surfaces.get_mut(&id) else {
            return false;
        };
        if s.had_subsurface_role
            || s.had_status_role
            || s.had_layer_role
            || s.auxiliary_role.is_some()
            || s.has_other_role
            || s.xdg_role.is_some_and(|old| old != kind)
        {
            return false;
        }
        s.xdg_role = Some(kind);
        s.has_other_role = true;
        true
    }
    /// Layer-shell has its own permanent role category, never an XDG role.
    pub fn claim_layer_role(&mut self, id: SurfaceId) -> bool {
        let Some(s) = self.surfaces.get_mut(&id) else {
            return false;
        };
        if s.had_subsurface_role
            || s.had_status_role
            || s.xdg_role.is_some()
            || s.xdg_surface_reserved
            || s.auxiliary_role.is_some()
            || s.has_other_role
            || s.layer_role_active
        {
            return false;
        }
        s.had_layer_role = true;
        s.layer_role_active = true;
        s.has_other_role = true;
        true
    }
    pub fn release_layer_role(&mut self, id: SurfaceId) {
        if let Some(s) = self.surfaces.get_mut(&id) {
            if s.layer_role_active {
                s.layer_role_active = false;
                s.has_other_role = false;
            }
        }
    }
    pub fn can_assign_auxiliary_role(&self, id: SurfaceId, kind: AuxiliaryRoleKind) -> bool {
        self.surfaces
            .get(&id)
            .is_some_and(|s| match s.auxiliary_role {
                Some(existing) => {
                    existing == kind
                        && (kind == AuxiliaryRoleKind::Cursor || s.auxiliary_users == 0)
                }
                None => !self.has_role(id),
            })
    }
    pub fn assign_auxiliary_role(&mut self, id: SurfaceId, kind: AuxiliaryRoleKind) -> bool {
        if !self.can_assign_auxiliary_role(id, kind) {
            return false;
        }
        let s = self.surfaces.get_mut(&id).expect("live surface");
        s.auxiliary_role = Some(kind);
        s.auxiliary_users += 1;
        s.has_other_role = true;
        true
    }
    /// Return true only when the final active user detached. The permanent
    /// role remains; another pointer may still be using this cursor surface.
    pub fn release_auxiliary_role(&mut self, id: SurfaceId, kind: AuxiliaryRoleKind) -> bool {
        let Some(s) = self.surfaces.get_mut(&id) else {
            return false;
        };
        if s.auxiliary_role != Some(kind) || s.auxiliary_users == 0 {
            return false;
        }
        s.auxiliary_users -= 1;
        if s.auxiliary_users != 0 {
            return false;
        }
        s.has_other_role = false;
        true
    }
    pub fn auxiliary_role_active(&self, id: SurfaceId, kind: AuxiliaryRoleKind) -> bool {
        self.surfaces
            .get(&id)
            .is_some_and(|s| s.auxiliary_role == Some(kind) && s.auxiliary_users != 0)
    }
    pub fn set_has_other_role(&mut self, id: SurfaceId, value: bool) {
        if let Some(s) = self.surfaces.get_mut(&id) {
            s.has_other_role = value;
        }
    }
    /// A status role cannot later be re-used as a client-created subsurface.
    pub fn claim_status_role(&mut self, id: SurfaceId) -> bool {
        if self.has_role(id) {
            return false;
        }
        let Some(surface) = self.surfaces.get_mut(&id) else {
            return false;
        };
        surface.had_status_role = true;
        self.detach_scene_node(id);
        self.update_mapping(id);
        true
    }

    pub fn create_subsurface(
        &mut self,
        child: SurfaceId,
        parent: SurfaceId,
    ) -> Option<SubSurfaceId> {
        self.create_subsurface_inner(child, parent, false, false)
    }

    /// Only the compositor owns this internal cross-client association. A
    /// simple external slot is a bounded leaf; arbitrary subtrees remain
    /// unsupported there until scene-wide clipping is available.
    pub(crate) fn create_status_subsurface(
        &mut self,
        child: SurfaceId,
        parent: SurfaceId,
        managed: bool,
    ) -> Option<SubSurfaceId> {
        if !self.surfaces.get(&child).is_some_and(|s| s.had_status_role) {
            return None;
        }
        if managed {
            let state = self.surfaces.get_mut(&child)?;
            if state.pending_layout.len() != 1
                || state.layout.len() != 1
                || state.cached_layout.len() != 1
            {
                return None;
            }
            state.status_leaf_required = true;
        }
        self.create_subsurface_inner(child, parent, true, managed)
    }

    fn create_subsurface_inner(
        &mut self,
        child: SurfaceId,
        parent: SurfaceId,
        status: bool,
        managed: bool,
    ) -> Option<SubSurfaceId> {
        if !self.surfaces.contains_key(&child)
            || !self
                .surfaces
                .get(&parent)
                .is_some_and(|s| !s.status_leaf_required)
            || self.surfaces.get(&child).is_some_and(|s| {
                s.role.is_some()
                    || s.has_other_role
                    || s.xdg_role.is_some()
                    || s.had_layer_role
                    || (s.had_status_role && !status)
                    || s.auxiliary_role.is_some()
                    || s.xdg_surface_reserved
            })
        {
            return None;
        }
        let mut ancestor = Some(parent);
        while let Some(a) = ancestor {
            if a == child {
                return None;
            }
            ancestor = self.parent_surface(a);
        }
        self.next_role += 1;
        let id = SubSurfaceId(self.next_role);
        self.roles.insert(
            id,
            SubSurface {
                surface: Some(child),
                parent: Some(parent),
                synchronized: !managed,
                managed_status: managed,
            },
        );
        let s = self.surfaces.get_mut(&child).expect("live child");
        s.role = Some(id);
        if !status {
            s.had_subsurface_role = true;
        }
        s.position = Point::default();
        let entry = SubSurfaceEntry {
            surface: child,
            position: Point::default(),
        };
        let p = self.surfaces.get_mut(&parent).expect("live parent");
        p.pending_layout.push(entry);
        // Creation is pending parent state; a child commit alone cannot publish it.
        self.detach_scene_node(child);
        self.update_mapping(child);
        Some(id)
    }

    fn remove_child(&mut self, parent: SurfaceId, child: SurfaceId) {
        if let Some(p) = self.surfaces.get_mut(&parent) {
            p.managed_status_slots.remove(&child);
            p.pending_layout.retain(|e| e.surface != child);
            p.cached_layout.retain(|e| e.surface != child);
            p.layout.retain(|e| e.surface != child);
        }
        self.detach_scene_node(child);
        self.update_subsurface_stacking(parent);
        self.update_hit_regions(self.root_surface(parent));
        self.schedule_repaint(false);
    }

    pub fn destroy_subsurface(&mut self, id: SubSurfaceId) {
        let Some(role) = self.roles.remove(&id) else {
            return;
        };
        if let Some(child) = role.surface {
            if let Some(parent) = role.parent {
                self.remove_child(parent, child);
            }
            if let Some(s) = self.surfaces.get_mut(&child) {
                s.role = None;
            }
            self.update_mapping(child);
        }
        // The original posts a wake for both now-independent trees. The
        // caller runs apply_ready_commits on the compositor event loop.
    }

    pub fn destroy_surface(&mut self, id: SurfaceId) {
        let Some(mut state) = self.surfaces.remove(&id) else {
            return;
        };
        state.surface.retire_texture_upload();
        // Out of the compositor's live list before any callback. Membership
        // stays available until destruction observers have run.
        if let Some(node) = &state.node {
            self.surface_by_node.remove(&node.damage_id());
        }
        self.destroying.insert(id, state);
        for observer in self.observer_ids(id) {
            if let Some(observer) = self.observer(id, observer) {
                observer.on_surface_destroying(self, id);
            }
        }
        let Some(mut state) = self.destroying.remove(&id) else {
            return;
        };
        let own_role = state.role;
        let children: Vec<_> = state
            .pending_layout
            .iter()
            .filter(|entry| entry.surface != id)
            .map(|entry| entry.surface)
            .collect();
        if let Some(role_id) = own_role {
            if let Some(parent) = self.role_parent(role_id) {
                self.remove_child(parent, id);
            }
            // A destroying observer may itself have removed the role.
            if let Some(role) = self.roles.get_mut(&role_id) {
                role.surface = None;
                role.parent = None;
            }
        }
        for child in children {
            let mut was_child = false;
            if let Some(role_id) = self.surfaces.get(&child).and_then(|s| s.role) {
                if let Some(role) = self.roles.get_mut(&role_id) {
                    if role.parent == Some(id) {
                        role.parent = None;
                        was_child = true;
                    }
                }
            }
            // An observer may have detached and reparented this child while
            // the old parent was being destroyed. Never detach the new role.
            let still_owned = state.node.as_ref().is_some_and(|parent| {
                self.surface_node(child)
                    .and_then(|node| node.with(NodeView::parent).flatten())
                    .as_ref()
                    == Some(parent)
            });
            if was_child || still_owned {
                self.detach_scene_node(child);
                self.update_mapping(child);
            }
        }
        // Dropping the held requests cancels outstanding fences, buffer
        // claims, releases and callbacks with the existing guards.
        state.held.clear();
        // Surface's destructor cancels pending releases before removing its
        // scene node. The parent retains the attached node through this drop.
        let node = state.node.clone();
        drop(state);
        if let Some(node) = &node {
            if let Some(parent) = node.with(NodeView::parent).flatten() {
                parent.with(|parent| parent.remove_child(node));
            }
        }
        self.schedule_repaint(false);
    }

    pub fn set_position(&mut self, role: SubSurfaceId, position: Point) {
        let Some(r) = self.roles.get(&role) else {
            return;
        };
        if let (Some(parent), Some(child)) = (r.parent, r.surface) {
            if let Some(entry) = self
                .surfaces
                .get_mut(&parent)
                .and_then(|s| s.pending_layout.iter_mut().find(|e| e.surface == child))
            {
                entry.position = position;
            }
        }
    }
    /// Apply compositor slot placement independently of client wl_surface.commit.
    /// All three layouts agree, and held parent snapshots preserve this slot.
    pub(crate) fn apply_status_slot(&mut self, role: SubSurfaceId, position: Point) -> bool {
        let Some((parent, child)) = self
            .roles
            .get(&role)
            .filter(|r| r.managed_status)
            .and_then(|r| r.parent.zip(r.surface))
        else {
            return false;
        };
        let entry = SubSurfaceEntry {
            surface: child,
            position,
        };
        let Some(p) = self.surfaces.get_mut(&parent) else {
            return false;
        };
        if p.managed_status_slots.insert(child, position) == Some(position) {
            return true;
        }
        let attach = !p.layout.iter().any(|e| e.surface == child);
        for layout in [&mut p.pending_layout, &mut p.cached_layout, &mut p.layout] {
            if let Some(existing) = layout.iter_mut().find(|e| e.surface == child) {
                *existing = entry;
            } else {
                layout.push(entry);
            }
        }
        if attach {
            self.attach_scene_subsurface(child, parent);
        }
        self.update_subsurface_stacking(parent);
        self.update_scene_geometry(child);
        self.update_hit_regions(self.root_surface(parent));
        self.update_mapping(child);
        self.schedule_repaint(false);
        true
    }
    pub fn position(&self, id: SurfaceId) -> Option<Point> {
        self.surfaces.get(&id).map(|s| s.position)
    }
    pub fn moved_ahead_of_content(&self, id: SurfaceId) -> bool {
        self.surfaces
            .get(&id)
            .is_some_and(|s| s.moved_ahead_of_content)
    }
    pub fn place_above(&mut self, role: SubSurfaceId, reference: SurfaceId) -> bool {
        self.place(role, reference, true)
    }
    pub fn place_below(&mut self, role: SubSurfaceId, reference: SurfaceId) -> bool {
        self.place(role, reference, false)
    }
    fn place(&mut self, role: SubSurfaceId, reference: SurfaceId, above: bool) -> bool {
        let Some(r) = self.roles.get(&role) else {
            return true;
        };
        let (Some(parent), Some(child)) = (r.parent, r.surface) else {
            return true;
        };
        if child == reference {
            return false;
        }
        let Some(parent_state) = self.surfaces.get_mut(&parent) else {
            return true;
        };
        let list = &mut parent_state.pending_layout;
        let Some(index) = list.iter().position(|e| e.surface == child) else {
            return false;
        };
        if !list.iter().any(|e| e.surface == reference) {
            return false;
        }
        let entry = list.remove(index);
        let reference = list
            .iter()
            .position(|e| e.surface == reference)
            .expect("reference remains");
        list.insert(reference + usize::from(above), entry);
        true
    }

    pub fn is_synchronized(&self, id: SurfaceId) -> bool {
        let Some(role) = self
            .surfaces
            .get(&id)
            .and_then(|s| s.role)
            .and_then(|r| self.roles.get(&r))
        else {
            return false;
        };
        role.synchronized || role.parent.is_some_and(|p| self.is_synchronized(p))
    }

    pub fn is_mapped(&self, id: SurfaceId) -> bool {
        let Some(s) = self.surfaces.get(&id) else {
            return false;
        };
        if !s.surface.has_contents() {
            return false;
        }
        !(s.had_subsurface_role || s.had_status_role)
            || self.parent_surface(id).is_some_and(|p| {
                self.surfaces
                    .get(&p)
                    .is_some_and(|parent| parent.layout.iter().any(|e| e.surface == id))
                    && self.is_mapped(p)
            })
    }

    pub fn effectively_visible(&self, id: SurfaceId) -> bool {
        let Some(s) = self.surfaces.get(&id) else {
            return false;
        };
        if self.surface_container.is_some() {
            return self.is_mapped(id)
                && s.node
                    .as_ref()
                    .and_then(|node| node.with(NodeView::is_effectively_visible))
                    .unwrap_or(false);
        }
        self.is_mapped(id)
            && !s.hidden
            && self
                .parent_surface(id)
                .is_none_or(|p| self.effectively_visible(p))
    }

    pub fn is_hidden(&self, id: SurfaceId) -> bool {
        self.surfaces.get(&id).is_some_and(|s| s.hidden)
    }

    pub fn set_hidden(&mut self, id: SurfaceId, hidden: bool) {
        let Some(s) = self.surfaces.get_mut(&id) else {
            return;
        };
        if s.hidden == hidden {
            return;
        }
        s.hidden = hidden;
        self.update_mapping(id);
        self.schedule_repaint(false);
    }

    fn update_mapping(&mut self, id: SurfaceId) {
        let mapped = self.is_mapped(id);
        if let Some(s) = self.surfaces.get(&id) {
            if let Some(node) = &s.node {
                node.with(|node| {
                    node.set_visible(mapped && !s.hidden);
                    if let Some(behavior) = node.behavior::<SurfaceNode>() {
                        behavior.set_hidden_with_window(mapped && s.hidden);
                        if !node.is_effectively_visible() {
                            behavior.set_presentation_content(None);
                        }
                    }
                });
            }
        }
        let visible = self.effectively_visible(id);
        let Some(s) = self.surfaces.get_mut(&id) else {
            return;
        };
        s.surface.presentation_visibility_changed(visible);
        let children: Vec<_> = s
            .pending_layout
            .iter()
            .filter(|e| e.surface != id)
            .map(|e| e.surface)
            .collect();
        for child in children {
            self.update_mapping(child);
        }
    }

    fn root_surface(&self, id: SurfaceId) -> SurfaceId {
        let mut root = id;
        while let Some(parent) = self.parent_surface(root) {
            root = parent;
        }
        root
    }

    fn synchronized_group(&self, mut id: SurfaceId) -> SurfaceId {
        while self.is_synchronized(id) {
            let Some(parent) = self.parent_surface(id) else {
                break;
            };
            id = parent;
        }
        id
    }

    /// Traverse only this surface tree; unrelated windows do not contribute
    /// to each other's readiness scans.
    fn collect_group_heads(
        &self,
        id: SurfaceId,
        groups: &mut BTreeMap<SurfaceId, (u64, SurfaceId)>,
    ) {
        let Some(surface) = self.surfaces.get(&id) else {
            return;
        };
        if let Some(head) = surface.held.front() {
            let group = self.synchronized_group(id);
            let old = groups.entry(group).or_insert((head.sequence, id));
            if head.sequence < old.0 {
                *old = (head.sequence, id);
            }
        }
        for child in surface
            .pending_layout
            .iter()
            .filter(|entry| entry.surface != id)
        {
            self.collect_group_heads(child.surface, groups);
        }
    }

    pub(super) fn has_held_commits(&self) -> bool {
        self.surfaces.values().any(|s| !s.held.is_empty())
    }

    pub(super) fn pending_fences(
        &self,
    ) -> impl Iterator<Item = (u64, std::os::fd::BorrowedFd<'_>)> {
        self.surfaces
            .values()
            .flat_map(|surface| surface.held.iter())
            .flat_map(|held| {
                let state = match &held.request {
                    Request::Commit { state, .. } => Some(state),
                    Request::CollectingRoleState | Request::CommitBehavior { .. } => None,
                };
                state
                    .into_iter()
                    .flat_map(move |state| state.fences().map(move |fd| (held.sequence, fd)))
            })
    }

    pub fn held_commit_count(&self, id: SurfaceId) -> usize {
        self.surfaces.get(&id).map_or(0, |s| s.held.len())
    }

    pub fn commit(&mut self, id: SurfaceId) {
        let Some(s) = self.surfaces.get_mut(&id) else {
            return;
        };
        // Snapshot state and sequence before external observers, as in the
        // original request. No mutable map entry is held during callbacks.
        let state = s.surface.take_commit_request(true);
        let layout = self.surfaces[&id]
            .pending_layout
            .iter()
            .filter_map(|entry| {
                if entry.surface == id {
                    Some(CapturedPlacement::Parent)
                } else {
                    Some(CapturedPlacement::Child {
                        role: self.surfaces.get(&entry.surface)?.role?,
                        position: entry.position,
                    })
                }
            })
            .collect();
        // Reserve before external code can commit a newer CU. Merely sorting
        // the queue afterwards is too late if nested dispatch already ran.
        let sequence = self.enqueue(id, Request::CollectingRoleState);
        let facts = state.facts(id);
        let observers = self.observer_ids(id);
        let mut role_state: RoleState = observers
            .iter()
            .filter_map(|&observer| {
                let owner = self.observer(id, observer)?;
                Some((observer, owner.capture_role_state(facts)?))
            })
            .collect();
        for observer in observers {
            if !self.surfaces.contains_key(&id) {
                break;
            }
            if let Some(owner) = self.observer(id, observer) {
                owner.on_surface_commit_requested(self, facts);
            }
        }
        if !self.surfaces.contains_key(&id) {
            // Its queue vanished during collection. Detached live children
            // may now own requests which attempted to drain the old root.
            drop(state);
            drop(role_state);
            self.apply_ready_commits();
            return;
        }
        role_state.retain(|(owner, _)| self.has_surface_observer(id, *owner));
        let held = &mut self.surfaces.get_mut(&id).expect("live surface").held;
        let index = held.partition_point(|entry| entry.sequence < sequence);
        debug_assert_eq!(held[index].sequence, sequence);
        debug_assert!(matches!(held[index].request, Request::CollectingRoleState));
        if state.wait_failed {
            held.remove(index);
            // Retire this request's claims before admitting its successor.
            drop(state);
            drop(role_state);
        } else {
            held[index].request = Request::Commit {
                state,
                layout,
                role_state,
            };
        }
        self.apply_ready_root(id);
    }

    fn enqueue(&mut self, id: SurfaceId, request: Request) -> u64 {
        self.commit_sequence += 1;
        let sequence = self.commit_sequence;
        self.surfaces
            .get_mut(&id)
            .expect("live surface")
            .held
            .push_back(HeldCommit { sequence, request });
        sequence
    }

    fn notify_commit(&mut self, id: SurfaceId, mut role_state: RoleState) {
        for observer in self.observer_ids(id) {
            if !self.surfaces.contains_key(&id) {
                return;
            }
            if self.observer(id, observer).is_none() {
                continue;
            }
            if let Some(index) = role_state.iter().position(|(owner, _)| *owner == observer) {
                let (_, install) = role_state.remove(index);
                install(self, id);
            }
            if !self.surfaces.contains_key(&id) {
                return;
            }
            if let Some(owner) = self.observer(id, observer) {
                owner.on_surface_commit(self, id);
            }
        }
    }

    pub fn set_commit_behavior(&mut self, id: SubSurfaceId, synchronized: bool) {
        let Some(child) = self.role_surface(id) else {
            if let Some(r) = self.roles.get_mut(&id) {
                r.synchronized = synchronized;
            }
            return;
        };
        let group = self.synchronized_group(child);
        let mut groups = BTreeMap::new();
        self.collect_group_heads(group, &mut groups);
        let already_waiting = groups.contains_key(&group);
        self.enqueue(
            child,
            Request::CommitBehavior {
                role: id,
                synchronized,
            },
        );
        if !already_waiting {
            self.apply_ready_root(child);
        }
    }

    fn apply_commit_behavior(&mut self, id: SubSurfaceId, synchronized: bool) {
        let Some(r) = self.roles.get_mut(&id) else {
            return;
        };
        r.synchronized = synchronized;
        if let Some(child) = r.surface {
            if !self.is_synchronized(child) {
                self.commit_desynchronized(child);
            }
        }
    }

    pub fn apply_ready_commits(&mut self) {
        // No tree stalls an unrelated surface. Detached children now have
        // their own roots, even if their old parent still holds a fence.
        let roots: Vec<_> = self
            .surfaces
            .keys()
            .copied()
            .filter(|id| self.parent_surface(*id).is_none())
            .collect();
        for root in roots {
            self.apply_ready_root(root);
        }
    }

    fn apply_ready_root(&mut self, surface: SurfaceId) {
        if let Some(roots) = &mut self.deferred_commit_wakes {
            roots.insert(surface);
            return;
        }
        self.deferred_commit_wakes = Some(BTreeSet::new());
        let mut next = Some(surface);
        while let Some(surface) = next {
            // A callback may have reparented or destroyed the requesting
            // surface since it queued this wake. Resolve its root now.
            if self.surfaces.contains_key(&surface) {
                self.drain_ready_root(self.root_surface(surface));
            }
            next = self
                .deferred_commit_wakes
                .as_mut()
                .expect("active drain")
                .pop_first();
        }
        self.deferred_commit_wakes = None;
    }

    fn drain_ready_root(&mut self, anchor: SurfaceId) {
        while self.surfaces.contains_key(&anchor) {
            // Even the old root can become a child during an observer hook.
            let root = self.root_surface(anchor);
            // One ordered queue per synchronized group, not per entire window tree.
            let mut groups = BTreeMap::new();
            self.collect_group_heads(root, &mut groups);
            let mut candidates: Vec<_> = groups.into_values().collect();
            candidates.sort_unstable();
            let Some(id) = candidates.into_iter().map(|(_, id)| id).find(|id| {
                self.surfaces
                    .get_mut(id)
                    .and_then(|s| s.held.front_mut())
                    .is_some_and(HeldCommit::is_ready)
            }) else {
                break;
            };
            let s = self.surfaces.get_mut(&id).expect("live surface");
            let request = s.held.pop_front().expect("ready").request;
            match request {
                Request::CollectingRoleState => unreachable!("unpublished request cannot be ready"),
                Request::CommitBehavior { role, synchronized } => {
                    self.apply_commit_behavior(role, synchronized)
                }
                Request::Commit {
                    mut state,
                    layout,
                    role_state,
                } => {
                    if state.wait_failed {
                        // A failed dependency cancels this commit rather than
                        // silently applying unproven content or blocking forever.
                        continue;
                    }
                    let mut layout: Vec<_> = layout
                        .into_iter()
                        .filter_map(|entry| entry.resolve(id, &self.roles))
                        .collect();
                    // A parent snapshot cannot rewind or remove compositor-owned
                    // slot placements that happened after its commit request.
                    if !s.managed_status_slots.is_empty() {
                        layout.retain(|e| !s.managed_status_slots.contains_key(&e.surface));
                        layout.extend(
                            s.managed_status_slots
                                .iter()
                                .map(|(&surface, &position)| SubSurfaceEntry { surface, position }),
                        );
                    }
                    // Newly created roles are not retroactive additions to a held commit.
                    s.cached_layout = layout;
                    s.surface.apply_commit(&mut state);
                    if !self.is_synchronized(id) {
                        self.commit_desynchronized(id);
                    }
                    self.notify_commit(id, role_state);
                }
            }
        }
    }

    fn commit_desynchronized(&mut self, id: SurfaceId) {
        let mut repaint = false;
        self.commit_surface_hierarchy(id, false, &mut repaint);
        let mut ancestor = self.parent_surface(id);
        while let Some(parent) = ancestor {
            self.update_hit_region(parent);
            ancestor = self.parent_surface(parent);
        }
        // A ready desynchronized transaction (including its synchronized
        // descendants) has one repaint obligation, not one per traversed
        // surface. Independent observer actions still schedule separately.
        if repaint {
            self.schedule_repaint(false);
        }
    }
    fn commit_surface_hierarchy(
        &mut self,
        id: SurfaceId,
        mut synchronized: bool,
        repaint: &mut bool,
    ) {
        let Some(surface) = self.surfaces.get(&id) else {
            return;
        };
        // Removing the last visible buffer damages the previous display
        // even though the resulting surface is no longer visible. Keep
        // that before-state until the mapping transaction has completed.
        let was_visible = self.effectively_visible(id);
        let mut applied = false;
        if surface.surface.needs_commit_surface() && (synchronized || !self.is_synchronized(id)) {
            for observer in self.observer_ids(id) {
                if !self.surfaces.contains_key(&id) {
                    return;
                }
                if let Some(owner) = self.observer(id, observer) {
                    if !owner.on_surface_state_applying(self, id) {
                        return;
                    }
                }
            }
            if !self.surfaces.contains_key(&id) {
                return;
            }
            synchronized = true;
            let (old, new, colors_changed) = {
                let s = self.surfaces.get_mut(&id).expect("live surface");
                let attaching = s.surface.cached_attachment_pending();
                if attaching {
                    s.moved_ahead_of_content = false;
                }
                let previous_color = s.surface.color_description();
                s.surface.apply_cached_state();
                if attaching {
                    if let Some(node) = &s.node {
                        node.with(|node| {
                            if let Some(surface_node) = node.behavior::<SurfaceNode>() {
                                surface_node.commit_buffer(s.surface.buffer());
                            }
                        });
                    }
                }
                let colors_changed = previous_color != s.surface.color_description();
                let old = std::mem::replace(&mut s.layout, s.cached_layout.clone());
                (old, s.layout.clone(), colors_changed)
            };
            // The state was actually applied. Preserve its old visible
            // obligation before later observers may remove this subtree.
            // The inherited synchronization flag only authorizes latching;
            // it cannot create repaint demand for an unchanged descendant.
            applied = true;
            *repaint |= was_visible;
            for entry in &new {
                if entry.surface == id {
                    continue;
                }
                if !old.iter().any(|previous| previous.surface == entry.surface) {
                    self.attach_scene_subsurface(entry.surface, id);
                }
                let ahead = !self.is_synchronized(entry.surface)
                    && old
                        .iter()
                        .find(|e| e.surface == entry.surface)
                        .is_some_and(|e| e.position != entry.position);
                if let Some(child) = self.surfaces.get_mut(&entry.surface) {
                    if ahead {
                        child.moved_ahead_of_content = true;
                    }
                    child.position = entry.position;
                }
            }
            self.update_subsurface_stacking(id);
            self.sync_applied_scene(id);
            if colors_changed {
                for observer in self.observer_ids(id) {
                    if !self.surfaces.contains_key(&id) {
                        return;
                    }
                    if let Some(owner) = self.observer(id, observer) {
                        owner.on_surface_color_description_changed(self, id);
                    }
                }
            }
        }
        let Some(surface) = self.surfaces.get(&id) else {
            return;
        };
        let children: Vec<_> = surface
            .layout
            .iter()
            .filter(|e| e.surface != id)
            .map(|e| e.surface)
            .collect();
        for child in children {
            self.commit_surface_hierarchy(child, synchronized, repaint);
            if !self.surfaces.contains_key(&id) {
                return;
            }
        }
        self.update_hit_region(id);
        self.update_mapping(id);
        // Newly visible state may require frame pacing. Hidden-to-hidden
        // stays idle, and removal of a formerly visible attachment was
        // already included before callbacks could change its lifetime.
        *repaint |= applied && self.effectively_visible(id);
    }

    pub fn sub_surface_stack(&self, id: SurfaceId) -> Option<&[SubSurfaceEntry]> {
        self.surfaces.get(&id).map(|s| s.layout.as_slice())
    }
    pub fn hit_test_region(&self, id: SurfaceId) -> Option<&Region> {
        self.surfaces.get(&id).map(|s| &s.hit_test_region)
    }
    pub fn set_external_input_region(&mut self, id: SurfaceId, region: Option<Region>) {
        if let Some(s) = self.surface_mut(id) {
            s.set_external_input_region(region);
        }
        self.update_hit_regions(self.root_surface(id));
    }
    fn update_hit_regions(&mut self, id: SurfaceId) {
        let Some(s) = self.surfaces.get(&id) else {
            return;
        };
        let children: Vec<_> = s
            .layout
            .iter()
            .filter(|e| e.surface != id)
            .map(|e| e.surface)
            .collect();
        for child in children {
            self.update_hit_regions(child);
        }
        self.update_hit_region(id);
    }
    fn update_hit_region(&mut self, id: SurfaceId) {
        let Some(s) = self.surfaces.get(&id) else {
            return;
        };
        let mut region = s.surface.local_hit_test_region().clone();
        for entry in s.layout.iter().filter(|e| e.surface != id) {
            if let Some(child) = self.surfaces.get(&entry.surface) {
                region += child
                    .hit_test_region
                    .translated(entry.position.x, entry.position.y);
            }
        }
        self.surfaces
            .get_mut(&id)
            .expect("live surface")
            .hit_test_region = region;
    }

    /// Source Compositor::scheduleRepaint. Receivers queue work rather
    /// than reentering a borrowed hierarchy.
    pub fn schedule_repaint(&self, decoration: bool) {
        self.repaint_needed.emit(decoration);
    }
    pub fn surface_ids(&self) -> Vec<SurfaceId> {
        self.surfaces.keys().copied().collect()
    }
    /// Original Surface::updatePlacement / Compositor::takeMovedSurfaces.
    /// Compare absolute geometry and shown state, including ancestor moves.
    /// Monotonic SurfaceIds play the role of source lifetime tokens.
    pub fn take_moved_surfaces(&mut self) -> Vec<SurfaceId> {
        self.surfaces
            .iter_mut()
            .filter_map(|(&id, state)| {
                let current = state
                    .node
                    .as_ref()
                    .and_then(|node| {
                        node.with(|node| Placement {
                            bounds: node.absolute_geometry(),
                            shown: node.is_effectively_visible()
                                && !state.surface.content_size().is_empty(),
                        })
                    })
                    .unwrap_or_default();
                (std::mem::replace(&mut state.placement, current) != current).then_some(id)
            })
            .collect()
    }
    pub fn set_unlit_views(&mut self, ids: Vec<String>) {
        if self.unlit_views == ids {
            return;
        }
        self.unlit_views = ids;
        self.output_visibility_changed.emit(());
        // A powered-off copy owner may leave mandatory client debt for a
        // different lit view. Re-probe through the existing deferred hint
        // only if some current lit view actually has executable debt.
        if self.output_views.iter().any(|view| {
            !self.unlit_views.contains(&view.id)
                && !view.bounds.is_empty()
                && self.has_required_texture_copy_for_view(view.bounds)
        }) {
            self.schedule_repaint(false);
        }
    }
    pub fn extra_visibility(&self) -> Option<Rc<dyn Fn(&NodeRef, VisibilityUse) -> bool>> {
        self.extra_visibility.clone()
    }
    /// A visibility predicate, not a notification. Callers must not rely
    /// on its invocation when the operation has no visibility decision.
    pub fn set_extra_visibility(
        &mut self,
        visible: Option<Rc<dyn Fn(&NodeRef, VisibilityUse) -> bool>>,
    ) {
        self.extra_visibility = visible;
    }
    fn visible_extra(&self, node: &NodeRef, purpose: VisibilityUse) -> bool {
        self.extra_visibility
            .as_ref()
            .is_some_and(|visible| visible(node, purpose))
    }
    pub fn is_shown_on_any_output(&self, id: SurfaceId) -> bool {
        if !self.is_mapped(id) {
            return false;
        }
        let Some(node) = self.surface_node(id) else {
            return false;
        };
        let Some(bounds) = node
            .with(|node| {
                (node.parent().is_some() && node.is_effectively_visible())
                    .then(|| node.absolute_geometry())
            })
            .flatten()
        else {
            return false;
        };
        self.lit_output_views().any(|output| {
            bounds.intersects(output.bounds)
                && (!ViewportCoverage::new(output.bounds).covered(&node)
                    || self.visible_extra(&node, VisibilityUse::OnScreen))
        })
    }
    /// Separate callback pacing from feedback which requires an actual presentation.
    pub fn frame_demands(&self, viewport: Rect) -> (bool, bool) {
        let mut coverage = ViewportCoverage::new(viewport);
        let mut callbacks = false;
        let mut feedback = false;
        for (&id, state) in &self.surfaces {
            let Some(node) = state.node.as_ref() else {
                continue;
            };
            if !self.is_mapped(id) {
                continue;
            }
            let Some((eligible, pending_feedback)) = node.with(|node| {
                (
                    node.parent().is_some()
                        && node.is_effectively_visible()
                        && node.absolute_geometry().intersects(viewport),
                    node.behavior::<SurfaceNode>()
                        .and_then(|node| node.presentation_content())
                        .is_some_and(|content| content.is_pending()),
                )
            }) else {
                continue;
            };
            let pending_callbacks = state.surface.committed_frame_callback_count() != 0;
            if eligible
                && (pending_callbacks || pending_feedback)
                && (!coverage.covered(node)
                    || self.visible_extra(node, VisibilityUse::FrameCallbacks))
            {
                callbacks |= pending_callbacks;
                feedback |= pending_feedback;
                if callbacks && feedback {
                    break;
                }
            }
        }
        (callbacks, feedback)
    }

    pub fn awaits_frame(&self, viewport: Rect, producer_pending: bool) -> bool {
        if producer_pending {
            return true;
        }
        let (callbacks, feedback) = self.frame_demands(viewport);
        callbacks || feedback
    }
    /// Source Compositor::abandonUnsubmittedPresentation per-surface
    /// predicate. Visible content which can belong to a different output
    /// keeps its unsubmitted feedback for that output's next frame.
    pub fn abandon_unsubmitted_presentation(
        &mut self,
        id: SurfaceId,
        viewport: Rect,
        submission: &crate::render::presentation::PresentationSubmission,
    ) {
        let Some(node) = self.surface_node(id) else {
            return;
        };
        let Some((bounds, visible, content)) = node.with(|node| {
            (
                node.absolute_geometry(),
                node.is_effectively_visible(),
                node.behavior::<SurfaceNode>()
                    .and_then(|node| node.presentation_content()),
            )
        }) else {
            return;
        };
        let elsewhere = self
            .output_views
            .iter()
            .any(|output| output.bounds.intersects(bounds));
        let non_null = |r: Rect| r.width() != 0 || r.height() != 0;
        if visible
            && !(non_null(viewport) && non_null(bounds) && viewport.contains_rect(bounds))
            && elsewhere
        {
            return;
        }
        if !submission.contains(content.as_ref()) {
            if let Some(surface) = self.surface_mut(id) {
                surface.abandon_unsubmitted_presentation(submission);
            }
            node.with(|node| {
                if let Some(behavior) = node.behavior::<SurfaceNode>() {
                    behavior.set_presentation_content(None);
                }
            });
        }
        // The temporary lifetime guard survives both owners being cleared.
        // Drop only after the node borrow has ended.
        drop(content);
    }
    pub fn frame_submitted_all(&mut self, generation: u64) {
        if generation != 0 && self.have_output_views {
            let views = self.output_views.clone();
            for output in views {
                if !self.unlit_views.contains(&output.id) {
                    self.frame_submitted_for_output(output.bounds, generation);
                }
            }
            return;
        }
        for id in self.surface_ids() {
            self.frame_submitted(id, generation);
        }
    }
    fn frame_callback_ids_for_output(&self, viewport: Rect) -> Vec<SurfaceId> {
        let mut coverage = ViewportCoverage::new(viewport);
        self.surfaces
            .iter()
            .filter_map(|(&id, state)| {
                let node = state.node.as_ref()?;
                (self.is_mapped(id)
                    && state.surface.committed_frame_callback_count() != 0
                    && node
                        .with(|node| {
                            node.parent().is_some()
                                && node.is_effectively_visible()
                                && node.absolute_geometry().intersects(viewport)
                        })
                        .unwrap_or(false)
                    && (!coverage.covered(node)
                        || self.visible_extra(node, VisibilityUse::FrameCallbacks)))
                .then_some(id)
            })
            .collect()
    }
    pub fn frame_submitted_for_output(&mut self, viewport: Rect, generation: u64) {
        for id in self.frame_callback_ids_for_output(viewport) {
            self.frame_submitted(id, generation);
        }
    }
    /// Pace current callbacks without assigning a new render generation or claiming presentation feedback.
    pub fn complete_frame_callbacks_for_output(&mut self, viewport: Rect, time_ms: u32) {
        for id in self.frame_callback_ids_for_output(viewport) {
            if let Some(surface) = self.surface_mut(id) {
                surface.complete_current_frame_callbacks(time_ms);
            }
        }
    }
    pub fn frame_submitted(&mut self, id: SurfaceId, generation: u64) {
        let visible = self.effectively_visible(id);
        let mapped = self.is_mapped(id);
        if let Some(s) = self.surfaces.get_mut(&id) {
            if s.had_subsurface_role && !mapped {
                return;
            }
            s.surface.frame_submitted(generation, visible);
        }
    }
}

// Destruction of the compositor's owner also destroys its live surfaces,
// including the observer notification contract. A callback may remove a
// different surface, so always select the next live identity afresh.
impl Drop for SurfaceHierarchy {
    fn drop(&mut self) {
        while let Some(id) = self.surfaces.keys().next().copied() {
            self.destroy_surface(id);
        }
    }
}

#[cfg(test)]
mod texture_upload_debt_tests {
    use super::*;
    use crate::{
        compositor::{
            shm_pool::ShmPool,
            surface::{SurfaceBuffer, TextureUpdate},
        },
        render::{sync_fence::SyncFence, texture::PixelFormat},
    };
    use lawn_toolkit::base::geometry::Size;
    use std::{cell::Cell, io::Write, os::unix::net::UnixStream};

    fn shm(byte: u8) -> Rc<dyn SurfaceBuffer> {
        let fd = rustix::fs::memfd_create("surface-upload-debt", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        let mut file = std::fs::File::from(fd);
        file.write_all(&[byte; 16]).unwrap();
        let pool = ShmPool::create(file.into(), 16).unwrap();
        Rc::new(
            pool.create_buffer(Size::new(2, 2), 0, 8, PixelFormat::Bgra8888)
                .unwrap(),
        )
    }

    fn attach(tree: &mut SurfaceHierarchy, id: SurfaceId, buffer: &Rc<dyn SurfaceBuffer>) {
        tree.surface_mut(id)
            .unwrap()
            .attach(Some(buffer), Point::default());
    }

    fn consume(tree: &mut SurfaceHierarchy, id: SurfaceId) {
        let TextureUpdate::Upload(upload) = tree.surface_mut(id).unwrap().begin_texture_update()
        else {
            panic!("missing applied upload debt");
        };
        assert_eq!(
            upload.buffer().with_pixel_access(&mut |_, _| {}),
            Some(true)
        );
        upload
            .buffer()
            .buffer()
            .on_contents_consumed(SyncFence::default());
    }

    #[test]
    fn pending_index_tracks_applied_parent_and_fenced_synchronized_child_only() {
        let mut tree = SurfaceHierarchy::default();
        for _ in 0..128 {
            tree.create_surface();
        }
        let parent = tree.create_surface();
        let child = tree.create_surface();
        tree.create_subsurface(child, parent).unwrap();
        let a = shm(0x12);
        let b = shm(0x34);
        let (reader, mut writer) = UnixStream::pair().unwrap();
        attach(&mut tree, child, &b);
        tree.surface_mut(child)
            .unwrap()
            .set_acquire_fence(SyncFence::new(reader.into()));
        tree.commit(child);
        assert_eq!(tree.held_commit_count(child), 1);
        assert!(tree.pending_uploads.snapshot().is_empty());
        assert!(!b.buffer().is_released());

        writer.write_all(&[1]).unwrap();
        tree.apply_ready_commits();
        assert_eq!(tree.held_commit_count(child), 0);
        assert!(
            tree.pending_uploads.snapshot().is_empty(),
            "cached, not applied"
        );
        attach(&mut tree, parent, &a);
        tree.commit(parent);
        assert_eq!(tree.pending_uploads.snapshot(), [parent, child]);
        consume(&mut tree, parent);
        assert_eq!(tree.pending_uploads.snapshot(), [child]);
        consume(&mut tree, child);
        assert!(tree.pending_uploads.snapshot().is_empty());
        assert!(a.buffer().is_released());
        assert!(b.buffer().is_released());

        // A callback-only commit is still paced by the existing frame
        // machinery, but must not become a texture transaction.
        let callback = Rc::new(Cell::new(None));
        let result = callback.clone();
        tree.surface_mut(parent)
            .unwrap()
            .request_frame_callback(move |time| result.set(time));
        tree.commit(parent);
        assert_eq!(
            tree.surface(parent)
                .unwrap()
                .committed_frame_callback_count(),
            1
        );
        assert!(tree.pending_uploads.snapshot().is_empty());
        tree.frame_submitted(parent, 0);
        tree.surface_mut(parent).unwrap().frame_drawn(42, 0);
        assert_eq!(callback.get(), Some(42));

        tree.surface_mut(child)
            .unwrap()
            .attach(None, Point::default());
        tree.commit(child);
        assert!(tree.pending_uploads.snapshot().is_empty());
        tree.commit(parent);
        assert_eq!(tree.pending_uploads.snapshot(), [child]);
        assert!(matches!(
            tree.surface_mut(child).unwrap().begin_texture_update(),
            TextureUpdate::Clear
        ));
        assert!(tree.pending_uploads.snapshot().is_empty());
    }

    #[test]
    fn pending_index_latest_hidden_attachment_removed_before_destroy_observers() {
        struct Observer {
            seen: Cell<bool>,
            current: Rc<dyn SurfaceBuffer>,
        }
        impl SurfaceObserver for Observer {
            fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
                assert!(tree.surface(id).is_none());
                assert!(!tree.pending_uploads.snapshot().contains(&id));
                assert!(
                    !self.current.buffer().is_released(),
                    "claim survives to Surface drop"
                );
                self.seen.set(true);
            }
        }

        let scene = crate::scene::scene::Scene::default();
        let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
        let hidden = tree.create_surface();
        tree.set_hidden(hidden, true);
        let first = shm(0x21);
        let last = shm(0x43);
        attach(&mut tree, hidden, &first);
        tree.commit(hidden);
        assert!(tree.can_defer_texture_upload(hidden));
        tree.surface_mut(hidden).unwrap().defer_texture_upload();
        assert_eq!(tree.pending_uploads.snapshot(), [hidden]);
        attach(&mut tree, hidden, &last);
        tree.commit(hidden);
        assert!(first.buffer().is_released());
        assert!(!last.buffer().is_released());
        assert_eq!(tree.pending_uploads.snapshot(), [hidden]);

        let observer = Rc::new(Observer {
            seen: Cell::new(false),
            current: last.clone(),
        });
        let registration: Rc<dyn SurfaceObserver> = observer.clone();
        tree.add_surface_observer(hidden, &registration).unwrap();
        tree.destroy_surface(hidden);
        assert!(observer.seen.get());
        assert!(last.buffer().is_released());
        assert!(tree.pending_uploads.snapshot().is_empty());
    }
}
