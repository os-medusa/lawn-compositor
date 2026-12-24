// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/server_util.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use lawn_toolkit::base::geometry::{Point, PointF, Rect, round_to_int};
use rustix::time::{ClockId, clock_gettime};

/// Source Wayland time is the native monotonic clock, in milliseconds
/// truncated to u32, not the process epoch or wall clock.
pub fn now_in_milliseconds() -> u32 {
    let now = clock_gettime(ClockId::Monotonic);
    ((now.tv_sec as u64)
        .wrapping_mul(1000)
        .wrapping_add(now.tv_nsec as u64 / 1_000_000)) as u32
}
/// Each edge remains within 2^24 of zero before coordinate arithmetic.
pub fn client_rect(x: i32, y: i32, width: i32, height: i32) -> Rect {
    const LIMIT: i64 = 1 << 24;
    let span = |origin: i32, size: i32| {
        let start = i64::from(origin).clamp(-LIMIT, LIMIT);
        let end = (i64::from(origin) + i64::from(size.max(0))).clamp(start, LIMIT);
        (start as i32, (end - start) as i32)
    };
    let (left, w) = span(x, width);
    let (top, h) = span(y, height);
    Rect::new(left, top, w, h)
}
/// Outward-rounded rectangles preserve all partly covered logical pixels.
pub fn client_rect_to_logical(rect: Rect, scale: f64) -> Rect {
    if scale == 1.0 || rect.is_empty() {
        return rect;
    }
    Rect::from_edges(
        (f64::from(rect.x()) / scale).floor() as i32,
        (f64::from(rect.y()) / scale).floor() as i32,
        (f64::from(rect.right()) / scale).ceil() as i32,
        (f64::from(rect.bottom()) / scale).ceil() as i32,
    )
}
pub fn client_point_to_logical(point: Point, scale: f64) -> Point {
    if scale == 1.0 {
        return point;
    }
    Point::new(
        round_to_int(f64::from(point.x) / scale),
        round_to_int(f64::from(point.y) / scale),
    )
}
pub fn logical_to_client(point: PointF, scale: f64) -> PointF {
    point * scale
}
