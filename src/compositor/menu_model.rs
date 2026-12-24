// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Source compositor/menu_model.h, shared by Wayland and shell menus.
use lawn_toolkit::{base::signal::Signal, ui::bitmap::Bitmap};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MenuToggle {
    #[default]
    None,
    Checkmark,
    Radio,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MenuRole {
    #[default]
    None,
    Application,
    Windows,
    Help,
    Services,
}

#[derive(Clone)]
pub struct MenuItem {
    pub id: i32,
    pub parent: i32,
    pub separator: bool,
    /// Underscore marks a mnemonic; two underscores mean a literal one.
    pub label: String,
    pub enabled: bool,
    pub visible: bool,
    pub icon_name: String,
    pub icon: Option<Rc<Bitmap<'static>>>,
    pub shortcut: Vec<Vec<String>>,
    pub toggle: MenuToggle,
    /// 0 off, 1 on, all other values indeterminate.
    pub toggle_state: i32,
    pub has_submenu: bool,
    pub role: MenuRole,
    pub children: Vec<i32>,
    pub children_loaded: bool,
}
impl Default for MenuItem {
    fn default() -> Self {
        Self {
            id: 0,
            parent: -1,
            separator: false,
            label: String::new(),
            enabled: true,
            visible: true,
            icon_name: String::new(),
            icon: None,
            shortcut: Vec::new(),
            toggle: MenuToggle::None,
            toggle_state: -1,
            has_submenu: false,
            role: MenuRole::None,
            children: Vec::new(),
            children_loaded: false,
        }
    }
}

/// Where a window's org.gtk.Menus and org.gtk.Actions live on the session bus.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GtkMenuAddress {
    pub bus_name: String,
    pub menubar_path: String,
    pub app_menu_path: String,
    /// "app." actions.
    pub application_path: String,
    /// "win." actions.
    pub window_path: String,
}
impl GtkMenuAddress {
    pub fn has_menus(&self) -> bool {
        !self.bus_name.is_empty()
            && (!self.menubar_path.is_empty() || !self.app_menu_path.is_empty())
    }
}

pub fn plain_menu_label(label: &str) -> String {
    let mut text = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '_' {
            if chars.peek() == Some(&'_') {
                text.push('_');
                chars.next();
            }
        } else {
            text.push(c);
        }
    }
    text
}

/// The original base signal is already available in Toolkit.
#[derive(Default)]
pub struct MenuSignals {
    /// Also emitted on fetch failure.
    pub menu_updated: Signal<i32>,
    pub item_changed: Signal<i32>,
    pub activation_requested: Signal<i32>,
}

pub trait MenuModel {
    /// Snapshot of the currently available item; retaining it cannot dangle
    /// when its protocol object disappears during a signal callback.
    fn item(&self, id: i32) -> Option<MenuItem>;
    fn root(&self) -> MenuItem {
        self.item(0).expect("menu model must contain root id 0")
    }
    fn refresh(&self, id: i32);
    fn prepare(&self, id: i32);
    fn opened(&self, id: i32);
    fn closed(&self, id: i32);
    fn activate(&self, id: i32);
    fn about_to_show(&self, id: i32) {
        self.prepare(id);
        self.opened(id);
    }
    fn signals(&self) -> &MenuSignals;
}
