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
    /// False rejects an image upload. A sink may separately report a
    /// possibly retained old native plane; composite only after it is hidden.
    fn set_cursor_image(&self, image: CursorImage<'_>) -> bool;
    fn hide_cursor(&self);
    /// Desktop logical position for the routing sink; native output pixels
    /// for an individual output.
    fn move_cursor(&self, position: PointF);
    /// Some(true) suppresses a duplicate software cursor, including an
    /// old plane whose hide is not yet proved. None preserves the source
    /// acceptance-only contract for sinks without independent state.
    fn hardware_cursor_active(&self) -> Option<bool> {
        None
    }
}
