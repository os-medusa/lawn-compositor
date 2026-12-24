// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/pointer_gesture_pinch_delegate.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{pointer::Pointer, types::Timestamp};
use crate::compositor::sub_surface::SurfaceId;
use lawn_toolkit::base::geometry::PointF;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GestureType {
    Swipe,
    Pinch,
    Hold,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GestureUpdate {
    pub delta: PointF,
    pub unaccelerated_delta: PointF,
    pub scale: f64,
    pub rotation: f64,
}
impl Default for GestureUpdate {
    fn default() -> Self {
        Self {
            delta: PointF::default(),
            unaccelerated_delta: PointF::default(),
            scale: 1.,
            rotation: 0.,
        }
    }
}
pub trait PointerGestureDelegate {
    fn on_pointer_destroying(&self, pointer: &Pointer);
    fn gesture_type(&self) -> GestureType;
    fn on_pointer_gesture_begin(&self, timestamp: Timestamp, surface: SurfaceId, fingers: u32);
    fn on_pointer_gesture_update(&self, timestamp: Timestamp, update: &GestureUpdate);
    fn on_pointer_gesture_end(&self, timestamp: Timestamp, cancelled: bool);
}
