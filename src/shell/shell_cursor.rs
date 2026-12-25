// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source ShellWindow::setCursor and ShellInput::applyCursor.
use crate::{
    compositor::{
        shell_buffer::ShellBitmapBuffer,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
    },
    input::{cursor_shape::CursorShape, pointer::Pointer},
};
use lawn_toolkit::{
    base::geometry::{Point, Rect},
    ui::{bitmap::Bitmap, event::CursorShape as ToolkitCursorShape},
};
use std::rc::Rc;

pub struct ShellCursor {
    pub shape: CursorShape,
    pub image: Bitmap<'static>,
    pub scale: i32,
    pub hotspot: Point,
}
impl Default for ShellCursor {
    fn default() -> Self {
        Self {
            shape: CursorShape::Default,
            image: Bitmap::default(),
            scale: 1,
            hotspot: Point::default(),
        }
    }
}
pub fn seat_cursor(shape: ToolkitCursorShape) -> CursorShape {
    use CursorShape as C;
    use ToolkitCursorShape as T;
    match shape {
        T::Blank => C::Hidden,
        T::Default | T::Image => C::Default,
        T::Pointer => C::Pointer,
        T::Text => C::Text,
        T::Move => C::Move,
        T::Grab => C::Grab,
        T::Grabbing => C::Grabbing,
        T::NotAllowed => C::NotAllowed,
        T::ResizeHorizontal => C::EwResize,
        T::ResizeVertical => C::NsResize,
        T::Crosshair => C::Crosshair,
        T::Copy => C::Copy,
        T::ContextMenu => C::ContextMenu,
        T::Help => C::Help,
        T::Progress => C::Progress,
        T::Wait => C::Wait,
        T::Cell => C::Cell,
        T::VerticalText => C::VerticalText,
        T::Alias => C::Alias,
        T::NoDrop => C::NoDrop,
        T::AllScroll => C::AllScroll,
        T::ColumnResize => C::ColResize,
        T::RowResize => C::RowResize,
        T::ResizeNorth => C::NResize,
        T::ResizeEast => C::EResize,
        T::ResizeSouth => C::SResize,
        T::ResizeWest => C::WResize,
        T::ResizeNorthEast => C::NeResize,
        T::ResizeNorthWest => C::NwResize,
        T::ResizeSouthEast => C::SeResize,
        T::ResizeSouthWest => C::SwResize,
        T::ResizeNorthEastSouthWest => C::NeswResize,
        T::ResizeNorthWestSouthEast => C::NwseResize,
        T::ZoomIn => C::ZoomIn,
        T::ZoomOut => C::ZoomOut,
    }
}
#[derive(Default)]
pub(super) struct ShellWindowCursor {
    cursor: Option<ShellCursor>,
    surface: Option<SurfaceId>,
    buffer: Option<Rc<dyn SurfaceBuffer>>,
}
impl ShellWindowCursor {
    pub fn cursor(&self) -> Option<&ShellCursor> {
        self.cursor.as_ref()
    }
    pub fn surface(&self) -> Option<SurfaceId> {
        self.surface
    }
    pub fn set(&mut self, t: &mut SurfaceHierarchy, cursor: Option<ShellCursor>) {
        if let Some(cursor) = cursor.as_ref().filter(|cursor| !cursor.image.is_null()) {
            let id = *self.surface.get_or_insert_with(|| {
                let id = t.create_surface();
                t.reparent_surface_node(id, None);
                id
            });
            let same = self
                .cursor
                .as_ref()
                .is_some_and(|old| old.image == cursor.image && old.scale == cursor.scale);
            if !same {
                let buffer: Rc<dyn SurfaceBuffer> = ShellBitmapBuffer::new(cursor.image.clone());
                if let Some(surface) = t.surface_mut(id) {
                    surface.attach(Some(&buffer), Point::default());
                    surface.damage_buffer(Rect::from_origin_size(
                        Point::default(),
                        cursor.image.size(),
                    ));
                    surface.set_buffer_scale(cursor.scale.max(1));
                }
                self.buffer = Some(buffer);
                t.commit(id);
            }
        }
        self.cursor = cursor;
    }
    /// The actual shell pointer owns focus; never change another client's cursor.
    pub fn apply(
        &self,
        t: &mut SurfaceHierarchy,
        pointer: &Pointer,
        window: SurfaceId,
        view_shape: ToolkitCursorShape,
    ) {
        if pointer.focused_surface() != Some(window) {
            return;
        }
        if let Some(cursor) = &self.cursor {
            if let Some(image) = self.surface.filter(|_| !cursor.image.is_null()) {
                pointer.set_cursor(t, Some(image), cursor.hotspot);
            } else {
                pointer.set_cursor_shape(t, cursor.shape);
            }
        } else {
            pointer.set_cursor_shape(t, seat_cursor(view_shape));
        }
    }
    pub fn shutdown(&mut self, t: &mut SurfaceHierarchy) {
        if let Some(id) = self.surface.take() {
            t.destroy_surface(id);
        }
        self.buffer.take();
    }
}
