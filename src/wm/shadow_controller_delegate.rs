// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/ui/wm/core/shadow_controller_delegate.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{shadow_types::ShadowElevation, window::Window};
use crate::compositor::sub_surface::SurfaceHierarchy;
pub trait ShadowControllerDelegate {
    fn should_show_shadow_for_window(&self, tree: &SurfaceHierarchy, window: &Window) -> bool;
    fn elevation_for_window(&self, window: &Window) -> ShadowElevation;
}
