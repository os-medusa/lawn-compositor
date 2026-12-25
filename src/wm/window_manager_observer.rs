// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Source WindowManager signal callbacks. The live hierarchy is passed
// explicitly so receivers may synchronously make the original changes
// without recursively borrowing SurfaceDispatcher.
use super::window::Window;
use crate::compositor::sub_surface::SurfaceHierarchy;
use lawn_toolkit::base::geometry::PointF;
pub trait WindowManagerObserver {
    fn on_window_added(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_removed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_active_window_changed(&self, _: &mut SurfaceHierarchy, _: Option<&Window>) {}
    fn on_window_moved(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_pointer_moved(&self, _: &mut SurfaceHierarchy, _: PointF) {}
    fn on_pointer_targets_changed(&self, _: &mut SurfaceHierarchy) {}
    fn on_outputs_changed(&self, _: &mut SurfaceHierarchy) {}
    fn on_exclusive_zones_changed(&self, _: &mut SurfaceHierarchy) {}
    fn on_popup_grabs_changed(&self, _: &mut SurfaceHierarchy) {}
    fn on_fullscreen_reveal_changed(&self, _: &mut SurfaceHierarchy, _: &Window, _: i32, _: i32) {}
}
