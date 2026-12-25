// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use lawn_toolkit::base::geometry::{Point, PointF, Size};

/// The source's premultiplied ARGB32 plane image (BGRA bytes in memory).
/// A borrowed slice cannot escape a synchronous sink upload.
#[derive(Clone, Copy, Debug)]
pub struct CursorImage<'a> {
    pub pixels: &'a [u8],
    pub size: Size,
    pub stride: i32,
    pub hotspot: Point,
}
pub trait CursorSink {
    /// False means the cursor must be composited.
    fn set_cursor_image(&self, image: CursorImage<'_>) -> bool;
    fn hide_cursor(&self);
    /// Desktop logical position for the routing sink; native output pixels
    /// for an individual output.
    fn move_cursor(&self, position: PointF);
    fn hardware_cursor_active(&self) -> Option<bool> {
        None
    }
}
