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
