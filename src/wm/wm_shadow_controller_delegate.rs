// Copyright 2019 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/ash/wm/wm_shadow_controller_delegate.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    shadow_controller_delegate::ShadowControllerDelegate, shadow_types::ShadowElevation,
    types::WindowRole, window::Window,
};
use crate::compositor::sub_surface::SurfaceHierarchy;
#[derive(Default)]
pub struct WmShadowControllerDelegate;
impl ShadowControllerDelegate for WmShadowControllerDelegate {
    fn should_show_shadow_for_window(&self, t: &SurfaceHierarchy, w: &Window) -> bool {
        if !w.is_visible() || w.bounds().is_empty() {
            return false;
        }
        let surface = w.root_surface().and_then(|id| t.surface(id));
        if surface.is_some_and(|surface| !surface.casts_shadow()) {
            return false;
        }
        if (w.is_popup() || w.role() != WindowRole::Normal)
            && !w.is_decorated()
            && w.has_client_exterior_decoration()
        {
            return false;
        }
        if w.is_popup() && !w.is_decorated() && w.has_client_input_margin() {
            return false;
        }
        if w.is_popup() {
            return surface.is_some_and(|s| {
                s.background_blur_items().is_empty()
                    && (!s.background_blur_rect().is_empty() || !s.body_shape().is_empty())
            });
        }
        match w.role() {
            WindowRole::Normal => w.state_type().is_rounded(),
            WindowRole::Dock
            | WindowRole::Notification
            | WindowRole::Osd
            | WindowRole::Sheet
            | WindowRole::Picker => true,
            WindowRole::Desktop
            | WindowRole::Panel
            | WindowRole::Layer
            | WindowRole::Launchpad
            | WindowRole::Capture => false,
        }
    }
    fn elevation_for_window(&self, w: &Window) -> ShadowElevation {
        if w.is_popup() {
            ShadowElevation::MenuOrTooltip
        } else if w.role() == WindowRole::Dock {
            ShadowElevation::Dock
        } else if w.role() == WindowRole::Osd {
            ShadowElevation::Osd
        } else if matches!(w.role(), WindowRole::Notification | WindowRole::Picker) {
            ShadowElevation::Popup
        } else if w.is_dragged() || w.is_active() {
            ShadowElevation::Active
        } else {
            ShadowElevation::Inactive
        }
    }
}
