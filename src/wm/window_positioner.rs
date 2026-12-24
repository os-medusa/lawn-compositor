// Copyright 2013 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ash/wm/window_positioner.{h,cc}
//           (GetBoundsAndShowStateForNewWindow, GetReferenceWindow)
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    activation::Activation,
    placement::{Placement, adjust_bounds_to_fit},
    window::{Window, WindowHost},
};
use lawn_toolkit::base::geometry::{Point, Rect};
use std::rc::Rc;
const OFFSET: i32 = 32;
fn reference_window(
    host: &dyn WindowHost,
    output: Rect,
    app: &str,
    always_on_top: bool,
    exclude: &Window,
) -> Option<Rc<Window>> {
    if app.is_empty() {
        return None;
    }
    host.windows().into_iter().rev().find(|w| {
        w.id() != exclude.id()
            && w.application_id() == app
            && !w.is_popup()
            && !w.is_shell_window()
            && w.transient_parent().is_none()
            && w.is_visible()
            && !w.state().is_minimized()
            && w.is_always_on_top() == always_on_top
            && host.output_bounds_for(w) == output
    })
}
pub fn bounds_for_new_window(window: &Window, mut bounds: Rect, activation: &Activation) -> Rect {
    let Some(host) = window.host() else {
        return bounds;
    };
    let app = window.application_id();
    if !window.maximum_size().is_empty() && window.minimum_size() == window.maximum_size() {
        if let Some(reference) = activation.active_window().filter(|w| {
            w.id() != window.id()
                && !app.is_empty()
                && w.application_id() == app
                && !w.is_popup()
                && !w.is_shell_window()
                && w.transient_parent().is_none()
                && w.is_visible()
                && !w.state().is_minimized()
        }) {
            return Placement.place_transient(
                bounds.size(),
                reference.bounds(),
                reference.frame_insets().top,
                host.work_area_for(&reference, None),
            );
        }
        return bounds;
    }
    let Some(top) = reference_window(
        host.as_ref(),
        host.output_bounds_for(window),
        &app,
        window.is_always_on_top(),
        window,
    ) else {
        return bounds;
    };
    let top_bounds = if !top.state().is_normal() && top.state().has_restore_bounds() {
        top.state().restore_bounds()
    } else {
        top.bounds()
    };
    bounds.move_top_left(top_bounds.top_left() + Point::new(OFFSET, OFFSET));
    let work = host.work_area_for(window, None);
    if bounds.right() > work.right() || bounds.bottom() > work.bottom() {
        bounds.move_top_left(work.top_left());
    }
    adjust_bounds_to_fit(work, &mut bounds);
    bounds
}
