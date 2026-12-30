// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/surface_observer.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original SurfaceObserver hooks. A stable id and weak ownership replace
//! the C++ raw pointer; callback implementations use the supplied hierarchy
//! directly for synchronous reentry, not a second borrow of a dispatcher.
use super::sub_surface::{SurfaceHierarchy, SurfaceId};
use super::surface_mapping::ViewportError;
use std::rc::Weak;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct ObserverId(pub(super) u64);

/// A captured one-shot payload. Actual local double-buffered role fields
/// participate in the approved CU graph; callable WM/association effects
/// are explicit continuations, never a claim that they have already run.
pub enum InstallRoleState {
    /// Update only the owner's committed local fields. No hierarchy
    /// capability or reentrant callout is allowed in this phase.
    StateOnly(Box<dyn FnOnce(SurfaceId)>),
    /// Run the observer's continuation for this exact CU after publication.
    /// May enter the hierarchy; the paired on_commit callback still checks
    /// that the observer registration and its surface survive.
    AfterPublish(Box<dyn FnOnce(&mut SurfaceHierarchy, SurfaceId)>),
}
pub(super) type RoleState = Vec<(ObserverId, InstallRoleState)>;

/// Immutable request facts. A nested request cannot change the event an
/// observer is handling. A null attach, like no attach, has no new buffer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReceivedCommit {
    pub surface: SurfaceId,
    pub attached_buffer: bool,
}

pub trait SurfaceObserver {
    fn on_surface_destroying(&self, hierarchy: &mut SurfaceHierarchy, surface: SurfaceId);
    /// The CU graph is applied; active content and committed local role
    /// fields are now available. A coalesced ready prefix emits once.
    fn on_surface_commit(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    /// The ready SCU prefix is only a preview. Opt in only if the consumer
    /// explicitly needs cache information (for example parent layout).
    fn on_surface_cached_commit(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    /// A previously previewed prefix has actually become active. Most
    /// consumers care only about applied state; preview-aware consumers
    /// can avoid repeating a workflow they already triggered at preview.
    fn on_surface_cached_applied(&self, hierarchy: &mut SurfaceHierarchy, surface: SurfaceId) {
        self.on_surface_commit(hierarchy, surface);
    }
    /// Take this role's pending state before *any* observer can reenter
    /// the hierarchy. No hierarchy capability or synchronously reentrant callout
    /// belongs in this phase. The returned payload belongs to this CU.
    fn capture_role_state(&self, _: ReceivedCommit) -> Option<InstallRoleState> {
        None
    }
    /// External request notification, after all role states are secured.
    /// May reenter or destroy the surface; cannot return an installation.
    fn on_surface_commit_requested(&self, _: &mut SurfaceHierarchy, _: ReceivedCommit) {}
    fn on_scale_factor_changed(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_menu_changed(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_fullscreen_bars_changed(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_window_hints_changed(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_color_description_changed(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    /// Validate the projected content of the admitted CU prefix before any
    /// surface in the batch changes its active state.
    fn on_surface_state_applying(
        &self,
        _: &mut SurfaceHierarchy,
        _: SurfaceId,
        _: ViewportError,
    ) -> bool {
        true
    }
}

pub(super) struct ObserverEntry {
    pub id: ObserverId,
    pub observer: Weak<dyn SurfaceObserver>,
}
