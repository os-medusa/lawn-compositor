// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::compositor::{
    menu_model::{GtkMenuAddress, MenuModel},
    sub_surface::SurfaceHierarchy,
};
use lawn_toolkit::{
    base::{geometry::Rect, signal::Signal},
    ui::bitmap::Bitmap,
};
use std::rc::Rc;

#[derive(Clone)]
pub struct TaskWindow {
    pub id: u64,
    pub app_id: String,
    pub title: String,
    pub icon_file: String,
    pub pid: i64,
    pub parent: u64,
    pub geometry: Rect,
    pub skip_taskbar: bool,
    pub minimized: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    pub hidden: bool,
    pub responsive: bool,
    pub menu_service: String,
    pub menu_path: String,
    pub gtk_menu: GtkMenuAddress,
    pub main_menu: Option<Rc<dyn MenuModel>>,
    pub dock_menu: Option<Rc<dyn MenuModel>>,
}
impl Default for TaskWindow {
    fn default() -> Self {
        Self {
            id: 0,
            app_id: String::new(),
            title: String::new(),
            icon_file: String::new(),
            pid: 0,
            parent: 0,
            geometry: Rect::default(),
            skip_taskbar: false,
            minimized: false,
            maximized: false,
            fullscreen: false,
            hidden: false,
            responsive: true,
            menu_service: String::new(),
            menu_path: String::new(),
            gtk_menu: GtkMenuAddress::default(),
            main_menu: None,
            dock_menu: None,
        }
    }
}
impl TaskWindow {
    pub fn is_task_list_window(&self) -> bool {
        self.id != 0 && !self.skip_taskbar
    }
}
pub const TITLE_CHANGE: u32 = 1 << 0;
pub const APP_ID_CHANGE: u32 = 1 << 1;
pub const PID_CHANGE: u32 = 1 << 2;
pub const STATE_CHANGE: u32 = 1 << 3;
pub const SKIP_TASKBAR_CHANGE: u32 = 1 << 4;
pub const GEOMETRY_CHANGE: u32 = 1 << 5;
pub const APPLICATION_MENU_CHANGE: u32 = 1 << 6;
pub const PARENT_CHANGE: u32 = 1 << 7;
pub const RESPONSIVE_CHANGE: u32 = 1 << 8;
pub const ICON_CHANGE: u32 = 1 << 9;
fn same_menu(a: &Option<Rc<dyn MenuModel>>, b: &Option<Rc<dyn MenuModel>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        _ => false,
    }
}
impl TaskWindow {
    pub fn changes(&self, other: &Self) -> u32 {
        let mut changes = 0;
        if self.title != other.title {
            changes |= TITLE_CHANGE;
        }
        if self.app_id != other.app_id {
            changes |= APP_ID_CHANGE;
        }
        if self.pid != other.pid {
            changes |= PID_CHANGE;
        }
        if self.minimized != other.minimized
            || self.maximized != other.maximized
            || self.fullscreen != other.fullscreen
            || self.hidden != other.hidden
        {
            changes |= STATE_CHANGE;
        }
        if self.skip_taskbar != other.skip_taskbar {
            changes |= SKIP_TASKBAR_CHANGE;
        }
        if self.geometry != other.geometry {
            changes |= GEOMETRY_CHANGE;
        }
        if self.menu_service != other.menu_service
            || self.menu_path != other.menu_path
            || self.gtk_menu != other.gtk_menu
            || !same_menu(&self.main_menu, &other.main_menu)
            || !same_menu(&self.dock_menu, &other.dock_menu)
        {
            changes |= APPLICATION_MENU_CHANGE;
        }
        if self.parent != other.parent {
            changes |= PARENT_CHANGE;
        }
        if self.responsive != other.responsive {
            changes |= RESPONSIVE_CHANGE;
        }
        if self.icon_file != other.icon_file {
            changes |= ICON_CHANGE;
        }
        changes
    }
}
#[derive(Default)]
pub struct TaskWindowSignals {
    pub window_added: Signal<u64>,
    pub window_changed: Signal<(u64, u32)>,
    pub window_removed: Signal<u64>,
    pub active_window_changed: Signal<u64>,
    pub minimized_snapshot_changed: Signal<u64>,
    pub minimize_landed: Signal<u64>,
    pub restore_finished: Signal<u64>,
}
pub trait TaskWindows {
    fn windows(&self) -> Vec<u64>;
    fn window(&self, id: u64) -> Option<TaskWindow>;
    fn active_window(&self) -> u64;
    fn minimized_snapshot(&self, id: u64) -> Option<Bitmap<'static>>;
    fn signals(&self) -> &TaskWindowSignals;
    fn activate(&self, t: &mut SurfaceHierarchy, id: u64);
    fn minimize(&self, t: &mut SurfaceHierarchy, id: u64);
    fn set_hidden(&self, t: &mut SurfaceHierarchy, id: u64, hidden: bool);
    fn close(&self, id: u64);
    fn quit_application(&self, t: &mut SurfaceHierarchy, id: u64);
    fn hide_application(&self, t: &mut SurfaceHierarchy, id: u64);
    fn hide_other_applications(&self, t: &mut SurfaceHierarchy, keep: u64);
}
