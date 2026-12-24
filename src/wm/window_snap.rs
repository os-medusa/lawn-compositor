// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Modelled on chromium/src/ash/wm/workspace/workspace_window_resizer.cc
// (revision 7acd40ddefff49c9d36144999aafdbb674dbd07a).
use super::types::WindowStateType;
use lawn_toolkit::base::geometry::{PointF, Rect, Size};
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SnapType {
    #[default]
    None,
    Primary,
    Secondary,
    Maximize,
}
impl SnapType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Primary => "primary",
            Self::Secondary => "secondary",
            Self::Maximize => "maximize",
        }
    }
    pub const fn state_type(self) -> WindowStateType {
        match self {
            Self::None => WindowStateType::Normal,
            Self::Primary => WindowStateType::PrimarySnapped,
            Self::Secondary => WindowStateType::SecondarySnapped,
            Self::Maximize => WindowStateType::Maximized,
        }
    }
}
pub fn non_snap_area(work: Rect, output: Rect) -> Rect {
    if work.is_empty() {
        return work;
    }
    let top = if output.is_empty() || work.top() == output.top() {
        8
    } else {
        0
    };
    let left = if output.is_empty() || work.left() == output.left() {
        32
    } else {
        0
    };
    let right = if output.is_empty() || work.right() == output.right() {
        32
    } else {
        0
    };
    work.adjusted(left, top, -right, 0)
}
pub fn snap_type_at(location: PointF, work: Rect, output: Rect) -> SnapType {
    let area = non_snap_area(work, output);
    if area.is_empty() {
        return SnapType::None;
    }
    if location.x <= area.left() as f64 {
        return SnapType::Primary;
    }
    if location.x >= (area.right() - 1) as f64 {
        return SnapType::Secondary;
    }
    if location.y <= area.top() as f64 {
        SnapType::Maximize
    } else {
        SnapType::None
    }
}
pub fn snap_bounds(ty: SnapType, work: Rect) -> Rect {
    match ty {
        SnapType::Primary => Rect::new(work.x(), work.y(), work.width() / 2, work.height()),
        SnapType::Secondary => Rect::new(
            work.right() - work.width() / 2,
            work.y(),
            work.width() / 2,
            work.height(),
        ),
        SnapType::Maximize => work,
        SnapType::None => Rect::default(),
    }
}
pub fn can_snap_size(minimum: Size, work: Rect) -> bool {
    !work.is_empty() && minimum.width <= work.width() / 2 && minimum.height <= work.height()
}
pub fn are_bounds_valid_snapped_bounds(ty: WindowStateType, bounds: Rect, work: Rect) -> bool {
    if !ty.is_snapped()
        || work.is_empty()
        || bounds.y() != work.y()
        || bounds.height() != work.height()
    {
        return false;
    }
    if ty == WindowStateType::PrimarySnapped {
        bounds.x() == work.x()
    } else {
        bounds.right() == work.right()
    }
}
