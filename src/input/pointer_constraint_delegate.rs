// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/pointer_constraint_delegate.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use crate::compositor::sub_surface::SurfaceId;
use lawn_toolkit::base::{geometry::PointF, region::Region};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConstraintKind {
    Lock,
    Confine,
}
pub trait PointerConstraintDelegate {
    fn kind(&self) -> ConstraintKind;
    fn on_constraint_activated(&self);
    fn on_already_constrained(&self);
    fn on_constraint_broken(&self);
    fn on_defunct(&self);
    fn is_persistent(&self) -> bool;
    fn constrained_surface(&self) -> Option<SurfaceId>;
    /// Surface-local optional region, clipped to the input region.
    fn region(&self) -> Option<Region>;
    fn cursor_position_hint(&self) -> Option<PointF>;
}
