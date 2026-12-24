// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::types::Timestamp;
use crate::render::output_scheduler::MILLISECOND;
use lawn_toolkit::base::geometry::{PointF, SizeF};
const CLOSE_HORIZONTAL: f64 = 45.;
const CLOSE_VERTICAL: f64 = 45.;
const TOGETHER: i64 = 100 * MILLISECOND;
const RESTING_AGE: i64 = 500 * MILLISECOND;
const RESTING_TRAVEL: f64 = 10.;
const THUMB_ZONE: f64 = 10.;
const PALM_EDGE_MIN_WIDTH: f64 = 70.;
const PALM_EDGE: f64 = 8.;
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TouchpadContact {
    /// Position in millimeters from the pad's upper left corner.
    pub origin: PointF,
    pub position: PointF,
    pub down_time: Timestamp,
}
fn in_palm_edge(contact: &TouchpadContact, width: f64) -> bool {
    if width < PALM_EDGE_MIN_WIDTH {
        return false;
    }
    let edge = PALM_EDGE.min(width * 0.08);
    contact.origin.x < edge || contact.origin.x > width - edge
}
pub fn is_two_finger_click(
    first: &TouchpadContact,
    second: &TouchpadContact,
    press_time: Timestamp,
    pad: SizeF,
) -> bool {
    if in_palm_edge(first, pad.width) || in_palm_edge(second, pad.width) {
        return false;
    }
    let dx = (first.position.x - second.position.x).abs();
    let dy = (first.position.y - second.position.y).abs();
    if (dx / CLOSE_HORIZONTAL).powi(2) + (dy / CLOSE_VERTICAL).powi(2) >= 1. {
        return false;
    }
    let (older, newer) = if first.down_time <= second.down_time {
        (first, second)
    } else {
        (second, first)
    };
    if newer.down_time - older.down_time < TOGETHER {
        return true;
    }
    let in_thumb_zone = |contact: &TouchpadContact| contact.position.y > pad.height - THUMB_ZONE;
    let travel = older.position - older.origin;
    let older_resting =
        press_time - older.down_time >= RESTING_AGE && travel.x.hypot(travel.y) < RESTING_TRAVEL;
    if older_resting && in_thumb_zone(older) {
        return false;
    }
    if dx < dy && (in_thumb_zone(first) || in_thumb_zone(second)) {
        return false;
    }
    true
}
