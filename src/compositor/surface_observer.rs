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
use std::rc::Weak;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct ObserverId(pub(super) u64);

pub type InstallRoleState = Box<dyn FnOnce(&mut SurfaceHierarchy, SurfaceId)>;
pub(super) type RoleState = Vec<(ObserverId, InstallRoleState)>;

pub trait SurfaceObserver {
    fn on_surface_destroying(&self, hierarchy: &mut SurfaceHierarchy, surface: SurfaceId);
    fn on_surface_commit(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    /// Snapshot role-specific state when the request arrives, not after its
    /// acquire fence. Install immediately before this registration's commit.
    fn on_surface_commit_requested(
        &self,
        _: &mut SurfaceHierarchy,
        _: SurfaceId,
    ) -> Option<InstallRoleState> {
        None
    }
    fn on_scale_factor_changed(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_menu_changed(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_fullscreen_bars_changed(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_window_hints_changed(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    fn on_surface_color_description_changed(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
    /// Validate the cached state just before hierarchy application.
    fn on_surface_state_applying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) -> bool {
        true
    }
}

pub(super) struct ObserverEntry {
    pub id: ObserverId,
    pub observer: Weak<dyn SurfaceObserver>,
}
