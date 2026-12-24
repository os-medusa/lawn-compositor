// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/pointer_delegate.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{
    pointer::Pointer,
    types::{ButtonFlags, Timestamp},
};
use crate::compositor::sub_surface::SurfaceId;
use lawn_toolkit::base::geometry::PointF;
pub trait PointerDelegate {
    fn on_pointer_destroying(&self, pointer: &Pointer);
    fn can_accept_pointer_events_for_surface(&self, surface: SurfaceId) -> bool;
    fn on_pointer_enter(&self, surface: SurfaceId, location: PointF, pressed_buttons: ButtonFlags);
    fn on_pointer_leave(&self, surface: SurfaceId);
    fn on_pointer_motion(&self, timestamp: Timestamp, location: PointF);
    fn on_pointer_button(&self, timestamp: Timestamp, changed: ButtonFlags, pressed: bool);
    fn on_pointer_scroll(&self, timestamp: Timestamp, offset: PointF, discrete: bool);
    fn on_finger_scroll_stop(&self, timestamp: Timestamp);
    fn on_pointer_frame(&self);
}
