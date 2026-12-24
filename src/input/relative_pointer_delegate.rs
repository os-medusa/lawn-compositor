// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/relative_pointer_delegate.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{pointer::Pointer, types::Timestamp};
use lawn_toolkit::base::geometry::PointF;
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RelativeMotion {
    pub delta: PointF,
    pub unaccelerated: PointF,
}
pub trait RelativePointerDelegate {
    fn on_pointer_destroying(&self, pointer: &Pointer);
    fn on_pointer_relative_motion(&self, timestamp: Timestamp, motion: &RelativeMotion);
}
