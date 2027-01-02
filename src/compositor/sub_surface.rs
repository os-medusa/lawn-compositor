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
use super::surface_mapping::ViewportError;
use super::surface_observer::{
    InstallRoleState, ObserverEntry, ObserverId, RoleState, SurfaceObserver,
};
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
use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::num::NonZeroUsize;
use std::rc::{Rc, Weak};

#[cfg(test)]
thread_local! {
    static FRAME_GEOMETRY_READS: Cell<usize> = const { Cell::new(0) };
}

fn intersects_frame_view(node: &NodeView, viewport: Rect) -> bool {
    node.parent().is_some() && node.is_effectively_visible() && {
        #[cfg(test)]
        FRAME_GEOMETRY_READS.set(FRAME_GEOMETRY_READS.get() + 1);
        node.absolute_geometry().intersects(viewport)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct SurfaceId(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct SubSurfaceId(u64);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubSurfaceEntry {
    pub surface: SurfaceId,
    pub position: Point,
}

/// Read-only facts from one actual surface transaction, for the future
/// scoped Shell preparation/commit gate. This is neither a prepared role
/// nor authority to publish a commit. Do not cache it across transactions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShellBootstrapFacts {
    pub root: SurfaceId,
    pub has_role: bool,
    /// No prior received commit, successful role/reservation, or tree association.
    /// This history is not evidence of an admitted or successfully mapped CU.
    pub virgin_history: bool,
    pub isolated_tree: bool,
    pub held_commits: usize,
    pub has_contents: bool,
    pub pending_attachment: Option<bool>,
    pub pending_input_empty: Option<bool>,
    pub committed_input_empty: Option<bool>,
}

/// Restrictive lifetime of one server-prepared passive root. This does
/// not authorize a role, input, or content publication. The native owner
/// checks the exact host/session/output and closes its own layer on retirement.
pub(crate) trait PassiveShellRootOwner {
    fn current_for_admission(&self) -> bool;
    fn mark_retired(&self);
    fn root_destroyed(&self);
    fn close_layer(&self, tree: &mut SurfaceHierarchy);
}

enum PassiveShellRoot {
    Pending(Weak<dyn PassiveShellRootOwner>),
    Retiring(Weak<dyn PassiveShellRootOwner>),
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

// Wayland 1.25.0, wl_surface.commit: each CU has its receipt-time mode,
// an implicit predecessor (the previous queue entry), and captured direct
// child SCU edges. The cutoff remains meaningful if a failed CU is removed:
// its older surviving predecessors may still be reached, never newer CUs.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct CuId {
    sequence: u64,
    surface: SurfaceId,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CuKind {
    Sync,
    Desync,
}

#[derive(Clone, Copy)]
enum CommitNotification {
    Cached,
    AppliedCached,
    Applied,
}

enum Request {
    CollectingRoleState,
    Commit {
        state: CommitRequest,
        role_state: RoleState,
    },
    // The one ready, unapplied front prefix owned by Surface.cached. It can
    // absorb an adjacent SCU only when no captured edge names this cutoff.
    Cached,
}

// Four MiB of *live inline queue entries* per connection on this build.
// This is not a byte quota on cached callbacks, buffers, role payloads, or
// spare VecDeque capacity. A completed commit does not consume a slot.
pub(crate) const DEFAULT_CLIENT_CU_LIMIT: NonZeroUsize =
    NonZeroUsize::new((4 * 1024 * 1024) / size_of::<HeldCommit>()).unwrap();

#[derive(Default)]
pub(crate) struct NativeCuBudget {
    used: Cell<usize>,
}

impl NativeCuBudget {
    pub(crate) fn reserve(self: &Rc<Self>, limit: NonZeroUsize) -> Option<NativeCuSlot> {
        let used = self.used.get();
        if used >= limit.get() {
            return None;
        }
        self.used.set(used + 1);
        Some(NativeCuSlot(self.clone()))
    }
}

// Non-cloneable: reservation follows the queue entry through collecting,
// caching, publication, cancellation and teardown (even after disconnect).
pub(crate) struct NativeCuSlot(Rc<NativeCuBudget>);
impl Drop for NativeCuSlot {
    fn drop(&mut self) {
        self.0.used.set(self.0.used.get() - 1);
    }
}

struct HeldCommit {
    sequence: u64,
    kind: CuKind,
    // Original end of this live SCU's lost capture interval. Its owner
    // was actually removed; the identity is not a retained CU or tombstone.
    // Distinct intervals cannot be merged or neutralised by a newer capture.
    lost_capture: Option<u64>,
    children: Vec<CuId>,
    layout: Vec<CapturedPlacement>,
    request: Request,
    // Drop after request cancellation and its release callbacks.
    _native_slot: Option<NativeCuSlot>,
}

impl HeldCommit {
    fn is_ready(&mut self) -> bool {
        match &mut self.request {
            Request::CollectingRoleState => false,
            Request::Commit { state, .. } => state.is_ready() && !state.wait_failed,
            Request::Cached => true,
        }
    }
}

// A prepared SCU and its successor can overlap during ordinary compaction.
// Keep room for that pair; do not retain an emptied blocked queue's peak.
fn retire_empty_queue(
    id: SurfaceId,
    held: &mut VecDeque<HeldCommit>,
    active: &mut BTreeSet<SurfaceId>,
) {
    const SHALLOW_SLOTS: usize = 2;
    if held.is_empty() {
        active.remove(&id);
        if held.capacity() > SHALLOW_SLOTS {
            held.shrink_to(SHALLOW_SLOTS);
        }
    }
}

/// Ephemeral observation while the hierarchy is borrowed; owns no CU or FD.
#[derive(Default)]
pub(super) struct NativeCommitWork<'a> {
    pub(super) may_advance: bool,
    pub(super) fences: Vec<(u64, std::os::fd::BorrowedFd<'a>)>,
}

/// An exact set of queue prefixes, including structural observations which
/// do not consult acquire waits or state admission.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct CommitPrefixes(BTreeMap<SurfaceId, u64>);

/// A single-use publication proof from this hierarchy's current admission
/// pass. Consume immediately, with no callback or intervening mutation.
struct AdmittedBatch(CommitPrefixes);

enum AdmissionBlocked {
    Waiting,
    Rejected,
    Changed,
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
    commit_received: bool,
    // Unlike the active role flags, this history never clears on release
    // or detach. It is consulted only by virgin passive preparation.
    role_or_tree_used: bool,
    passive_shell: Option<PassiveShellRoot>,
    auxiliary_role: Option<AuxiliaryRoleKind>,
    auxiliary_users: usize,
    xdg_surface_reserved: bool,
    has_other_role: bool,
    managed_status_slots: BTreeMap<SurfaceId, Point>,
    pending_layout: Vec<SubSurfaceEntry>,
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
            commit_received: false,
            role_or_tree_used: false,
            passive_shell: None,
            auxiliary_role: None,
            auxiliary_users: 0,
            xdg_surface_reserved: false,
            has_other_role: false,
            managed_status_slots: BTreeMap::new(),
            pending_layout: layout.clone(),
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
/// through this owner can acquire dependencies and publish queued content.
#[derive(Default)]
pub struct SurfaceHierarchy {
    next_surface: u64,
    next_role: u64,
    commit_sequence: u64,
    // An index of live nonempty queues, not a second content/dependency owner.
    active_cus: BTreeSet<SurfaceId>,
    // Observers are fail-stop on panic; no catch_unwind recovery is promised.
    // Some while publishing a request and running its observers. Nested
    // drains enqueue surfaces for the same owner, never a second publisher.
    deferred_commit_wakes: Option<BTreeSet<SurfaceId>>,
    next_observer: u64,
    surfaces: BTreeMap<SurfaceId, HierarchySurface>,
    pending_uploads: PendingSurfaceUploads,
    output_scale: OutputScale,
    output_views: Vec<OutputView>,
    output_views_observers: Vec<(Weak<OutputViewsObserver>, bool)>,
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
        self.next_surface = self
            .next_surface
            .checked_add(1)
            .expect("surface identity exhausted");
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
        self.observe_output_views_inner(observer, false);
    }
    /// A visibility/placement proof distinguishes unknown views from an
    /// authoritative empty set. Opt in without changing existing observers'
    /// behavior on a vector-equal initial publication.
    pub(crate) fn observe_output_view_knowledge(&mut self, observer: &Rc<OutputViewsObserver>) {
        self.observe_output_views_inner(observer, true);
    }
    fn observe_output_views_inner(
        &mut self,
        observer: &Rc<OutputViewsObserver>,
        first_empty: bool,
    ) {
        self.output_views_observers
            .retain(|(weak, _)| weak.strong_count() != 0);
        let weak = Rc::downgrade(observer);
        if let Some((_, notify_empty)) = self
            .output_views_observers
            .iter_mut()
            .find(|(existing, _)| existing.ptr_eq(&weak))
        {
            *notify_empty |= first_empty;
        } else {
            self.output_views_observers.push((weak, first_empty));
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
        let first_publication = !self.have_output_views;
        self.have_output_views = true;
        let changed = self.output_views != views;
        if !changed && !first_publication {
            return false;
        }
        if changed {
            self.output_views = views;
        }
        // An explicitly published empty set is different from unknown views.
        // Notify opted-in proof observers on this first proof even without
        // a vector difference; legacy geometry/preview observers only see
        // vector changes. Preserve geometry-change/repaint semantics.
        // Source emits outputViewsChanged before per-surface scale updates.
        self.output_views_observers
            .retain(|(weak, _)| weak.strong_count() != 0);
        for (weak, notify_empty) in self.output_views_observers.clone() {
            if (changed || notify_empty)
                && let Some(observer) = weak.upgrade()
            {
                observer(self);
            }
        }
        if !changed {
            return false;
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
                || s.passive_shell.is_some()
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
        s.role_or_tree_used = true;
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
            || s.passive_shell.is_some()
            || s.xdg_role.is_some_and(|old| old != kind)
        {
            return false;
        }
        s.xdg_role = Some(kind);
        s.has_other_role = true;
        s.role_or_tree_used = true;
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
            || matches!(&s.passive_shell, Some(PassiveShellRoot::Retiring(_)))
        {
            return false;
        }
        s.had_layer_role = true;
        s.layer_role_active = true;
        s.has_other_role = true;
        s.role_or_tree_used = true;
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
        s.role_or_tree_used = true;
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
            s.role_or_tree_used |= value;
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
        surface.role_or_tree_used = true;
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
        if self.withdraw_passive_shell_pair(child, parent) {
            return None;
        }
        if !self.surfaces.get(&child).is_some_and(|s| s.had_status_role) {
            return None;
        }
        if managed {
            let state = self.surfaces.get_mut(&child)?;
            if state.pending_layout.len() != 1 || state.layout.len() != 1 {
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
        if self.withdraw_passive_shell_pair(child, parent) {
            return None;
        }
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
        s.role_or_tree_used = true;
        if !status {
            s.had_subsurface_role = true;
        }
        s.position = Point::default();
        let entry = SubSurfaceEntry {
            surface: child,
            position: Point::default(),
        };
        let p = self.surfaces.get_mut(&parent).expect("live parent");
        // Even an uncommitted child association that is immediately
        // detached prevents this parent from being a virgin Shell root.
        p.role_or_tree_used = true;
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
            p.layout.retain(|e| e.surface != child);
        }
        self.detach_scene_node(child);
        self.update_subsurface_stacking(parent);
        self.update_hit_regions(self.root_surface(parent));
        self.schedule_repaint(false);
    }

    pub fn destroy_subsurface(&mut self, id: SubSurfaceId) {
        let formerly_synced = self.synced_active_queues();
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
            self.convert_mode_loss(formerly_synced);
            self.update_mapping(child);
        }
        // The original posts a wake for both now-independent trees. The
        // caller runs apply_ready_commits on the compositor event loop.
    }

    pub fn destroy_surface(&mut self, id: SurfaceId) {
        let formerly_synced = self.synced_active_queues();
        let Some(mut state) = self.surfaces.remove(&id) else {
            return;
        };
        let passive_owner = state.passive_shell.take().and_then(|restriction| {
            match restriction {
                PassiveShellRoot::Pending(owner) | PassiveShellRoot::Retiring(owner) => owner,
            }
            .upgrade()
        });
        if let Some(owner) = &passive_owner {
            owner.mark_retired();
        }
        self.active_cus.remove(&id);
        // The parent is already absent from the live graph. Convert orphaned
        // SCUs before a destroying observer can enqueue a new DCU.
        let lost = state
            .held
            .iter()
            .flat_map(|cu| cu.children.iter().copied())
            .collect();
        self.record_capture_loss(lost);
        self.convert_mode_loss(formerly_synced);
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
            if let Some(owner) = passive_owner {
                owner.root_destroyed();
            }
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
        // Keep the original address available to destruction observers,
        // then release the exact prepared association only after cleanup.
        if let Some(owner) = passive_owner {
            owner.root_destroyed();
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
        for layout in [&mut p.pending_layout, &mut p.layout] {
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
        role.parent.is_some_and(|p| {
            self.surfaces.contains_key(&p) && (role.synchronized || self.is_synchronized(p))
        })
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

    /// Prefix closure of immutable dependency cutoffs. Sequence strictly
    /// decreases along every edge. Use an iterative worklist: nested surface
    /// trees and many preceding CUs do not consume the call stack here.
    fn dependency_prefixes(&self, roots: impl IntoIterator<Item = CuId>) -> CommitPrefixes {
        let mut todo: Vec<_> = roots.into_iter().collect();
        let mut batch = CommitPrefixes::default();
        while let Some(target) = todo.pop() {
            let Some(s) = self.surfaces.get(&target.surface) else {
                continue;
            };
            let previous = batch.0.get(&target.surface).copied().unwrap_or(0);
            if previous >= target.sequence {
                continue;
            }
            let mut last = previous;
            for cu in s
                .held
                .iter()
                .skip_while(|cu| cu.sequence <= previous)
                .take_while(|cu| cu.sequence <= target.sequence)
            {
                last = cu.sequence;
                todo.extend(cu.children.iter().copied());
            }
            if last > previous {
                batch.0.insert(target.surface, last);
            }
        }
        batch
    }

    fn captured_cutoffs(&self) -> impl Iterator<Item = &CuId> {
        self.active_cus
            .iter()
            .flat_map(|id| self.surfaces[id].held.iter())
            .flat_map(|cu| cu.children.iter())
    }

    // A cutoff, including one whose cancelled tail has surviving older
    // predecessors, protects this boundary. An edge to the *next* CU already
    // includes the predecessor and does not prohibit unclaimed coalescing.
    fn protected_cutoff(&self, id: CuId, next: Option<u64>) -> bool {
        self.captured_cutoffs().any(|edge| {
            edge.surface == id.surface
                && edge.sequence >= id.sequence
                && next.is_none_or(|next| edge.sequence < next)
        })
    }

    fn capture_children(&mut self, id: SurfaceId) -> Vec<CuId> {
        let mut children: Vec<_> = self.surfaces[&id]
            .pending_layout
            .iter()
            .filter(|entry| entry.surface != id)
            .filter_map(|entry| {
                let tail = self.surfaces.get(&entry.surface)?.held.back()?;
                (tail.kind == CuKind::Sync).then_some(CuId {
                    sequence: tail.sequence,
                    surface: entry.surface,
                })
            })
            .collect();
        match children.as_slice() {
            [] => return children,
            &[tail] => {
                if self.protected_cutoff(tail, None) {
                    children.clear();
                }
            }
            tails => {
                // A previous parent may own a cutoff after reparenting. Scan all
                // live captures once for these siblings, not once per child.
                let mut unclaimed: BTreeMap<_, _> =
                    tails.iter().map(|cu| (cu.surface, cu.sequence)).collect();
                for edge in self.captured_cutoffs() {
                    if let std::collections::btree_map::Entry::Occupied(entry) =
                        unclaimed.entry(edge.surface)
                        && edge.sequence >= *entry.get()
                    {
                        entry.remove();
                        if unclaimed.is_empty() {
                            break;
                        }
                    }
                }
                children.retain(|cu| unclaimed.contains_key(&cu.surface));
            }
        }
        for target in &children {
            // The captured tail's own marker identifies its exact live
            // segment, even if its original endpoint was cancelled. A
            // younger tail does not clear an older predecessor's debt.
            let held = &mut self
                .surfaces
                .get_mut(&target.surface)
                .expect("live child")
                .held;
            if let Some(segment) = held.back().and_then(|cu| cu.lost_capture) {
                for cu in held {
                    if cu.lost_capture == Some(segment) {
                        cu.lost_capture = None;
                    }
                }
            }
        }
        // Capture order is independent of placement order. Keep exact
        // cutoffs canonical from receipt, not on an unrelated admission.
        children.sort_unstable();
        children
    }

    fn prune_applied_edges(&mut self, batch: &CommitPrefixes) {
        // A remaining capture can lose its endpoint only when the batch
        // consumes a surface that has ever been a child. Cancellation and
        // mode loss still project all edges at their own transition.
        if batch.0.keys().any(|id| {
            let surface = &self.surfaces[id];
            surface.had_subsurface_role || surface.had_status_role
        }) {
            self.prune_consumed_edges();
        }
    }

    fn prune_consumed_edges(&mut self) {
        // Project to the last *live* member of each captured prefix. Many
        // cancelled tails can otherwise leave many nominal cutoffs to the
        // same predecessor even though their distinct intervals are empty.
        // Preserve distinct live endpoints, including older exact claims.
        let mut projected = BTreeMap::new();
        for edge in self
            .active_cus
            .iter()
            .flat_map(|id| self.surfaces[id].held.iter())
            .flat_map(|cu| cu.children.iter())
        {
            projected.entry(*edge).or_insert_with(|| {
                let queue = &self.surfaces.get(&edge.surface)?.held;
                let index = queue
                    .partition_point(|cu| cu.sequence <= edge.sequence)
                    .checked_sub(1)?;
                Some(CuId {
                    sequence: queue[index].sequence,
                    surface: edge.surface,
                })
            });
        }
        for id in &self.active_cus {
            for cu in &mut self.surfaces.get_mut(id).expect("indexed queue").held {
                cu.children.retain_mut(|edge| {
                    if let Some(Some(live)) = projected.get(edge) {
                        *edge = *live;
                        true
                    } else {
                        false
                    }
                });
                cu.children.sort_unstable();
                cu.children.dedup();
            }
        }
    }

    fn dcu_ids(&self) -> impl Iterator<Item = CuId> + '_ {
        self.active_cus.iter().flat_map(|&id| {
            self.surfaces[&id]
                .held
                .iter()
                .filter(|cu| cu.kind == CuKind::Desync)
                .map(move |cu| CuId {
                    sequence: cu.sequence,
                    surface: id,
                })
        })
    }

    fn synced_active_queues(&self) -> BTreeSet<SurfaceId> {
        self.active_cus
            .iter()
            .copied()
            .filter(|id| self.is_synchronized(*id))
            .collect()
    }

    /// Erase only incoming cutoffs whose last *surviving* CU was converted.
    /// A cutoff to a later SCU in the same queue still reaches the earlier
    /// predecessor and must not be removed just because it was promoted.
    fn remove_edges_to_converted(&mut self, converted: &BTreeSet<CuId>) {
        if converted.is_empty() {
            return;
        }
        let edges: BTreeSet<_> = self
            .active_cus
            .iter()
            .flat_map(|id| self.surfaces[id].held.iter())
            .flat_map(|cu| cu.children.iter().copied())
            .filter(|edge| {
                self.surfaces
                    .get(&edge.surface)
                    .and_then(|s| s.held.iter().rev().find(|cu| cu.sequence <= edge.sequence))
                    .is_some_and(|cu| {
                        converted.contains(&CuId {
                            sequence: cu.sequence,
                            surface: edge.surface,
                        })
                    })
            })
            .collect();
        for id in &self.active_cus {
            for cu in &mut self.surfaces.get_mut(id).expect("indexed queue").held {
                cu.children.retain(|edge| !edges.contains(edge));
            }
        }
    }

    /// Wayland 1.25 mode changes: only queues that actually cease effective
    /// synchronization convert SCUs not reachable from *any* live DCU.
    /// Cancellation of an owning CU is a different lifecycle event below;
    /// do not strip surviving captures on unrelated destruction or mode changes.
    fn convert_mode_loss(&mut self, formerly_synced: BTreeSet<SurfaceId>) {
        self.prune_consumed_edges();
        let reached = self.dependency_prefixes(self.dcu_ids());
        let independent: Vec<_> = formerly_synced
            .into_iter()
            .filter(|id| self.active_cus.contains(id) && !self.is_synchronized(*id))
            .collect();
        let mut converted = BTreeSet::new();
        for id in independent {
            let cutoff = reached.0.get(&id).copied().unwrap_or(0);
            for cu in &mut self.surfaces.get_mut(&id).expect("indexed queue").held {
                if cu.kind == CuKind::Sync && cu.sequence > cutoff {
                    cu.kind = CuKind::Desync;
                    cu.lost_capture = None;
                    converted.insert(CuId {
                        sequence: cu.sequence,
                        surface: id,
                    });
                }
            }
        }
        self.remove_edges_to_converted(&converted);
        self.repair_lost_captures();
    }

    /// Cancellation extension (not specified by wl_surface.commit): the
    /// actual vanished owning CU releases its exact captured interval. A
    /// surviving lower cutoff protects the older prefix. Keep separate loss
    /// segments on the affected *live* SCUs; later cutoff reachability is
    /// not proof that the precise old interval was recaptured.
    fn record_capture_loss(&mut self, lost: Vec<CuId>) {
        self.prune_consumed_edges();
        for target in lost {
            let Some(queue) = self.surfaces.get(&target.surface).map(|s| &s.held) else {
                continue;
            };
            let endpoint = |sequence| {
                queue
                    .iter()
                    .rev()
                    .find(|cu| cu.sequence <= sequence)
                    .map(|cu| cu.sequence)
            };
            let Some(end) = endpoint(target.sequence) else {
                continue;
            };
            // An edge whose nominal tail was cancelled may project to this
            // very endpoint. It still protects the interval even if its
            // original cutoff number was greater than the removed owner's.
            let lower = self
                .active_cus
                .iter()
                .flat_map(|id| self.surfaces[id].held.iter())
                .flat_map(|cu| cu.children.iter())
                .filter(|edge| edge.surface == target.surface)
                .filter_map(|edge| endpoint(edge.sequence))
                .filter(|cutoff| *cutoff <= end)
                .max()
                .unwrap_or(0);
            if let Some(s) = self.surfaces.get_mut(&target.surface) {
                for cu in s
                    .held
                    .iter_mut()
                    .skip_while(|cu| cu.sequence <= lower)
                    .take_while(|cu| cu.sequence <= end)
                {
                    if cu.kind == CuKind::Sync {
                        // Original capture boundaries partition overlapping
                        // losses, including multiple cancellations in one wake.
                        cu.lost_capture = Some(
                            cu.lost_capture
                                .map_or(target.sequence, |old| old.min(target.sequence)),
                        );
                    }
                }
            }
        }
    }

    /// A read-only virtual drain of ordinary DCU heads, with every fence
    /// hypothetically satisfied. This is only a structural support proof:
    /// the actual publisher still checks all constraints before applying.
    fn structurally_supported(&self) -> CommitPrefixes {
        let mut supported = CommitPrefixes::default();
        loop {
            let candidates = self.active_cus.iter().filter_map(|&id| {
                let cutoff = supported.0.get(&id).copied().unwrap_or(0);
                let head = self.surfaces[&id]
                    .held
                    .iter()
                    .find(|cu| cu.sequence > cutoff)?;
                (head.kind == CuKind::Desync).then_some(CuId {
                    sequence: head.sequence,
                    surface: id,
                })
            });
            let next = self.dependency_prefixes(candidates);
            let mut advanced = false;
            for (id, cutoff) in next.0 {
                let known = supported.0.entry(id).or_insert(0);
                if cutoff > *known {
                    *known = cutoff;
                    advanced = true;
                }
            }
            if !advanced {
                return supported;
            }
        }
    }

    fn loss_segment_is_captured(&self, id: SurfaceId, segment: u64) -> bool {
        let held = &self.surfaces[&id].held;
        let end = held
            .iter()
            .rposition(|cu| cu.lost_capture == Some(segment))
            .expect("live loss segment");
        // An existing nominal cutoff can project onto this segment's now
        // shorter live endpoint after its old target was cancelled. It is
        // a genuine surviving capture, not authority to redeem a debt.
        self.protected_cutoff(
            CuId {
                sequence: held[end].sequence,
                surface: id,
            },
            held.get(end + 1).map(|cu| cu.sequence),
        )
    }

    /// Only an unsupported, effectively independent SCU with actual loss
    /// provenance may redeem its detached claim. Recompute after each
    /// promotion: making one queue eligible can restore structural support
    /// for another. Receipt order breaks ties between proven lost claims,
    /// never selects an arbitrary still-owned live interval.
    /// A surviving unrooted SCU captures its child until a lawful parent CU,
    /// mode transition, or actual capture loss: no unconditional liveness
    /// is claimed for a client that withholds those requests.
    fn repair_lost_captures(&mut self) {
        loop {
            let eligible = self.active_cus.iter().any(|id| {
                !self.is_synchronized(*id)
                    && self.surfaces[id]
                        .held
                        .iter()
                        .any(|cu| cu.kind == CuKind::Sync && cu.lost_capture.is_some())
            });
            if !eligible {
                return;
            }
            let supported = self.structurally_supported();
            let Some(target) = self
                .active_cus
                .iter()
                .filter(|id| !self.is_synchronized(**id))
                .filter_map(|&id| {
                    let cutoff = supported.0.get(&id).copied().unwrap_or(0);
                    self.surfaces[&id]
                        .held
                        .iter()
                        .find(|cu| {
                            cu.sequence > cutoff
                                && cu.kind == CuKind::Sync
                                && cu.lost_capture.is_some_and(|segment| {
                                    !self.loss_segment_is_captured(id, segment)
                                })
                        })
                        .map(|cu| CuId {
                            sequence: cu.sequence,
                            surface: id,
                        })
                })
                .min()
            else {
                return;
            };
            let cu = self
                .surfaces
                .get_mut(&target.surface)
                .expect("live loss queue")
                .held
                .iter_mut()
                .find(|cu| cu.sequence == target.sequence)
                .expect("live marked CU");
            cu.kind = CuKind::Desync;
            cu.lost_capture = None;
            self.remove_edges_to_converted(&BTreeSet::from([target]));
        }
    }

    /// Derive both native wake duties from the same live queue traversal.
    /// A prepared SCU is neither a cancellation/preparation candidate nor a
    /// DCU head. If every live CU is in this state, only a new receipt or
    /// topology change can make progress; an event-loop sweep cannot.
    pub(super) fn native_commit_work(&self) -> NativeCommitWork<'_> {
        let mut work = NativeCommitWork::default();
        for id in &self.active_cus {
            for cu in &self.surfaces[id].held {
                work.may_advance |=
                    !matches!((cu.kind, &cu.request), (CuKind::Sync, Request::Cached));
                if let Request::Commit { state, .. } = &cu.request {
                    work.fences
                        .extend(state.fences().map(|fd| (cu.sequence, fd)));
                }
            }
        }
        work
    }

    // Preserve the existing meaning: requests still waiting for local cache
    // preparation or desync application, not already prepared SCU snapshots.
    pub fn held_commit_count(&self, id: SurfaceId) -> usize {
        self.surfaces.get(&id).map_or(0, |s| {
            s.held
                .iter()
                .filter(|cu| !matches!(cu.request, Request::Cached))
                .count()
        })
    }

    pub fn commit(&mut self, id: SurfaceId) {
        self.commit_with_slot(id, None)
    }

    pub(crate) fn commit_admitted(&mut self, id: SurfaceId, slot: NativeCuSlot) {
        self.commit_with_slot(id, Some(slot))
    }

    fn commit_with_slot(&mut self, id: SurfaceId, slot: Option<NativeCuSlot>) {
        let Some(s) = self.surfaces.get_mut(&id) else {
            return;
        };
        if s.passive_shell.is_some()
            && (!s.layer_role_active
                || matches!(&s.passive_shell, Some(PassiveShellRoot::Retiring(_))))
        {
            self.retire_passive_shell_root(id);
            return;
        }
        s.commit_received = true;
        let state = s.surface.take_commit_request(true);
        // Reject a captured non-passive request before it can wait on a
        // fence indefinitely. The final graph admission repeats this check.
        if s.passive_shell.is_some() {
            let mut mapped = s.surface.has_contents();
            let preceding_passive = s.held.iter().all(|cu| {
                matches!(&cu.request, Request::Commit { state, .. }
                    if state.passive_shell_input(&mut mapped))
            });
            if state.wait_failed || !preceding_passive || !state.passive_shell_input(&mut mapped) {
                self.retire_passive_shell_root(id);
                drop(state);
                return;
            }
        }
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
        let kind = if self.is_synchronized(id) {
            CuKind::Sync
        } else {
            CuKind::Desync
        };
        let children = self.capture_children(id);
        // Reserve the actual edge set and queue slot before role notification.
        self.commit_sequence += 1;
        let sequence = self.commit_sequence;
        self.surfaces
            .get_mut(&id)
            .expect("live surface")
            .held
            .push_back(HeldCommit {
                sequence,
                kind,
                lost_capture: None,
                children,
                layout,
                request: Request::CollectingRoleState,
                // The outer request owns the reservation while callbacks run:
                // they can synchronously destroy this entry during collection.
                _native_slot: None,
            });
        self.active_cus.insert(id);
        let facts = state.facts(id);
        let observers = self.observer_ids(id);
        // A mutable request observer can destroy this owner and retire its
        // edges. Save the causal wake's live queue identities beforehand;
        // the ordinary cancellation does not authorize a native global sweep.
        let mut cancellation_anchors = BTreeSet::from([id]);
        if !observers.is_empty() {
            let affected = self.causal_queues(&cancellation_anchors);
            cancellation_anchors.extend(affected);
        }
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
            drop(state);
            drop(role_state);
            self.apply_ready_queues(cancellation_anchors);
            return;
        }
        role_state.retain(|(owner, _)| self.has_surface_observer(id, *owner));
        if let Some(restriction) = &self.surfaces[&id].passive_shell {
            let current = matches!(restriction, PassiveShellRoot::Pending(owner)
                if owner.upgrade().is_some_and(|owner| owner.current_for_admission()));
            if !current {
                self.retire_passive_shell_root(id);
                drop(state);
                drop(role_state);
                self.apply_ready_queues(cancellation_anchors);
                return;
            }
        }
        let mut anchors = BTreeSet::from([id]);
        if state.wait_failed {
            // Include the reserved CU's historical endpoints before removing
            // its edges. A request observer may already have moved a child
            // to another root; releasing that claim is still a causal wake.
            let affected = self.causal_queues(&anchors);
            anchors.extend(affected);
            anchors.extend(cancellation_anchors);
        }
        let held = &mut self.surfaces.get_mut(&id).expect("live surface").held;
        let index = held.partition_point(|entry| entry.sequence < sequence);
        debug_assert_eq!(held[index].sequence, sequence);
        debug_assert!(matches!(held[index].request, Request::CollectingRoleState));
        // Even an immediately failed request occupies its slot until this
        // point. Cancellation retires exact claims and dependent cutoffs.
        if state.wait_failed {
            let cancelled = held.remove(index).expect("reserved CU");
            let lost = cancelled.children;
            drop(state);
            drop(role_state);
            retire_empty_queue(id, held, &mut self.active_cus);
            self.record_capture_loss(lost);
            self.repair_lost_captures();
        } else {
            held[index]._native_slot = slot;
            held[index].request = Request::Commit { state, role_state };
        }
        self.apply_ready_queues(anchors);
    }

    fn notify_commit(
        &mut self,
        id: SurfaceId,
        mut role_state: RoleState,
        phase: CommitNotification,
    ) {
        for observer in self.observer_ids(id) {
            if !self.surfaces.contains_key(&id) {
                return;
            }
            if self.observer(id, observer).is_none() {
                continue;
            }
            if let Some(index) = role_state.iter().position(|(owner, _)| *owner == observer) {
                let (_, payload) = role_state.remove(index);
                let InstallRoleState::AfterPublish(continuation) = payload else {
                    unreachable!("local role state must be installed before notification");
                };
                continuation(self, id);
            }
            if !self.surfaces.contains_key(&id) {
                return;
            }
            if let Some(owner) = self.observer(id, observer) {
                match phase {
                    CommitNotification::Cached => owner.on_surface_cached_commit(self, id),
                    CommitNotification::AppliedCached => owner.on_surface_cached_applied(self, id),
                    CommitNotification::Applied => owner.on_surface_commit(self, id),
                }
            }
        }
    }

    pub fn set_commit_behavior(&mut self, id: SubSurfaceId, synchronized: bool) {
        if self
            .roles
            .get(&id)
            .is_none_or(|role| role.synchronized == synchronized)
        {
            return;
        }
        let formerly_synced = if synchronized {
            BTreeSet::new()
        } else {
            self.synced_active_queues()
        };
        let role = self.roles.get_mut(&id).expect("live role");
        role.synchronized = synchronized;
        let child = role.surface;
        if !synchronized {
            self.convert_mode_loss(formerly_synced);
        }
        if let Some(child) = child {
            self.apply_ready_root(child);
        }
    }

    pub fn apply_ready_commits(&mut self) {
        // An explicit native/event-loop wake may sweep every pending queue.
        let anchors = self.active_cus.clone();
        self.apply_ready_queues(anchors);
    }

    fn apply_ready_root(&mut self, surface: SurfaceId) {
        self.apply_ready_queues(BTreeSet::from([surface]));
    }

    fn apply_ready_queues(&mut self, mut anchors: BTreeSet<SurfaceId>) {
        if anchors.is_empty() {
            return;
        }
        if let Some(wakes) = &mut self.deferred_commit_wakes {
            wakes.append(&mut anchors);
            return;
        }
        self.deferred_commit_wakes = Some(BTreeSet::new());
        while !anchors.is_empty() {
            self.drain_content_updates(anchors);
            anchors = std::mem::take(self.deferred_commit_wakes.as_mut().expect("active drain"));
        }
        self.deferred_commit_wakes = None;
    }

    /// An ordinary receipt must not consume unrelated native fence events
    /// before the dispatcher delivers their wake. Admit current live trees
    /// connected to the requested roots by historical exact capture edges
    /// (in either direction). This is only a wake scope, not content authority:
    /// dependency_prefixes still decides which CUs can actually apply.
    fn causal_queues(&self, anchors: &BTreeSet<SurfaceId>) -> BTreeSet<SurfaceId> {
        // A native sweep, or a repeat of this drain, can already name every
        // live queue. Historical edges cannot widen that scope. Check the
        // current index again on reentry: callbacks can enqueue other roots.
        if self.active_cus.is_subset(anchors) {
            return self.active_cus.clone();
        }
        // A standalone toplevel cannot be the target of an old capture if
        // it has never held either child role. With no current descendants
        // or retained outgoing captures, no other queue can share its wake.
        if anchors.len() == 1
            && let Some(&id) = anchors.first()
        {
            let Some(s) = self.surfaces.get(&id) else {
                return BTreeSet::new();
            };
            if !s.had_subsurface_role
                && !s.had_status_role
                && s.pending_layout.len() == 1
                && s.held.iter().all(|cu| cu.children.is_empty())
            {
                return (!s.held.is_empty()).then_some(id).into_iter().collect();
            }
        }
        let live_root = |mut id| {
            while let Some(parent) = self
                .parent_surface(id)
                .filter(|p| self.surfaces.contains_key(p))
            {
                id = parent;
            }
            id
        };
        let roots: BTreeMap<_, _> = self
            .active_cus
            .iter()
            .copied()
            .map(|id| (id, live_root(id)))
            .collect();
        let mut adjacent: BTreeMap<SurfaceId, BTreeSet<SurfaceId>> = BTreeMap::new();
        for (&owner, &owner_root) in &roots {
            for edge in self.surfaces[&owner]
                .held
                .iter()
                .flat_map(|cu| cu.children.iter())
            {
                if let Some(&target_root) = roots.get(&edge.surface) {
                    if target_root != owner_root {
                        adjacent.entry(owner_root).or_default().insert(target_root);
                        adjacent.entry(target_root).or_default().insert(owner_root);
                    }
                }
            }
        }
        let mut selected = BTreeSet::new();
        let mut todo: Vec<_> = anchors
            .iter()
            .copied()
            .filter(|id| self.surfaces.contains_key(id))
            .map(live_root)
            .collect();
        while let Some(root) = todo.pop() {
            if selected.insert(root) {
                if let Some(neighbors) = adjacent.get(&root) {
                    todo.extend(neighbors.iter().copied());
                }
            }
        }
        roots
            .into_iter()
            .filter_map(|(id, root)| selected.contains(&root).then_some(id))
            .collect()
    }

    fn cancel_failed_updates(&mut self, scope: &BTreeSet<SurfaceId>) {
        let active: Vec<_> = scope.iter().copied().collect();
        let mut cancelled = false;
        let mut lost = Vec::new();
        let mut failed_passive = BTreeSet::new();
        for id in active {
            let surface = self.surfaces.get_mut(&id).expect("indexed queue");
            let passive = surface.passive_shell.is_some();
            let held = &mut surface.held;
            held.retain_mut(|cu| {
                if let Request::Commit { state, .. } = &mut cu.request {
                    state.is_ready(); // also sheds signalled watch FDs
                    if state.wait_failed {
                        cancelled = true;
                        if passive {
                            failed_passive.insert(id);
                        }
                        lost.extend(cu.children.iter().copied());
                        return false;
                    }
                }
                true
            });
            retire_empty_queue(id, held, &mut self.active_cus);
        }
        if cancelled {
            self.record_capture_loss(lost);
            self.repair_lost_captures();
        }
        // A failed passive bootstrap CU cannot be mapped by a later
        // speculative handshake state. Retire only these actual marked
        // roots before any newer CU or mapping can publish.
        for root in failed_passive {
            self.retire_passive_shell_root(root);
        }
    }

    fn batch_ready(&mut self, batch: &CommitPrefixes) -> bool {
        batch.0.iter().all(|(id, cutoff)| {
            self.surfaces.get_mut(id).is_some_and(|s| {
                s.held
                    .iter_mut()
                    .take_while(|cu| cu.sequence <= *cutoff)
                    .all(HeldCommit::is_ready)
            })
        })
    }

    /// Ready unclaimed adjacent SCUs may compact into the one existing cache.
    /// Once captured, its cutoff is frozen until an admitted graph consumes it.
    fn prepare_one_sync_cache(&mut self, scope: &BTreeSet<SurfaceId>) -> bool {
        let candidates: Vec<_> =
            scope
                .iter()
                .filter_map(|&id| {
                    let surface = self.surfaces.get(&id)?;
                    if surface.passive_shell.is_some() {
                        return None;
                    }
                    let held = &surface.held;
                    let index = usize::from(matches!(held.front()?.request, Request::Cached));
                    let cu = held.get(index)?;
                    if index == 1 {
                        let previous = CuId {
                            sequence: held[0].sequence,
                            surface: id,
                        };
                        if held[0].kind != CuKind::Sync
                            || held[0].lost_capture != cu.lost_capture
                            || self.protected_cutoff(previous, Some(cu.sequence))
                        {
                            return None;
                        }
                    }
                    // Double-buffered role payloads are installation duties,
                    // not cache notifications. Keep them intact until the
                    // graph actually applies; do not compact them away.
                    (cu.kind == CuKind::Sync && matches!(&cu.request, Request::Commit { role_state, .. } if role_state.is_empty())
                        && self.prefix_viewport_error(id, cu.sequence) == ViewportError::None)
                        .then_some((
                            CuId {
                                sequence: cu.sequence,
                                surface: id,
                            },
                            index,
                        ))
                })
                .collect();
        for (target, index) in candidates {
            let closure = self.dependency_prefixes([target]);
            if !self.batch_ready(&closure) {
                continue;
            }
            let s = self
                .surfaces
                .get_mut(&target.surface)
                .expect("indexed queue");
            let Request::Commit {
                mut state,
                role_state,
            } = std::mem::replace(&mut s.held[index].request, Request::Cached)
            else {
                unreachable!()
            };
            s.surface.apply_commit(&mut state);
            if index == 1 {
                let previous = s.held.pop_front().expect("prepared unclaimed prefix");
                // The newer prefix inherits every dependency of the replaced
                // predecessor. Old placement is superseded, not reapplied.
                s.held[0].children.extend(previous.children);
                // A greater cutoff reaches older content, but the older
                // *exact capture* still owns its release/recapture interval.
                // Keep both live cuts, removing only identical edges; the
                // normal prefix pruning removes consumed/empty cuts.
                s.held[0].children.sort_unstable();
                s.held[0].children.dedup();
            }
            self.notify_commit(target.surface, role_state, CommitNotification::Cached);
            return true;
        }
        false
    }

    fn drain_content_updates(&mut self, mut anchors: BTreeSet<SurfaceId>) {
        let mut rejected = BTreeSet::new();
        loop {
            let scope = self.causal_queues(&anchors);
            // Remember queues encountered by this causal wake. Consuming an
            // edge (or destroying/reparenting its role) may disconnect a
            // successor which this very wake enabled. Resolve live roots
            // again after every callback instead of holding stale topology.
            anchors.extend(scope.iter().copied());
            self.cancel_failed_updates(&scope);
            if self.prepare_one_sync_cache(&scope) {
                continue;
            }
            let mut candidates: Vec<_> = scope
                .iter()
                .filter_map(|&id| {
                    let head = self.surfaces.get(&id)?.held.front()?;
                    (head.kind == CuKind::Desync).then_some(CuId {
                        sequence: head.sequence,
                        surface: id,
                    })
                })
                .collect();
            candidates.sort_unstable();
            let mut advanced = false;
            for candidate in candidates {
                if rejected.contains(&candidate) {
                    continue;
                }
                match self.admit_candidate(candidate) {
                    Err(AdmissionBlocked::Waiting) => continue,
                    Err(AdmissionBlocked::Rejected) => {
                        rejected.insert(candidate);
                        continue;
                    }
                    Err(AdmissionBlocked::Changed) => {
                        rejected.insert(candidate);
                        advanced = true; // reconsider newly independent heads
                        break;
                    }
                    Ok(batch) => {
                        self.apply_batch(batch);
                        rejected.clear();
                        advanced = true;
                        break;
                    }
                }
            }
            if !advanced {
                break;
            }
        }
    }

    /// Keep the complete existing check at the sole boundary between a
    /// structural dependency selection and active-content publication.
    fn admit_candidate(&mut self, candidate: CuId) -> Result<AdmittedBatch, AdmissionBlocked> {
        let batch = self.dependency_prefixes([candidate]);
        if batch.0.get(&candidate.surface) != Some(&candidate.sequence) {
            return Err(AdmissionBlocked::Waiting);
        }
        if !self.batch_ready(&batch) {
            // The readiness poll itself can discover a failed fence after
            // the earlier cancellation sweep. Resolve a marked root now,
            // without waiting on an already consumed terminal watch.
            let failed_root = batch.0.iter().find_map(|(&id, &cutoff)| {
                let s = self.surfaces.get(&id)?;
                (s.passive_shell.is_some() && s.held.iter()
                    .take_while(|cu| cu.sequence <= cutoff)
                    .any(|cu| matches!(&cu.request, Request::Commit { state, .. } if state.wait_failed)))
                    .then_some(id)
            });
            if let Some(root) = failed_root {
                self.retire_passive_shell_root(root);
                return Err(AdmissionBlocked::Changed);
            }
            return Err(AdmissionBlocked::Waiting);
        }
        let valid = self.validate_batch(&batch);
        // A mutable validation observer may destroy a surface or change
        // mode. Do not publish a stale dependency selection, even if the
        // callback itself returned a positive state validation.
        if self.dependency_prefixes([candidate]) != batch {
            return Err(AdmissionBlocked::Changed);
        }
        if !valid {
            if let Some(root) = batch
                .0
                .keys()
                .copied()
                .find(|id| self.is_passive_shell_root(*id))
            {
                self.retire_passive_shell_root(root);
                return Err(AdmissionBlocked::Changed);
            }
            return Err(AdmissionBlocked::Rejected);
        }
        // Recheck the exact captured passive root after every mutable
        // observer and the dependency recheck, with no callback on success.
        if let Some(root) = self.invalid_passive_shell_root(&batch) {
            self.retire_passive_shell_root(root);
            return Err(AdmissionBlocked::Changed);
        }
        Ok(AdmittedBatch(batch))
    }

    fn invalid_passive_shell_root(&self, batch: &CommitPrefixes) -> Option<SurfaceId> {
        for (&id, &cutoff) in &batch.0 {
            let Some(s) = self.surfaces.get(&id) else {
                continue;
            };
            let Some(restriction) = &s.passive_shell else {
                continue;
            };
            let PassiveShellRoot::Pending(owner) = restriction else {
                return Some(id);
            };
            if !owner
                .upgrade()
                .is_some_and(|owner| owner.current_for_admission())
                || !s.layer_role_active
                || !self
                    .shell_bootstrap_facts(id)
                    .is_some_and(|facts| facts.isolated_tree)
                || !s.managed_status_slots.is_empty()
            {
                return Some(id);
            }
            let mut mapped = s.surface.has_contents();
            for cu in s.held.iter().take_while(|cu| cu.sequence <= cutoff) {
                let Request::Commit { state, .. } = &cu.request else {
                    return Some(id);
                };
                if cu.kind != CuKind::Desync
                    || !cu.children.is_empty()
                    || !matches!(cu.layout.as_slice(), [CapturedPlacement::Parent])
                    || !state.passive_shell_input(&mut mapped)
                {
                    return Some(id);
                }
            }
        }
        None
    }

    fn prefix_viewport_error(&self, id: SurfaceId, cutoff: u64) -> ViewportError {
        let s = &self.surfaces[&id];
        s.surface.projected_viewport_error(
            s.held
                .iter()
                .take_while(|cu| cu.sequence <= cutoff)
                .filter_map(|cu| match &cu.request {
                    Request::Commit { state, .. } => Some(state),
                    _ => None,
                }),
        )
    }

    fn validate_batch(&mut self, batch: &CommitPrefixes) -> bool {
        for (&id, &cutoff) in &batch.0 {
            if !self.surfaces.contains_key(&id) {
                return false;
            }
            let viewport = self.prefix_viewport_error(id, cutoff);
            for observer in self.observer_ids(id) {
                if !self.surfaces.contains_key(&id) {
                    return false;
                }
                if let Some(owner) = self.observer(id, observer) {
                    if !owner.on_surface_state_applying(self, id, viewport) {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn apply_batch(&mut self, AdmittedBatch(batch): AdmittedBatch) {
        let mut repaint = batch.0.keys().any(|&id| self.effectively_visible(id));
        let mut notifications = Vec::new();
        let mut layout_changes = Vec::new();
        let mut attached = BTreeSet::new();
        let mut changed_colors = Vec::new();
        // Admit each exact prefix, before any observer sees the publication.
        for (&id, &cutoff) in &batch.0 {
            let s = self.surfaces.get_mut(&id).expect("validated live surface");
            let mut layout = Vec::new();
            while s.held.front().is_some_and(|cu| cu.sequence <= cutoff) {
                let cu = s.held.pop_front().expect("admitted prefix");
                layout = cu.layout;
                match cu.request {
                    Request::Commit {
                        mut state,
                        role_state,
                    } => {
                        s.surface.apply_commit(&mut state);
                        notifications.push((
                            cu.sequence,
                            id,
                            role_state,
                            CommitNotification::Applied,
                        ));
                    }
                    Request::Cached => notifications.push((
                        cu.sequence,
                        id,
                        RoleState::default(),
                        CommitNotification::AppliedCached,
                    )),
                    Request::CollectingRoleState => {
                        unreachable!("uncollected CU cannot be admitted")
                    }
                }
            }
            retire_empty_queue(id, &mut s.held, &mut self.active_cus);
            let attaching = s.surface.cached_attachment_pending();
            if attaching {
                s.moved_ahead_of_content = false;
                attached.insert(id);
            }
            let previous_color = s.surface.color_description();
            s.surface.apply_cached_state();
            if previous_color != s.surface.color_description() {
                changed_colors.push(id);
            }
            let mut layout: Vec<_> = layout
                .into_iter()
                .filter_map(|entry| entry.resolve(id, &self.roles))
                .collect();
            if !s.managed_status_slots.is_empty() {
                layout.retain(|e| !s.managed_status_slots.contains_key(&e.surface));
                layout.extend(
                    s.managed_status_slots
                        .iter()
                        .map(|(&surface, &position)| SubSurfaceEntry { surface, position }),
                );
            }
            let old = std::mem::replace(&mut s.layout, layout.clone());
            layout_changes.push((id, old, layout));
        }
        // All local content state belongs to the admitted graph. Install
        // every surviving pure local role payload in CU order before any
        // observer is allowed to inspect publication. Keep effectful
        // continuations paired with their own notification, including two
        // distinct captures by the same owner.
        notifications.sort_unstable_by_key(|(sequence, _, _, _)| *sequence);
        for (_, id, role_state, _) in &mut notifications {
            for (observer, payload) in std::mem::take(role_state) {
                match payload {
                    InstallRoleState::StateOnly(install) => {
                        if self.has_surface_observer(*id, observer) {
                            install(*id);
                        }
                    }
                    effect @ InstallRoleState::AfterPublish(_) => {
                        role_state.push((observer, effect))
                    }
                }
            }
        }
        for &id in &attached {
            let s = &self.surfaces[&id];
            if let Some(node) = &s.node {
                node.with(|node| {
                    if let Some(surface_node) = node.behavior::<SurfaceNode>() {
                        surface_node.commit_buffer(s.surface.buffer());
                    }
                });
            }
        }
        // Buffers are now applied. Separately publish parent-owned coordinates
        // only for still-live role incarnations in the captured layout.
        for (id, old, new) in layout_changes {
            for entry in &new {
                if entry.surface == id {
                    continue;
                }
                if !old.iter().any(|previous| previous.surface == entry.surface) {
                    self.attach_scene_subsurface(entry.surface, id);
                }
                let ahead = !attached.contains(&entry.surface)
                    && !self.is_synchronized(entry.surface)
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
        }
        let roots: BTreeSet<_> = batch.0.keys().map(|&id| self.root_surface(id)).collect();
        for root in roots {
            self.update_hit_regions(root);
            self.update_mapping(root);
        }
        repaint |= batch.0.keys().any(|&id| self.effectively_visible(id));
        self.prune_applied_edges(&batch);
        // Nothing after here can publish another CU until the owner finishes
        // all external callbacks for this graph.
        if repaint {
            self.schedule_repaint(false);
        }
        for id in changed_colors {
            for observer in self.observer_ids(id) {
                if !self.surfaces.contains_key(&id) {
                    break;
                }
                if let Some(owner) = self.observer(id, observer) {
                    owner.on_surface_color_description_changed(self, id);
                }
            }
        }
        for (_, id, role_state, phase) in notifications {
            self.notify_commit(id, role_state, phase);
        }
    }

    pub fn sub_surface_stack(&self, id: SurfaceId) -> Option<&[SubSurfaceEntry]> {
        self.surfaces.get(&id).map(|s| s.layout.as_slice())
    }
    /// Sample the real pending and committed tree while the existing
    /// dispatcher owns it. The role owner must independently validate its
    /// native supervisor, output, layer spec and parent/popup rules and
    /// withhold effects before publishing; the facts grant nothing.
    pub fn shell_bootstrap_facts(&self, id: SurfaceId) -> Option<ShellBootstrapFacts> {
        let state = self.surfaces.get(&id)?;
        let only_root =
            |layout: &[SubSurfaceEntry]| matches!(layout, [entry] if entry.surface == id);
        Some(ShellBootstrapFacts {
            root: id,
            has_role: self.has_role(id),
            virgin_history: !state.commit_received && !state.role_or_tree_used,
            isolated_tree: self.parent_surface(id).is_none()
                && only_root(&state.pending_layout)
                && only_root(&state.layout)
                && state.held.iter().all(|cu| cu.children.is_empty()),
            held_commits: state.held.len(),
            has_contents: state.surface.has_contents(),
            pending_attachment: state.surface.pending_attachment(),
            pending_input_empty: state.surface.pending_input_region().map(|r| r.is_empty()),
            committed_input_empty: state.surface.input_region().map(|r| r.is_empty()),
        })
    }
    /// Install restrictions on a fresh virgin root. The native owner,
    /// not this marker, admits the supervisor/session and exact output.
    pub(crate) fn prepare_passive_shell_root(
        &mut self,
        id: SurfaceId,
        owner: &Rc<dyn PassiveShellRootOwner>,
    ) -> bool {
        let Some(facts) = self.shell_bootstrap_facts(id) else {
            return false;
        };
        if facts.has_role
            || !facts.virgin_history
            || !facts.isolated_tree
            || facts.held_commits != 0
            || facts.has_contents
            || facts.pending_attachment.is_some()
            || facts.pending_input_empty == Some(false)
            || facts.committed_input_empty == Some(false)
        {
            return false;
        }
        let state = self.surfaces.get_mut(&id).expect("live root");
        if !state.managed_status_slots.is_empty() {
            return false;
        }
        state.role_or_tree_used = true;
        state.passive_shell = Some(PassiveShellRoot::Pending(Rc::downgrade(owner)));
        true
    }

    pub(crate) fn is_passive_shell_root(&self, id: SurfaceId) -> bool {
        self.surfaces
            .get(&id)
            .is_some_and(|s| s.passive_shell.is_some())
    }

    /// A prepared root never returns to ordinary content admission. The
    /// original resource keeps its non-reused SurfaceId until wire destroy;
    /// retire the compositor surface through its existing complete cleanup.
    pub(crate) fn retire_passive_shell_root(&mut self, id: SurfaceId) -> bool {
        let Some(state) = self.surfaces.get_mut(&id) else {
            return false;
        };
        let Some(PassiveShellRoot::Pending(owner)) = &state.passive_shell else {
            return false;
        };
        let owner = owner.clone();
        state.passive_shell = Some(PassiveShellRoot::Retiring(owner.clone()));
        let owner = owner.upgrade();
        if let Some(owner) = &owner {
            owner.mark_retired();
            owner.close_layer(self);
        }
        self.destroy_surface(id);
        true
    }

    fn withdraw_passive_shell_pair(&mut self, child: SurfaceId, parent: SurfaceId) -> bool {
        let child_pending = self.is_passive_shell_root(child);
        let parent_pending = self.is_passive_shell_root(parent);
        if child_pending {
            self.retire_passive_shell_root(child);
        }
        if parent_pending && parent != child {
            self.retire_passive_shell_root(parent);
        }
        child_pending || parent_pending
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
    pub(super) fn live_surface_bounds(&self) -> Option<(SurfaceId, SurfaceId)> {
        Some((
            *self.surfaces.first_key_value()?.0,
            *self.surfaces.last_key_value()?.0,
        ))
    }

    pub(super) fn callback_owner_after(
        &self,
        after: SurfaceId,
        through: SurfaceId,
        generation: u64,
    ) -> Option<SurfaceId> {
        use std::ops::Bound::{Excluded, Included};
        self.surfaces
            .range((Excluded(after), Included(through)))
            .find_map(|(&id, state)| {
                (state.surface.submitted_callback_generation() == Some(generation)).then_some(id)
            })
    }

    pub(super) fn restore_discarded_callbacks(&mut self, generations: &[u64]) -> bool {
        let mut restored = false;
        for state in self.surfaces.values_mut() {
            if let Some(generation) = state.surface.submitted_callback_generation()
                && generations.contains(&generation)
            {
                state.surface.frame_discarded(generation);
                restored = true;
            }
        }
        restored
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
            if !state.surface.has_contents() {
                continue;
            }
            let pending_callbacks = state.surface.committed_frame_callback_count() != 0;
            let Some(Some(pending_feedback)) = node.with(|node| {
                let pending_feedback = node
                    .behavior::<SurfaceNode>()
                    .and_then(|node| node.presentation_content())
                    .is_some_and(|content| content.is_pending());
                // Only an actual current obligation can demand a view.
                // Avoid mapping/ancestor geometry for all clean surfaces.
                ((pending_callbacks || pending_feedback)
                    && self.is_mapped(id)
                    && intersects_frame_view(node, viewport))
                .then_some(pending_feedback)
            }) else {
                continue;
            };
            if !coverage.covered(node) || self.visible_extra(node, VisibilityUse::FrameCallbacks) {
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
                (state.surface.committed_frame_callback_count() != 0
                    && self.is_mapped(id)
                    && node
                        .with(|node| intersects_frame_view(node, viewport))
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
mod admission_tests {
    use super::*;
    use crate::compositor::surface_observer::ReceivedCommit;

    struct PendingRole(bool);
    impl SurfaceObserver for PendingRole {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn capture_role_state(&self, _: ReceivedCommit) -> Option<InstallRoleState> {
            Some(InstallRoleState::StateOnly(Box::new(|_| {
                panic!("cancelled role installed")
            })))
        }
        fn on_surface_commit_requested(&self, tree: &mut SurfaceHierarchy, commit: ReceivedCommit) {
            if self.0 {
                tree.destroy_surface(commit.surface)
            }
        }
    }

    #[test]
    fn reservation_survives_reentrant_and_queued_request_cancellation() {
        for destroy_during_collection in [true, false] {
            let mut tree = SurfaceHierarchy::default();
            let parent = tree.create_surface();
            let child = tree.create_surface();
            tree.create_subsurface(child, parent).unwrap();
            let observer: Rc<dyn SurfaceObserver> = Rc::new(PendingRole(destroy_during_collection));
            tree.add_surface_observer(child, &observer).unwrap();
            let budget = Rc::new(NativeCuBudget::default());
            let limit = NonZeroUsize::MIN;
            let cancelled = Rc::new(Cell::new(false));
            tree.surface_mut(child).unwrap().request_frame_callback({
                let (budget, cancelled) = (budget.clone(), cancelled.clone());
                move |done| {
                    assert_eq!(done, None);
                    assert!(
                        budget.reserve(limit).is_none(),
                        "released inside cancellation"
                    );
                    cancelled.set(true);
                }
            });
            tree.commit_admitted(child, budget.reserve(limit).unwrap());
            if !destroy_during_collection {
                assert!(!cancelled.get());
                tree.destroy_surface(child);
            }
            assert!(cancelled.get());
            assert!(budget.reserve(limit).is_some());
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

    pub(super) fn shm(byte: u8) -> Rc<dyn SurfaceBuffer> {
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
    #[test]
    fn either_detached_status_endpoint_wakes_the_pending_child_successor() {
        for wake_child in [true, false] {
            let mut tree = SurfaceHierarchy::default();
            let parent = tree.create_surface();
            let child = tree.create_surface();
            assert!(tree.claim_status_role(child));
            let role = tree.create_status_subsurface(child, parent, false).unwrap();

            let first = shm(1);
            let last = shm(2);
            let (reader, mut writer) = std::io::pipe().unwrap();
            attach(&mut tree, child, &first);
            tree.surface_mut(child)
                .unwrap()
                .set_acquire_fence(SyncFence::new(reader.into()));
            tree.commit(child);
            tree.commit(parent); // captures the blocked child
            tree.destroy_subsurface(role);
            attach(&mut tree, child, &last);
            tree.commit(child);
            assert!(!tree.surface(child).unwrap().has_contents());

            writer.write_all(&[1]).unwrap();
            tree.commit(if wake_child { child } else { parent });
            assert!(Rc::ptr_eq(
                &tree.surface(child).unwrap().buffer().unwrap(),
                &last
            ));
        }
    }

    #[test]
    fn independent_admission_preserves_the_captured_sibling_cutoffs() {
        let mut tree = SurfaceHierarchy::default();
        let parent = tree.create_surface();
        let a = tree.create_surface();
        let b = tree.create_surface();
        let independent = tree.create_surface();
        tree.create_subsurface(a, parent).unwrap();
        tree.create_subsurface(b, parent).unwrap();
        let mut captures = Vec::new();
        let mut children = Vec::new();
        // Receive in reverse stacking order; capture order is not layout.
        for (id, byte) in [(b, 1), (a, 2)] {
            let buffer = shm(byte);
            let (reader, writer) = std::io::pipe().unwrap();
            attach(&mut tree, id, &buffer);
            tree.surface_mut(id)
                .unwrap()
                .set_acquire_fence(SyncFence::new(reader.into()));
            tree.commit(id);
            captures.push(CuId {
                sequence: tree.surfaces[&id].held[0].sequence,
                surface: id,
            });
            children.push((id, buffer, writer));
        }
        tree.commit(parent);
        assert_eq!(tree.surfaces[&parent].held[0].children, captures);
        let own = shm(3);
        attach(&mut tree, independent, &own);
        tree.commit(independent);
        assert!(Rc::ptr_eq(
            &tree.surface(independent).unwrap().buffer().unwrap(),
            &own
        ));
        assert_eq!(tree.surfaces[&parent].held[0].children, captures);
        for (id, _, writer) in &mut children {
            assert!(!tree.surface(*id).unwrap().has_contents());
            writer.write_all(&[1]).unwrap();
        }
        tree.apply_ready_commits();
        for (id, buffer, _) in children {
            assert!(Rc::ptr_eq(
                &tree.surface(id).unwrap().buffer().unwrap(),
                &buffer
            ));
        }
        assert!(tree.active_cus.is_empty());
    }

    #[test]
    fn detached_child_admission_prunes_a_second_projected_capture() {
        for status in [false, true] {
            let mut tree = SurfaceHierarchy::default();
            let first = tree.create_surface();
            let second = tree.create_surface();
            let child = tree.create_surface();
            let bind = |tree: &mut SurfaceHierarchy, parent| {
                if status {
                    tree.create_status_subsurface(child, parent, false)
                } else {
                    tree.create_subsurface(child, parent)
                }
                .unwrap()
            };
            if status {
                assert!(tree.claim_status_role(child));
            }
            let role = bind(&mut tree, first);
            let fenced = |tree: &mut SurfaceHierarchy, id, buffer| {
                let (reader, writer) = std::io::pipe().unwrap();
                attach(tree, id, buffer);
                tree.surface_mut(id)
                    .unwrap()
                    .set_acquire_fence(SyncFence::new(reader.into()));
                tree.commit(id);
                writer
            };
            let old = shm(1);
            let mut old_fence = fenced(&mut tree, child, &old);
            tree.commit(first);
            let retained = tree.surfaces[&first].held[0].children.clone();
            tree.destroy_subsurface(role);
            let role = bind(&mut tree, second);
            let cancelled = shm(2);
            let cancelled_fence = fenced(&mut tree, child, &cancelled);
            let owner = shm(3);
            let mut owner_fence = fenced(&mut tree, second, &owner);
            drop(cancelled_fence);
            tree.apply_ready_commits(); // both edges now name the surviving prefix
            assert_eq!(tree.surfaces[&second].held[0].children, retained);
            tree.destroy_subsurface(role);
            assert!(tree.parent_surface(child).is_none());
            old_fence.write_all(&[1]).unwrap();
            tree.apply_ready_commits();
            assert!(Rc::ptr_eq(
                &tree.surface(child).unwrap().buffer().unwrap(),
                &old
            ));
            assert!(!tree.surface(second).unwrap().has_contents());
            assert!(tree.surfaces[&second].held[0].children.is_empty());
            owner_fence.write_all(&[1]).unwrap();
            tree.apply_ready_commits();
            assert!(Rc::ptr_eq(
                &tree.surface(second).unwrap().buffer().unwrap(),
                &owner
            ));
            assert!(tree.active_cus.is_empty());
        }
    }

    #[test]
    fn cancelled_child_tails_project_to_one_surviving_exact_cutoff() {
        let mut tree = SurfaceHierarchy::default();
        let root = tree.create_surface();
        let c = tree.create_surface();
        let g = tree.create_surface();
        tree.create_subsurface(c, root).unwrap();
        tree.create_subsurface(g, c).unwrap();
        let g1 = shm(1);
        attach(&mut tree, g, &g1);
        tree.commit(g);
        tree.commit(c);
        let original = tree.surfaces[&g].held.front().unwrap().sequence;
        let expected = CuId {
            sequence: original,
            surface: g,
        };
        for i in 2..66 {
            let failed = shm(i);
            let (reader, writer) = std::io::pipe().unwrap();
            attach(&mut tree, g, &failed);
            tree.surface_mut(g)
                .unwrap()
                .set_acquire_fence(SyncFence::new(reader.into()));
            tree.commit(g);
            tree.commit(c); // captured but not ready G_i
            drop(writer); // failure cancels G_i but G1 predecessor survives
            tree.apply_ready_commits();
            assert!(failed.buffer().is_released());
            assert!(!g1.buffer().is_released());
            assert_eq!(tree.surfaces[&c].held[0].children, vec![expected]);
            assert_eq!(tree.surfaces[&g].held[0].sequence, original);
            assert_eq!(
                queue_footprint(&tree),
                QueueFootprint {
                    slots: 2,
                    cached: 2,
                    child_edges: 1,
                    placements: 3,
                    ..Default::default()
                }
            );
        }
        tree.commit(root);
        assert!(Rc::ptr_eq(&tree.surface(g).unwrap().buffer().unwrap(), &g1));
        assert!(tree.active_cus.is_empty());
    }

    #[derive(Debug, Default, PartialEq, Eq)]
    struct QueueFootprint {
        slots: usize,
        collecting: usize,
        cached: usize,
        child_edges: usize,
        placements: usize,
        watch_fds: usize,
    }

    // Logical entries, not allocation bytes. Destroying owners retain their
    // queues; poll interests exclude acquire fds held by cached/stack state.
    fn queue_footprint(tree: &SurfaceHierarchy) -> QueueFootprint {
        let mut used = QueueFootprint::default();
        for cu in tree
            .surfaces
            .values()
            .chain(tree.destroying.values())
            .flat_map(|s| &s.held)
        {
            used.slots += 1;
            used.child_edges += cu.children.len();
            used.placements += cu.layout.len();
            match &cu.request {
                Request::CollectingRoleState => used.collecting += 1,
                Request::Cached => used.cached += 1,
                Request::Commit { state, .. } => used.watch_fds += state.fences().count(),
            }
        }
        used
    }

    #[test]
    fn cached_children_and_their_blocked_parent_retain_distinct_queue_resources() {
        for width in [1, 8, 32] {
            let mut tree = SurfaceHierarchy::default();
            let root = tree.create_surface();
            let kids: Vec<_> = (0..width)
                .map(|_| {
                    let child = tree.create_surface();
                    tree.create_subsurface(child, root).unwrap();
                    for _ in 0..3 {
                        tree.surface_mut(child)
                            .unwrap()
                            .request_frame_callback(|_| {});
                        tree.commit(child);
                    }
                    // Prepared slots aren't waits. The surface cache owns the callbacks.
                    assert_eq!(tree.held_commit_count(child), 0);
                    child
                })
                .collect();
            let buf = shm(1);
            let (reader, mut writer) = std::io::pipe().unwrap();
            attach(&mut tree, root, &buf);
            tree.surface_mut(root)
                .unwrap()
                .set_acquire_fence(SyncFence::new(reader.into()));
            tree.commit(root);
            assert_eq!(
                queue_footprint(&tree),
                QueueFootprint {
                    slots: width + 1,
                    cached: width,
                    child_edges: width,
                    placements: width * 2 + 1,
                    watch_fds: 1,
                    collecting: 0,
                }
            );
            writer.write_all(&[1]).unwrap();
            tree.apply_ready_commits();
            assert_eq!(queue_footprint(&tree), QueueFootprint::default());
            for child in kids {
                assert_eq!(
                    tree.surface(child)
                        .unwrap()
                        .committed_frame_callback_count(),
                    3
                );
            }
        }
    }

    #[test]
    fn destroying_a_collecting_owner_releases_the_queue_before_the_stack_request() {
        use crate::compositor::surface_observer::ReceivedCommit;
        struct Destroy {
            held: Rc<dyn SurfaceBuffer>,
            collecting: Rc<dyn SurfaceBuffer>,
        }
        impl SurfaceObserver for Destroy {
            fn on_surface_commit_requested(
                &self,
                tree: &mut SurfaceHierarchy,
                facts: ReceivedCommit,
            ) {
                assert!(facts.attached_buffer);
                tree.destroy_surface(facts.surface);
                assert!(self.held.buffer().is_released());
                assert!(!self.collecting.buffer().is_released());
            }
            fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, id: SurfaceId) {
                assert!(tree.surface(id).is_none());
                assert_eq!(
                    queue_footprint(tree),
                    QueueFootprint {
                        slots: 2,
                        collecting: 1,
                        placements: 2,
                        watch_fds: 1,
                        ..Default::default()
                    }
                );
                assert!(!self.held.buffer().is_released());
                assert!(!self.collecting.buffer().is_released());
            }
        }
        let mut tree = SurfaceHierarchy::default();
        let id = tree.create_surface();
        let held = shm(1);
        let collecting = shm(2);
        let (reader, mut writer) = std::io::pipe().unwrap();
        attach(&mut tree, id, &held);
        tree.surface_mut(id)
            .unwrap()
            .set_acquire_fence(SyncFence::new(reader.into()));
        tree.commit(id);
        let observer: Rc<dyn SurfaceObserver> = Rc::new(Destroy {
            held,
            collecting: collecting.clone(),
        });
        tree.add_surface_observer(id, &observer).unwrap();
        attach(&mut tree, id, &collecting);
        tree.commit(id);
        assert!(collecting.buffer().is_released());
        assert_eq!(queue_footprint(&tree), QueueFootprint::default());
        assert_eq!(
            writer.write(&[1]).unwrap_err().kind(),
            std::io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn draining_or_cancelling_a_burst_retains_only_small_queue_storage() {
        for apply in [true, false] {
            let mut tree = SurfaceHierarchy::default();
            let id = tree.create_surface();
            tree.commit(id);
            let steady = tree.surfaces[&id].held.capacity();
            assert!(steady > 0, "keep an allocation for ordinary commits");

            let buf = shm(1);
            let (reader, mut writer) = std::io::pipe().unwrap();
            for _ in 0..32 {
                attach(&mut tree, id, &buf);
                let fence = SyncFence::new(reader.try_clone().unwrap().into());
                tree.surface_mut(id).unwrap().set_acquire_fence(fence);
                tree.commit(id);
            }
            assert_eq!(tree.surfaces[&id].held.len(), 32);
            if apply {
                writer.write_all(&[1]).unwrap();
            } else {
                drop(writer);
            }
            tree.apply_ready_commits();
            let s = &tree.surfaces[&id];
            assert_eq!(s.surface.buffer().is_some(), apply);
            assert!(s.held.is_empty());
            let retained = s.held.capacity();
            assert!(
                (1..=2).contains(&retained),
                "empty queue retained {retained} slots"
            );
            for _ in 0..3 {
                tree.commit(id);
                assert_eq!(tree.surfaces[&id].held.capacity(), retained);
            }
        }
    }
}

#[cfg(test)]
mod frame_demand_tests {
    use super::texture_upload_debt_tests::shm;
    use super::*;
    use crate::scene::scene::Scene;

    fn previous_demands(tree: &SurfaceHierarchy, viewport: Rect) -> (bool, bool) {
        let mut coverage = ViewportCoverage::new(viewport);
        let mut callbacks = false;
        let mut feedback = false;
        for (&id, state) in &tree.surfaces {
            let Some(node) = state.node.as_ref() else {
                continue;
            };
            if !tree.is_mapped(id) {
                continue;
            }
            let Some((eligible, pending_feedback)) = node.with(|node| {
                (
                    intersects_frame_view(node, viewport),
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
                    || tree.visible_extra(node, VisibilityUse::FrameCallbacks))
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

    fn check(tree: &SurfaceHierarchy, viewport: Rect, expected: (bool, bool), reads: usize) {
        FRAME_GEOMETRY_READS.set(0);
        assert_eq!(tree.frame_demands(viewport), expected);
        assert_eq!(FRAME_GEOMETRY_READS.get(), reads);
        FRAME_GEOMETRY_READS.set(0);
        assert_eq!(previous_demands(tree, viewport), expected);
        assert_eq!(FRAME_GEOMETRY_READS.get(), 128);
    }

    #[test]
    fn output_demand_visits_geometry_only_for_current_obligations() {
        let scene = Scene::default();
        let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
        let buffer = shm(12);
        let left = Rect::new(0, 0, 100, 100);
        let right = Rect::new(100, 0, 100, 100);
        scene.set_size(left.united(right).size());
        let mut ids = Vec::new();
        for i in 0..128 {
            let id = tree.create_surface();
            tree.set_surface_position(id, Point::new(i % 2 * 100 + 10, 10));
            tree.surface_mut(id)
                .unwrap()
                .attach(Some(&buffer), Point::default());
            tree.commit(id);
            assert!(tree.effectively_visible(id));
            ids.push(id);
        }
        check(&tree, left, (false, false), 0);
        check(&tree, right, (false, false), 0);

        let callback_done = Rc::new(Cell::new(None));
        let done = callback_done.clone();
        tree.surface_mut(ids[126])
            .unwrap()
            .request_frame_callback(move |t| done.set(t));
        tree.commit(ids[126]);
        tree.surface_mut(ids[127])
            .unwrap()
            .request_presentation_callback(|_| {});
        tree.commit(ids[127]);
        check(&tree, left, (true, false), 2);
        check(&tree, right, (false, true), 2);

        tree.complete_frame_callbacks_for_output(left, 42);
        assert_eq!(callback_done.get(), Some(42));
        check(&tree, left, (false, false), 1);
        check(&tree, right, (false, true), 1);
        tree.set_surface_position(ids[127], Point::new(30, 10));
        check(&tree, left, (false, true), 1);
        check(&tree, right, (false, false), 1);

        // An extra-visibility owner (e.g. an animation) can still authorize
        // the only pending presentation behind an output-covering node.
        struct Cover;
        impl crate::scene::node_behavior::NodeBehavior for Cover {
            fn occludes_viewport(&self, _: &NodeView, _: Rect) -> bool {
                true
            }
        }
        scene
            .root()
            .add_child(Node::with_behavior("cover", Rc::new(Cover)))
            .unwrap();
        check(&tree, left, (false, false), 1);
        let extra_calls = Rc::new(Cell::new(0));
        let calls = extra_calls.clone();
        tree.set_extra_visibility(Some(Rc::new(move |_, purpose| {
            assert_eq!(purpose, VisibilityUse::FrameCallbacks);
            calls.set(calls.get() + 1);
            true
        })));
        check(&tree, left, (false, true), 1);
        assert_eq!(extra_calls.get(), 2); // old and new query, same predicate
        check(&tree, right, (false, false), 1);
        assert_eq!(extra_calls.get(), 2);
    }
}
