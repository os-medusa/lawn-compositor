// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/wm/core/window_modality_controller.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{types::WindowStateType, window::Window};
use std::rc::Rc;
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
