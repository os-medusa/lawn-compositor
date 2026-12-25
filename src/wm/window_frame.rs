// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{types::Insets, window::Window};
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    input::{cursor_shape::CursorShape, types::Timestamp},
};
use lawn_toolkit::base::geometry::{PointF, Rect};
use std::rc::Rc;
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FrameArea {
    #[default]
    None,
    TitleBar,
    CaptionButton,
    ResizeBorder,
}
pub trait WindowFrame {
    fn extents(&self) -> Insets;
    fn input_bounds(&self) -> Rect;
    fn area_at(&self, location: PointF) -> FrameArea;
    fn cursor_shape_at(&self, _location: PointF) -> CursorShape {
        CursorShape::Default
    }
    fn on_pointer_motion(&self, timestamp: Timestamp, location: PointF) -> bool;
    fn on_pointer_button(&self, timestamp: Timestamp, location: PointF, pressed: bool) -> bool;
    fn on_pointer_button_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        location: PointF,
        pressed: bool,
    ) -> bool {
        let _ = t;
        self.on_pointer_button(timestamp, location, pressed)
    }
    fn on_touch_down_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        id: i32,
        location: PointF,
    ) -> bool {
        let _ = t;
        self.on_touch_down(timestamp, id, location)
    }
    fn on_touch_up_in_tree(&self, t: &mut SurfaceHierarchy, timestamp: Timestamp, id: i32) -> bool {
        let _ = t;
        self.on_touch_up(timestamp, id)
    }
    fn on_pointer_leave(&self);
    fn is_tracking_press(&self) -> bool;
    fn cancel_press(&self) {}
    fn title_bar_bounds(&self) -> Rect {
        Rect::default()
    }
    fn caption_button_bounds(&self) -> Vec<Rect> {
        vec![]
    }
    fn on_touch_down(&self, _: Timestamp, _: i32, _: PointF) -> bool {
        false
    }
    fn on_touch_motion(&self, _: Timestamp, _: i32, _: PointF) -> bool {
        false
    }
    fn on_touch_up(&self, _: Timestamp, _: i32) -> bool {
        false
    }
    fn on_touch_cancel(&self) {}
}
pub trait FrameProvider {
    fn create_frame(&self, window: &Window) -> Option<Rc<dyn WindowFrame>>;
    fn create_frame_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        window: &Window,
    ) -> Option<Rc<dyn WindowFrame>> {
        let _ = t;
        self.create_frame(window)
    }
    fn default_extents(&self) -> Insets;
}
