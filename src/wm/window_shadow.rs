// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{shadow_types::ShadowElevation, window::Window};
use crate::compositor::sub_surface::SurfaceHierarchy;
use lawn_toolkit::base::geometry::Rect;
use std::rc::Rc;
pub trait WindowShadow {
    fn set_elevation(&self, tree: &SurfaceHierarchy, elevation: ShadowElevation);
    fn elevation(&self) -> ShadowElevation;
    fn set_opacity(&self, opacity: f32);
    fn opacity(&self) -> f32;
    fn set_content_bounds(&self, tree: &SurfaceHierarchy, bounds: Rect);
    fn content_bounds(&self) -> Rect;
    fn shadow_bounds(&self) -> Rect;
    fn stack_at_bottom(&self);
    /// Detach the native scene child synchronously when the controller
    /// retires its unique source ownership, even if a Rust observer held a reference.
    fn detach(&self);
}
pub trait ShadowProvider {
    fn create_shadow(
        &self,
        tree: &SurfaceHierarchy,
        window: &Rc<Window>,
    ) -> Option<Rc<dyn WindowShadow>>;
}
