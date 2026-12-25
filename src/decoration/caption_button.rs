// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use lawn_toolkit::base::geometry::Rect;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptionButtonType {
    Close,
    Minimize,
    Maximize,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CaptionButton {
    kind: CaptionButtonType,
    geometry: Rect,
    hovered: bool,
    pressed: bool,
}
impl CaptionButton {
    pub fn new(kind: CaptionButtonType) -> Self {
        Self {
            kind,
            geometry: Rect::default(),
            hovered: false,
            pressed: false,
        }
    }
    pub fn kind(&self) -> CaptionButtonType {
        self.kind
    }
    pub fn geometry(&self) -> Rect {
        self.geometry
    }
    pub fn set_geometry(&mut self, r: Rect) {
        self.geometry = r;
    }
    pub fn is_hovered(&self) -> bool {
        self.hovered
    }
    pub fn set_hovered(&mut self, b: bool) -> bool {
        std::mem::replace(&mut self.hovered, b) != b
    }
    pub fn is_pressed(&self) -> bool {
        self.pressed
    }
    pub fn set_pressed(&mut self, b: bool) -> bool {
        std::mem::replace(&mut self.pressed, b) != b
    }
}
