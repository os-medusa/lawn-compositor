// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    pointer_gesture_delegate::{GestureType, GestureUpdate},
    types::Timestamp,
};
/// A gesture claimed at begin is owned by the compositor until end.
pub trait GestureFilter {
    fn claim_gesture(&self, timestamp: Timestamp, kind: GestureType, fingers: u32) -> bool;
    fn on_gesture_update(&self, timestamp: Timestamp, update: &GestureUpdate);
    fn on_gesture_end(&self, timestamp: Timestamp, cancelled: bool);
}
