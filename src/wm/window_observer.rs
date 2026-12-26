// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{types::WindowStateType, window::Window};
use crate::compositor::sub_surface::SurfaceHierarchy;
use lawn_toolkit::base::geometry::Rect;
pub trait WindowObserver {
    fn on_dock_preview_visibility_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_bounds_changed(&self, _: &mut SurfaceHierarchy, _: &Window, _: Rect) {}
    fn on_window_fullscreen_bars_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_state_type_changed(
        &self,
        _: &mut SurfaceHierarchy,
        _: &Window,
        _: WindowStateType,
    ) {
    }
    fn on_window_activation_changed(&self, _: &mut SurfaceHierarchy, _: &Window, _: bool) {}
    fn on_window_resizing_changed(&self, _: &mut SurfaceHierarchy, _: &Window, _: bool) {}
    fn on_window_drag_state_changed(&self, _: &mut SurfaceHierarchy, _: &Window, _: bool) {}
    fn on_window_transient_parent_changed(
        &self,
        _: &mut SurfaceHierarchy,
        _: &Window,
        _: Option<&Window>,
    ) {
    }
    fn on_window_modal_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_responsive_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_application_id_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_icon_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_title_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_content_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_visibility_changed(&self, _: &mut SurfaceHierarchy, _: &Window, _: bool) {}
    /// Task eligibility may change without visibility or a new buffer.
    fn on_window_task_eligibility_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_hidden_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_desk_hidden_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_minimized_snapshot_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_minimize_landed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_restore_finished(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_client_decoration_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_shadow_opacity_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_frame_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {}
    fn on_window_destroying(&self, _: &mut SurfaceHierarchy, _: &Window) {}
}
