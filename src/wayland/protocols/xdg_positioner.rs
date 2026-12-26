// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/wayland_positioner.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
//! Original XDG popup positioner geometry, distinct from WM anchored placement.
use lawn_toolkit::base::geometry::{Point, Rect, Size};
#[derive(Clone, Copy)]
struct Range {
    start: i64,
    end: i64,
}
impl Range {
    fn translated(self, offset: i64) -> Self {
        Self {
            start: self.start + offset,
            end: self.end + offset,
        }
    }
    fn center(self) -> i64 {
        self.start + (self.end - self.start) / 2
    }
}
#[derive(Clone, Copy, Default)]
struct Adjustment {
    flip: bool,
    slide: bool,
    resize: bool,
}
impl Adjustment {
    fn masks(field: u32, flip: u32, slide: u32, resize: u32) -> Self {
        Self {
            flip: field & flip != 0,
            slide: field & slide != 0,
            resize: field & resize != 0,
        }
    }
    fn all(self) -> bool {
        self.flip && self.slide && self.resize
    }
}
fn directions(value: u32) -> (i64, i64) {
    match value {
        1 => (0, -1),
        2 => (0, 1),
        3 => (-1, 0),
        4 => (1, 0),
        5 => (-1, -1),
        6 => (-1, 1),
        7 => (1, -1),
        8 => (1, 1),
        _ => (0, 0),
    }
}
fn calculate(
    adjust: Adjustment,
    work: i64,
    anchor_range: Range,
    size: i64,
    offset: i64,
    anchor: i64,
    gravity: i64,
) -> Range {
    if adjust.flip {
        return calculate(
            Adjustment {
                flip: false,
                ..adjust
            },
            work,
            anchor_range,
            size,
            -offset,
            -anchor,
            -gravity,
        );
    }
    if adjust.resize {
        let raw = calculate(
            Adjustment {
                flip: false,
                resize: false,
                ..adjust
            },
            work,
            anchor_range,
            size,
            offset,
            anchor,
            gravity,
        );
        return Range {
            start: raw.start.max(0),
            end: raw.end.min(work),
        };
    }
    if adjust.slide {
        let mut raw = calculate(
            Adjustment::default(),
            work,
            anchor_range,
            size,
            offset,
            anchor,
            gravity,
        );
        if raw.end > work {
            raw = raw.translated(work - raw.end);
        }
        if raw.start < 0 {
            raw = raw.translated(-raw.start);
        }
        return raw;
    }
    let start = offset
        + match anchor {
            -1 => anchor_range.start,
            1 => anchor_range.end,
            _ => anchor_range.center(),
        }
        - match gravity {
            -1 => size,
            1 => 0,
            _ => size / 2,
        };
    Range {
        start,
        end: start + size,
    }
}
fn best(
    work: Range,
    anchor_range: Range,
    size: i64,
    offset: i64,
    anchor: i64,
    gravity: i64,
    valid: Adjustment,
    avoid_occlusion: bool,
) -> Range {
    if work.start != 0 {
        let shift = -work.start;
        return best(
            work.translated(shift),
            anchor_range.translated(shift),
            size,
            offset,
            anchor,
            gravity,
            valid,
            avoid_occlusion,
        )
        .translated(-shift);
    }
    let (mut preferred_best, mut constrained_best, mut visibility_best) = (false, true, 0i64);
    let mut position_best = Range { start: 0, end: 0 };
    let mut empty_fallback = None;
    let mut found = false;
    for field in 0..8 {
        let adjust = Adjustment::masks(field, 1, 2, 4);
        if (adjust.flip && !valid.flip)
            || (adjust.slide && !valid.slide)
            || (adjust.resize && !valid.resize)
        {
            continue;
        }
        let position = calculate(
            adjust,
            work.end,
            anchor_range,
            size,
            offset,
            anchor,
            gravity,
        );
        let constrained = position.start < 0 || position.end > work.end;
        // A resized candidate may be wholly outside the work area, yielding
        // an empty or reversed range. An intersection has no negative
        // length; such a candidate must not outrank a visible popup.
        let visibility = (position.end.min(work.end) - position.start.max(0)).max(0);
        let preferred = !(avoid_occlusion && adjust.slide) && !constrained;
        if visibility == 0 {
            // Preserve the original minimum-size fallback for wholly
            // offscreen anchors when no positive nonoccluding candidate
            // exists. Keep it outside the normal visibility ranking, and
            // never carry a reversed interval into the resulting geometry.
            if preferred && empty_fallback.is_none() {
                empty_fallback = Some(Range {
                    start: position.start,
                    end: position.start,
                });
            }
            continue;
        }
        let better = if preferred {
            !preferred_best || visibility > visibility_best
        } else {
            !constrained && constrained_best
        };
        if better {
            found = true;
            preferred_best = preferred;
            constrained_best = constrained;
            visibility_best = visibility;
            position_best = position;
        }
    }
    if !preferred_best && let Some(position) = empty_fallback {
        return position;
    }
    if !found && !valid.all() {
        return best(
            work,
            anchor_range,
            size,
            offset,
            anchor,
            gravity,
            Adjustment {
                flip: true,
                slide: true,
                resize: true,
            },
            avoid_occlusion,
        );
    }
    position_best
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PositionerResult {
    pub origin: Point,
    pub size: Size,
}
impl PositionerResult {
    pub fn to_rect(self) -> Rect {
        Rect::from_origin_size(self.origin, self.size)
    }
}
#[derive(Clone)]
pub struct WaylandPositioner {
    size: Size,
    anchor_rect: Rect,
    anchor: (i64, i64),
    gravity: (i64, i64),
    adjustment: u32,
    offset: Point,
}
impl Default for WaylandPositioner {
    fn default() -> Self {
        Self {
            size: Size::new(-1, -1),
            anchor_rect: Rect::default(),
            anchor: (0, 0),
            gravity: (0, 0),
            adjustment: 0,
            offset: Point::default(),
        }
    }
}
impl WaylandPositioner {
    pub fn set_size(&mut self, size: Size) {
        self.size = size;
    }
    pub fn set_anchor_rect(&mut self, rect: Rect) {
        self.anchor_rect = rect;
    }
    pub fn set_anchor(&mut self, value: u32) {
        self.anchor = directions(value);
    }
    pub fn set_gravity(&mut self, value: u32) {
        self.gravity = directions(value);
    }
    pub fn set_adjustment(&mut self, value: u32) {
        self.adjustment = value;
    }
    pub fn set_offset(&mut self, point: Point) {
        self.offset = point;
    }
    pub fn size(&self) -> Size {
        self.size
    }
    pub fn calculate_bounds(&self, work: Rect) -> PositionerResult {
        self.calculate_bounds_offset(work, Point::default())
    }
    pub fn calculate_bounds_offset(&self, work: Rect, anchor_offset: Point) -> PositionerResult {
        let ax = Adjustment::masks(self.adjustment, 4, 1, 16);
        let ay = Adjustment::masks(self.adjustment, 8, 2, 32);
        let x_occluded = !(self.anchor.0 == self.gravity.0 && self.anchor.0 != 0);
        let y_occluded = !(self.anchor.1 == self.gravity.1 && self.anchor.1 != 0);
        let range = |v: i32, len: i32, delta: i32| {
            let start = i64::from(v) + i64::from(delta);
            Range {
                start,
                end: start + i64::from(len),
            }
        };
        let x = best(
            range(work.x(), work.width(), 0),
            range(
                self.anchor_rect.x(),
                self.anchor_rect.width(),
                anchor_offset.x,
            ),
            i64::from(self.size.width),
            i64::from(self.offset.x),
            self.anchor.0,
            self.gravity.0,
            ax,
            y_occluded && !x_occluded,
        );
        let y = best(
            range(work.y(), work.height(), 0),
            range(
                self.anchor_rect.y(),
                self.anchor_rect.height(),
                anchor_offset.y,
            ),
            i64::from(self.size.height),
            i64::from(self.offset.y),
            self.anchor.1,
            self.gravity.1,
            ay,
            x_occluded && !y_occluded,
        );
        let int = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        PositionerResult {
            origin: Point::new(int(x.start), int(y.start)),
            size: Size::new(int((x.end - x.start).max(1)), int((y.end - y.start).max(1))),
        }
    }
}
