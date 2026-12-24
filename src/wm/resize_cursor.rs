// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::types::ResizeEdge;
use crate::input::cursor_shape::CursorShape;
pub const fn resize_cursor(edge: ResizeEdge) -> CursorShape {
    use ResizeEdge::*;
    match edge {
        Left | Right => CursorShape::EwResize,
        Top | Bottom => CursorShape::NsResize,
        TopLeft | BottomRight => CursorShape::NwseResize,
        TopRight | BottomLeft => CursorShape::NeswResize,
        None => CursorShape::Default,
    }
}
