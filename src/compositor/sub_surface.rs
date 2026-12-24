// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/components/exo/sub_surface.h, sub_surface.cc, display.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original SubSurface role and Surface hierarchy/commit ordering. Stable
//! numeric identities replace raw Surface pointers; a protocol role can survive
//! the destruction of either endpoint. Scene node ownership and native event
//! loop/observer dispatch are integrated separately.
use super::surface::{CommitRequest, Surface};
use super::surface_observer::{ObserverEntry, ObserverId, RoleState, SurfaceObserver};
use lawn_toolkit::base::{geometry::Point, region::Region};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct SurfaceId(u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct SubSurfaceId(u64);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubSurfaceEntry {
    pub surface: SurfaceId,
    pub position: Point,
}

struct SubSurface {
    surface: Option<SurfaceId>,
    parent: Option<SurfaceId>,
    synchronized: bool,
}

enum Request {
    Commit {
        state: CommitRequest,
        layout: Vec<SubSurfaceEntry>,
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
            Request::Commit { state, .. } => state.is_ready(),
            Request::CommitBehavior { .. } => true,
        }
    }
}

struct HierarchySurface {
    surface: Surface,
    role: Option<SubSurfaceId>,
    had_subsurface_role: bool,
    has_other_role: bool,
    pending_layout: Vec<SubSurfaceEntry>,
    cached_layout: Vec<SubSurfaceEntry>,
    layout: Vec<SubSurfaceEntry>,
    position: Point,
    moved_ahead_of_content: bool,
    hidden: bool,
    hit_test_region: Region,
    held: VecDeque<HeldCommit>,
    observers: Vec<ObserverEntry>,
}

impl HierarchySurface {
    fn new(id: SurfaceId) -> Self {
        let layout = vec![SubSurfaceEntry {
            surface: id,
            position: Point::default(),
        }];
        Self {
            surface: Surface::default(),
            role: None,
            had_subsurface_role: false,
            has_other_role: false,
            pending_layout: layout.clone(),
            cached_layout: layout.clone(),
            layout,
            position: Point::default(),
            moved_ahead_of_content: false,
            hidden: false,
            hit_test_region: Region::default(),
            held: VecDeque::new(),
            observers: Vec::new(),
        }
    }
}

/// Owns the compositor's surfaces and protocol-role identities. Only commits
/// through this owner participate in root-wide held request ordering.
#[derive(Default)]
pub struct SurfaceHierarchy {
    next_surface: u64,
    next_role: u64,
    commit_sequence: u64,
    next_observer: u64,
    surfaces: BTreeMap<SurfaceId, HierarchySurface>,
    destroying: BTreeMap<SurfaceId, HierarchySurface>,
    roles: BTreeMap<SubSurfaceId, SubSurface>,
}

impl SurfaceHierarchy {
    pub fn create_surface(&mut self) -> SurfaceId {
        self.next_surface += 1;
        let id = SurfaceId(self.next_surface);
        self.surfaces.insert(id, HierarchySurface::new(id));
        id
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
        self.surfaces
            .get(&id)
            .is_some_and(|s| s.role.is_some() || s.has_other_role)
    }
    pub fn set_has_other_role(&mut self, id: SurfaceId, value: bool) {
        if let Some(s) = self.surfaces.get_mut(&id) {
            s.has_other_role = value;
        }
    }
    pub fn create_subsurface(
        &mut self,
        child: SurfaceId,
        parent: SurfaceId,
    ) -> Option<SubSurfaceId> {
        if !self.surfaces.contains_key(&child)
            || !self.surfaces.contains_key(&parent)
            || self.has_role(child)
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
                synchronized: true,
            },
        );
        let s = self.surfaces.get_mut(&child).expect("live child");
        s.role = Some(id);
        s.had_subsurface_role = true;
        s.position = Point::default();
        let entry = SubSurfaceEntry {
            surface: child,
            position: Point::default(),
        };
        let p = self.surfaces.get_mut(&parent).expect("live parent");
        p.pending_layout.push(entry);
        p.cached_layout.push(entry);
        p.layout.push(entry);
        self.update_mapping(child);
        Some(id)
    }

    fn remove_child(&mut self, parent: SurfaceId, child: SurfaceId) {
        if let Some(p) = self.surfaces.get_mut(&parent) {
            p.pending_layout.retain(|e| e.surface != child);
            p.cached_layout.retain(|e| e.surface != child);
            p.layout.retain(|e| e.surface != child);
        }
        self.update_hit_regions(self.root_surface(parent));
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
        let Some(state) = self.surfaces.remove(&id) else {
            return;
        };
        // Out of the compositor's live list before any callback. Membership
        // stays available until destruction observers have run.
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
            if let Some(role_id) = self.surfaces.get(&child).and_then(|s| s.role) {
                if let Some(role) = self.roles.get_mut(&role_id) {
                    if role.parent == Some(id) {
                        role.parent = None;
                    }
                }
            }
            self.update_mapping(child);
        }
        // Dropping the held requests cancels outstanding fences, buffer
        // claims, releases and callbacks with the existing guards.
        state.held.clear();
        drop(state);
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
        let list = &mut self
            .surfaces
            .get_mut(&parent)
            .expect("live parent")
            .pending_layout;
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
        !s.had_subsurface_role || self.parent_surface(id).is_some_and(|p| self.is_mapped(p))
    }

    pub fn effectively_visible(&self, id: SurfaceId) -> bool {
        let Some(s) = self.surfaces.get(&id) else {
            return false;
        };
        self.is_mapped(id)
            && !s.hidden
            && self
                .parent_surface(id)
                .is_none_or(|p| self.effectively_visible(p))
    }

    pub fn set_hidden(&mut self, id: SurfaceId, hidden: bool) {
        if let Some(s) = self.surfaces.get_mut(&id) {
            s.hidden = hidden;
        }
        self.update_mapping(id);
    }

    fn update_mapping(&mut self, id: SurfaceId) {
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

    fn oldest_held_commit(&self, root: SurfaceId) -> Option<SurfaceId> {
        let s = self.surfaces.get(&root)?;
        let mut oldest = s.held.front().map(|r| (r.sequence, root));
        for child in s.pending_layout.iter().filter(|e| e.surface != root) {
            if let Some(id) = self.oldest_held_commit(child.surface) {
                let seq = self.surfaces[&id]
                    .held
                    .front()
                    .expect("oldest exists")
                    .sequence;
                if oldest.is_none_or(|(old, _)| seq < old) {
                    oldest = Some((seq, id));
                }
            }
        }
        oldest.map(|(_, id)| id)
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
                    Request::CommitBehavior { .. } => None,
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
        let layout = s.pending_layout.clone();
        self.commit_sequence += 1;
        let sequence = self.commit_sequence;
        let mut role_state = Vec::new();
        for observer in self.observer_ids(id) {
            if !self.surfaces.contains_key(&id) {
                return;
            }
            if let Some(owner) = self.observer(id, observer) {
                if let Some(install) = owner.on_surface_commit_requested(self, id) {
                    if self.has_surface_observer(id, observer) {
                        role_state.push((observer, install));
                    }
                }
            }
        }
        if state.wait_failed || !self.surfaces.contains_key(&id) {
            return;
        }
        role_state.retain(|(owner, _)| self.has_surface_observer(id, *owner));
        self.enqueue_with_sequence(
            id,
            sequence,
            Request::Commit {
                state,
                layout,
                role_state,
            },
        );
        self.apply_ready_root(self.root_surface(id));
    }

    fn enqueue(&mut self, id: SurfaceId, request: Request) {
        self.commit_sequence += 1;
        self.enqueue_with_sequence(id, self.commit_sequence, request);
    }

    fn enqueue_with_sequence(&mut self, id: SurfaceId, sequence: u64, request: Request) {
        let held = &mut self.surfaces.get_mut(&id).expect("live surface").held;
        // Reentry can allocate a newer request while the older one is being
        // observed. Keep the source request sequence in the held queue.
        let index = held.partition_point(|entry| entry.sequence < sequence);
        held.insert(index, HeldCommit { sequence, request });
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
        let root = self.root_surface(child);
        if self.oldest_held_commit(root).is_some() {
            self.enqueue(
                child,
                Request::CommitBehavior {
                    role: id,
                    synchronized,
                },
            );
        } else {
            self.apply_commit_behavior(id, synchronized);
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

    fn apply_ready_root(&mut self, root: SurfaceId) {
        while let Some(id) = self.oldest_held_commit(root) {
            let s = self.surfaces.get_mut(&id).expect("live surface");
            if !s.held.front_mut().expect("oldest exists").is_ready() {
                break;
            }
            let request = s.held.pop_front().expect("ready").request;
            match request {
                Request::CommitBehavior { role, synchronized } => {
                    self.apply_commit_behavior(role, synchronized)
                }
                Request::Commit {
                    mut state,
                    mut layout,
                    role_state,
                } => {
                    // Roles can be added or removed while the snapshot waits.
                    // Preserve positions from the snapshot, not later requests.
                    let live = &s.pending_layout;
                    layout.retain(|entry| live.iter().any(|e| e.surface == entry.surface));
                    for &entry in live {
                        if !layout.iter().any(|e| e.surface == entry.surface) {
                            layout.push(entry);
                        }
                    }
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
        self.commit_surface_hierarchy(self.root_surface(id), false);
    }
    fn commit_surface_hierarchy(&mut self, id: SurfaceId, mut synchronized: bool) {
        let Some(surface) = self.surfaces.get(&id) else {
            return;
        };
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
                if s.surface.cached_attachment_pending() {
                    s.moved_ahead_of_content = false;
                }
                let previous_color = s.surface.color_description();
                s.surface.apply_cached_state();
                let colors_changed = previous_color != s.surface.color_description();
                let old = std::mem::replace(&mut s.layout, s.cached_layout.clone());
                (old, s.layout.clone(), colors_changed)
            };
            for entry in &new {
                if entry.surface == id {
                    continue;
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
            self.commit_surface_hierarchy(child, synchronized);
            if !self.surfaces.contains_key(&id) {
                return;
            }
        }
        self.update_hit_region(id);
        self.update_mapping(id);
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
