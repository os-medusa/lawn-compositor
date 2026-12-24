// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/wm/core/window_modality_controller.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{activation::Activation, types::WindowStateType, window::Window};
use crate::compositor::sub_surface::SurfaceHierarchy;
use std::rc::{Rc, Weak};
pub fn is_modal_in_effect(window: &Window) -> bool {
    window.is_modal()
        && window.target_visibility()
        && window.state_type() != WindowStateType::Minimized
        && window
            .transient_parent()
            .zip(window.host())
            .is_some_and(|(parent, host)| host.has_window(&parent))
}
pub fn modal_transient(window: &Window) -> Option<Rc<Window>> {
    for child in window.transient_children() {
        if is_modal_in_effect(&child) {
            return Some(modal_transient(&child).unwrap_or(child));
        }
    }
    None
}

/// The original located-event blocking and activation reevaluation policy.
pub struct WindowModalityController {
    activation: Weak<Activation>,
}
impl WindowModalityController {
    pub fn new(activation: &Rc<Activation>) -> Self {
        Self {
            activation: Rc::downgrade(activation),
        }
    }
    pub fn process_located_event(
        &self,
        tree: &mut SurfaceHierarchy,
        target: Option<&Window>,
        pressed: bool,
    ) -> bool {
        let Some(target) = target.filter(|w| modal_transient(w).is_some()) else {
            return false;
        };
        if pressed {
            if let Some(activation) = self.activation.upgrade() {
                activation.activate(tree, Some(target));
            }
        }
        true
    }
    pub fn update_modality(
        &self,
        tree: &mut SurfaceHierarchy,
        window: &Window,
        modal_changed: bool,
    ) {
        let Some(activation) = self.activation.upgrade() else {
            return;
        };
        if modal_changed && is_modal_in_effect(window) {
            activation.activate(tree, Some(window));
            return;
        }
        if let Some(active) = activation
            .active_window()
            .filter(|w| modal_transient(w).is_some())
        {
            activation.activate(tree, Some(&active));
        }
    }
}
