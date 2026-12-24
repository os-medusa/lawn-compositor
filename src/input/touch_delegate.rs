// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/touch_delegate.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{touch::Touch, types::Timestamp};
use crate::compositor::sub_surface::SurfaceId;
use lawn_toolkit::base::geometry::PointF;
pub trait TouchDelegate {
    fn on_touch_destroying(&self, touch: &Touch);
    fn can_accept_touch_events_for_surface(&self, surface: SurfaceId) -> bool;
    fn on_touch_down(&self, surface: SurfaceId, timestamp: Timestamp, id: i32, location: PointF);
    fn on_touch_up(&self, timestamp: Timestamp, id: i32);
    fn on_touch_motion(&self, timestamp: Timestamp, id: i32, location: PointF);
    fn on_touch_frame(&self);
    fn on_touch_cancel(&self);
}
