// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Host boundary for the existing embedded shell window; no alternate renderer.
use super::app_menus_view::{MenuChoice, UserAction};
use lawn_toolkit::ui::geometry::{PointF, RectF};
pub trait MenuBarAppMenusHost {
    fn close_panels(&self) {}
    fn close_tray_menu(&self) {}
    fn available_geometry(&self) -> Option<RectF> {
        None
    }
    /// The source entry's window-relative left inset and lower edge.
    fn popup_anchor(&self, index: usize) -> Option<PointF>;
    fn popup_at(&self, menu: &MenuChoice, at: PointF, available: Option<RectF>) -> bool;
    fn close_popup(&self, menu: &MenuChoice);
    fn set_checked(&self, index: usize, checked: bool);
    fn entries_changed(&self);
    fn open_settings(&self, action: UserAction);
}
pub trait MenuBarAppMenus {
    fn close_menu(&self);
    fn bar_changed(&self);
}
