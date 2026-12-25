// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use lawn_toolkit::base::geometry::{Point, Rect, Size};
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowType {
    #[default]
    Normal,
    Popup,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowStateType {
    #[default]
    Normal,
    PrimarySnapped,
    SecondarySnapped,
    Maximized,
    Fullscreen,
    Minimized,
}
impl WindowStateType {
    pub const fn is_snapped(self) -> bool {
        matches!(self, Self::PrimarySnapped | Self::SecondarySnapped)
    }
    pub const fn is_rounded(self) -> bool {
        matches!(self, Self::Normal | Self::Maximized) || self.is_snapped()
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::PrimarySnapped => "primary-snapped",
            Self::SecondarySnapped => "secondary-snapped",
            Self::Maximized => "maximized",
            Self::Fullscreen => "fullscreen",
            Self::Minimized => "minimized",
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowRole {
    #[default]
    Normal,
    Desktop,
    Panel,
    Layer,
    Dock,
    Launchpad,
    Notification,
    Capture,
    Osd,
    Sheet,
    Picker,
}
impl WindowRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Desktop => "desktop",
            Self::Panel => "panel",
            Self::Layer => "layer",
            Self::Dock => "dock",
            Self::Launchpad => "launchpad",
            Self::Notification => "notification",
            Self::Capture => "capture",
            Self::Osd => "osd",
            Self::Sheet => "sheet",
            Self::Picker => "picker",
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FocusPolicy {
    #[default]
    Normal,
    NoFocus,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PanelBehavior {
    #[default]
    StayAbove,
    WindowsCanCover,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenEdge {
    Top,
    Bottom,
    Left,
    Right,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResizeEdge {
    #[default]
    None,
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}
impl ResizeEdge {
    pub const fn is_left(self) -> bool {
        matches!(self, Self::Left | Self::TopLeft | Self::BottomLeft)
    }
    pub const fn is_right(self) -> bool {
        matches!(self, Self::Right | Self::TopRight | Self::BottomRight)
    }
    pub const fn is_top(self) -> bool {
        matches!(self, Self::Top | Self::TopLeft | Self::TopRight)
    }
    pub const fn is_bottom(self) -> bool {
        matches!(self, Self::Bottom | Self::BottomLeft | Self::BottomRight)
    }
    pub const fn changes_width(self) -> bool {
        self.is_left() || self.is_right()
    }
    pub const fn changes_height(self) -> bool {
        self.is_top() || self.is_bottom()
    }
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::Left => "left",
            Self::Right => "right",
            Self::TopLeft => "top-left",
            Self::TopRight => "top-right",
            Self::BottomLeft => "bottom-left",
            Self::BottomRight => "bottom-right",
        }
    }
}
/// Source frame insets reuse the Toolkit's inset storage and geometry, with
/// the original WM conveniences (client/outer rect and size).
pub type Insets = lawn_toolkit::base::geometry::Insets;
pub trait InsetsExt {
    fn is_null(self) -> bool;
    fn inset_rect(self, rect: Rect) -> Rect;
    fn outset_rect(self, rect: Rect) -> Rect;
    fn inset_size(self, size: Size) -> Size;
    fn outset_size(self, size: Size) -> Size;
    fn top_left(self) -> Point;
}
impl InsetsExt for Insets {
    fn is_null(self) -> bool {
        self.is_empty()
    }
    fn inset_rect(self, rect: Rect) -> Rect {
        rect.margins_removed(self)
    }
    fn outset_rect(self, rect: Rect) -> Rect {
        rect.margins_added(self)
    }
    fn inset_size(self, size: Size) -> Size {
        Size::new(
            size.width - self.horizontal(),
            size.height - self.vertical(),
        )
    }
    fn outset_size(self, size: Size) -> Size {
        Size::new(
            size.width + self.horizontal(),
            size.height + self.vertical(),
        )
    }
    fn top_left(self) -> Point {
        Point::new(self.left, self.top)
    }
}
/// For even extent, pick the pixel above/left of the middle (source
/// signed division truncates toward zero, including negative origins).
pub fn center_pixel(rect: Rect) -> Point {
    Point::new(
        ((i64::from(rect.x()) * 2 + i64::from(rect.width()) - 1) / 2) as i32,
        ((i64::from(rect.y()) * 2 + i64::from(rect.height()) - 1) / 2) as i32,
    )
}
