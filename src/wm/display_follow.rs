// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source WindowManager displayAround, successorOf, fitInside.
use super::types::center_pixel;
use crate::display::display_types::LogicalDisplay;
use lawn_toolkit::base::geometry::{Point, Rect, Size};

pub(super) fn display_around(displays: &[LogicalDisplay], rect: Rect) -> Option<&LogicalDisplay> {
    let mut selected: Option<&LogicalDisplay> = None;
    let mut best = 0;
    for logical in displays {
        let area = logical.bounds.intersected(rect).area();
        if area > best || (area == best && selected.is_some_and(|s| logical.primary && !s.primary))
        {
            selected = Some(logical);
            best = area;
        }
    }
    if selected.is_some() {
        return selected;
    }
    let center = center_pixel(rect);
    let mut nearest = 0;
    for logical in displays {
        let dx = i64::from(
            center
                .x
                .clamp(logical.bounds.left(), logical.bounds.right() - 1),
        ) - i64::from(center.x);
        let dy = i64::from(
            center
                .y
                .clamp(logical.bounds.top(), logical.bounds.bottom() - 1),
        ) - i64::from(center.y);
        let distance = dx * dx + dy * dy;
        if selected.is_none() || distance < nearest {
            selected = Some(logical);
            nearest = distance;
        }
    }
    selected
}
pub(super) fn successor_of<'a>(
    displays: &'a [LogicalDisplay],
    previous: &LogicalDisplay,
) -> Option<&'a LogicalDisplay> {
    displays
        .iter()
        .find(|logical| logical.id == previous.id)
        .or_else(|| {
            displays.iter().find(|logical| {
                previous
                    .destinations
                    .iter()
                    .any(|destination| logical.has_destination(destination))
            })
        })
}
fn fit_inside(rect: Rect, area: Rect, minimum: Size) -> Rect {
    let width = rect.width().min(minimum.width.max(area.width()));
    let height = rect.height().min(minimum.height.max(area.height()));
    Rect::new(
        area.x().max(rect.x().min(area.right() - width)),
        area.y().max(rect.y().min(area.bottom() - height)),
        width,
        height,
    )
}
pub(super) fn follow_rect(
    rect: Rect,
    previous: &[LogicalDisplay],
    displays: &[LogicalDisplay],
    minimum: Size,
    zoned_work_area: impl Fn(&LogicalDisplay) -> Rect,
) -> Rect {
    let Some(from) = display_around(previous, rect).filter(|from| !from.bounds.is_empty()) else {
        return rect;
    };
    let Some(fallback) = displays
        .iter()
        .find(|logical| logical.primary)
        .or_else(|| displays.first())
    else {
        return rect;
    };
    let mut offset = rect.top_left() - from.bounds.top_left();
    let to = successor_of(displays, from);
    if let Some(to) = to.filter(|to| to.bounds.size() == from.bounds.size()) {
        let translation = to.bounds.top_left() - from.bounds.top_left();
        return rect.translated(translation.x, translation.y);
    }
    let to = to.unwrap_or_else(|| {
        offset = Point::new(
            (offset.x as f32 / from.bounds.width() as f32 * fallback.bounds.width() as f32) as i32,
            (offset.y as f32 / from.bounds.height() as f32 * fallback.bounds.height() as f32)
                as i32,
        );
        fallback
    });
    fit_inside(
        Rect::from_origin_size(to.bounds.top_left() + offset, rect.size()),
        zoned_work_area(to),
        minimum,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display::display_types::DisplayId;
    fn logical(id: &str, destinations: &[&str], bounds: Rect, primary: bool) -> LogicalDisplay {
        LogicalDisplay {
            id: DisplayId::new(id),
            destinations: destinations.iter().map(|id| DisplayId::new(*id)).collect(),
            bounds,
            work_area: bounds,
            primary,
            ..LogicalDisplay::default()
        }
    }
    #[test]
    fn source_merge_successor_uses_physical_destination_and_preserves_offset() {
        let old = [
            logical("A", &["A"], Rect::new(0, 0, 1000, 800), true),
            logical("B", &["B"], Rect::new(1000, 0, 1000, 800), false),
        ];
        let new = [logical(
            "mirror",
            &["A", "B"],
            Rect::new(0, 0, 1000, 800),
            true,
        )];
        let rect = Rect::new(1150, 200, 300, 200);
        assert_eq!(
            follow_rect(rect, &old, &new, Size::new(50, 40), |l| l.work_area),
            Rect::new(150, 200, 300, 200)
        );
        // Same destination, different size: preserve absolute offset and
        // fit to the work area, rather than normalize to a new connector.
        let smaller = [logical(
            "mirror",
            &["A", "B"],
            Rect::new(0, 0, 400, 300),
            true,
        )];
        assert_eq!(
            follow_rect(rect, &old, &smaller, Size::new(50, 40), |l| l.work_area),
            Rect::new(100, 100, 300, 200)
        );
    }
}
