// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/seat_observer.h
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::seat::Seat;
use crate::compositor::sub_surface::{SurfaceHierarchy, SurfaceId};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SeatObserverId(pub(super) u64);
pub trait SeatObserver {
    fn on_surface_focused(
        &self,
        _: &Seat,
        _: &mut SurfaceHierarchy,
        _: Option<SurfaceId>,
        _: Option<SurfaceId>,
    );
    fn on_cursor_changed(&self, _: &Seat) {}
    fn on_cursor_position_changed(&self, _: &Seat) {}
    fn on_keyboard_modifier_updated(&self, _: &Seat) {}
    fn on_keyboard_layout_updated(&self, _: &Seat) {}
    fn on_key_repeat_settings_changed(&self, _: &Seat) {}
    fn on_capabilities_changed(&self, _: &Seat) {}
}
