// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    types::{PanelBehavior, WindowRole},
    window::Window,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u32)]
pub enum StackingLayer {
    Desktop = 0,
    Normal = 1,
    AlwaysOnTop = 2,
    DesktopPopup = 3,
    UnderPanel = 4,
    Panel = 5,
    Launchpad = 6,
    Dock = 7,
    AboveDock = 8,
    Notification = 9,
    Osd = 10,
    Picker = 11,
    Capture = 12,
}
/// Original static role mapping.
pub fn layer_for_role(role: WindowRole, behavior: PanelBehavior) -> StackingLayer {
    match role {
        WindowRole::Desktop => StackingLayer::Desktop,
        WindowRole::Normal | WindowRole::Sheet => StackingLayer::Normal,
        WindowRole::Launchpad => StackingLayer::Launchpad,
        WindowRole::Panel => {
            if behavior == PanelBehavior::WindowsCanCover {
                StackingLayer::Normal
            } else {
                StackingLayer::Panel
            }
        }
        WindowRole::Dock => {
            if behavior == PanelBehavior::WindowsCanCover {
                StackingLayer::Normal
            } else {
                StackingLayer::Dock
            }
        }
        WindowRole::Notification => StackingLayer::Notification,
        WindowRole::Osd => StackingLayer::Osd,
        WindowRole::Picker => StackingLayer::Picker,
        WindowRole::Capture => StackingLayer::Capture,
    }
}

/// Source window-specific layer rule. The transient graph is acyclic and
/// owned by the actual Window/TransientManager.
pub fn layer_for(window: Option<&Window>) -> StackingLayer {
    use StackingLayer::*;
    let Some(window) = window else {
        return Normal;
    };
    if window.role() == WindowRole::Sheet {
        if let Some(parent) = window.transient_parent() {
            return layer_for(Some(&parent));
        }
    }
    if window.is_popup() {
        if let Some(parent) = window.transient_parent() {
            return match layer_for(Some(&parent)) {
                Desktop => DesktopPopup,
                Panel => {
                    if window.is_under_panel() {
                        UnderPanel
                    } else {
                        AboveDock
                    }
                }
                layer => layer,
            };
        }
    }
    if window.role() == WindowRole::Normal {
        if window.is_above_dock() {
            return AboveDock;
        }
        if window.is_always_on_top() {
            return AlwaysOnTop;
        }
        if let Some(parent) = window.transient_parent() {
            let parent = layer_for(Some(&parent));
            if matches!(parent, AlwaysOnTop | AboveDock) {
                return parent;
            }
        }
    }
    layer_for_role(window.role(), window.panel_behavior())
}
