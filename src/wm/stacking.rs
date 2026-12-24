// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::types::{PanelBehavior, WindowRole};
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
/// Source static role mapping; parent/transient exceptions are applied by
/// the Window integration rather than inventing a separate window graph.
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
