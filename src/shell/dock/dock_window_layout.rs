// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Original DockWindow geometry and fit helpers, independent of the view.
use super::{
    dock_material::device_step,
    dock_metrics::{DockMetrics, DrawnDockMetrics},
    dock_settings::{Direction, DockSettings, LARGEST_MAGNIFIED_ICON_SIZE, Style},
};
use lawn_toolkit::base::{geometry::Rect, region::Region};

#[derive(Clone, Copy, Debug)]
pub struct DockOutput {
    pub bounds: Rect,
    pub work_area: Rect,
    pub scale: f64,
}
pub fn edge_gap(settings: &DockSettings) -> i32 {
    if settings.style() == Style::Docked {
        0
    } else {
        settings.edge_margins() / 2
    }
}
pub fn window_across(settings: &DockSettings, output: Option<DockOutput>, thickness: i32) -> i32 {
    let step = output.map_or(1, |output| device_step(output.scale));
    (thickness + edge_gap(settings) + step - 1) / step * step
}
pub fn window_rect(settings: &DockSettings, output: Option<DockOutput>, thickness: i32) -> Rect {
    let Some(output) = output else {
        return Rect::default();
    };
    let screen = output.bounds;
    let available = output.work_area;
    let bottom = settings.direction() == Direction::Bottom;
    let step = device_step(output.scale);
    let margins = if settings.magnification() {
        0
    } else {
        edge_gap(settings) / step * step
    };
    let length = if bottom {
        screen.width()
    } else {
        available.height()
    } - 2 * margins;
    let across = window_across(settings, Some(output), thickness);
    match settings.direction() {
        Direction::Left => Rect::new(
            screen.x(),
            available.y() + (available.height() - length) / 2,
            across,
            length,
        ),
        Direction::Right => Rect::new(
            screen.right() - across,
            available.y() + (available.height() - length) / 2,
            across,
            length,
        ),
        _ => Rect::new(
            screen.x() + (screen.width() - length) / 2,
            screen.bottom() - across,
            length,
            across,
        ),
    }
}
pub fn window_icon_size(metrics: DockMetrics, from: DrawnDockMetrics) -> i32 {
    metrics.icon_size.max(from.icon_size.ceil() as i32)
}
pub fn rest_window_thickness(metrics: DockMetrics, from: DrawnDockMetrics) -> i32 {
    let metrics = DockMetrics::for_icon_size(window_icon_size(metrics, from));
    metrics.thickness() + metrics.bounce_room()
}
pub fn window_thickness(
    settings: &DockSettings,
    metrics: DockMetrics,
    from: DrawnDockMetrics,
) -> i32 {
    let rest = rest_window_thickness(metrics, from);
    if !settings.magnification() {
        return rest;
    }
    let metrics = DockMetrics::for_icon_size(window_icon_size(metrics, from));
    let magnified = metrics.dot_area_size()
        + metrics.icon_size.max(LARGEST_MAGNIFIED_ICON_SIZE)
        + metrics.outer_padding.max(metrics.bounce_height());
    rest.max(magnified)
}
pub fn magnified_icon_size(settings: &DockSettings, metrics: DockMetrics) -> i32 {
    metrics.icon_size.max(settings.magnified_icon_size())
}
pub fn magnified_reach(settings: &DockSettings, metrics: DockMetrics) -> i32 {
    if settings.magnification() {
        magnified_icon_size(settings, metrics) - metrics.icon_size
    } else {
        0
    }
}
pub fn fitted_metrics(
    settings: &DockSettings,
    output: Option<DockOutput>,
    application_count: i32,
    pinned_count: i32,
    minimized_count: i32,
    drop_gap: bool,
) -> DockMetrics {
    let item_count = application_count + i32::from(drop_gap) + 1 + minimized_count;
    let separator_count = if application_count > pinned_count {
        2
    } else {
        1
    };
    let mut metrics = DockMetrics::for_icon_size(settings.icon_size());
    if let Some(output) = output {
        let bound = if settings.direction() == Direction::Bottom {
            output.bounds.width()
        } else {
            output.work_area.height()
        };
        let fits = |m: DockMetrics| {
            let room = edge_gap(settings).max(m.end_room());
            m.length(item_count) + separator_count * m.section_extent() <= bound - 2 * room
        };
        while !fits(metrics) && metrics.icon_size > 1 {
            metrics = DockMetrics::for_icon_size(metrics.icon_size - 1);
        }
    }
    metrics
}
pub fn fit_to_window(slot: Rect, window: Rect) -> Rect {
    if slot.is_empty() || window.is_empty() {
        return slot;
    }
    let scale = (f64::from(slot.width()) / f64::from(window.width()))
        .min(f64::from(slot.height()) / f64::from(window.height()));
    let width = f64::from(window.width()) * scale;
    let height = f64::from(window.height()) * scale;
    let x = f64::from(slot.x()) + f64::from(slot.width()) / 2. - width / 2.;
    let y = f64::from(slot.y()) + f64::from(slot.height()) / 2. - height / 2.;
    let left = x.floor() as i32;
    let top = y.floor() as i32;
    Rect::new(
        left,
        top,
        (x + width).ceil() as i32 - left,
        (y + height).ceil() as i32 - top,
    )
    .intersected(slot)
}
pub fn rounded_region(rect: Rect, radius: f64) -> Region {
    let height = rect.height();
    let radius = radius.min(f64::from(rect.width().min(height)) / 2.);
    let mut rows = Vec::new();
    for y in 0..height {
        let centre = f64::from(y) + 0.5;
        let dy = if centre < radius {
            radius - centre
        } else if centre > f64::from(height) - radius {
            centre - (f64::from(height) - radius)
        } else {
            0.
        };
        let inset = if dy > 0. {
            radius - (radius * radius - dy * dy).max(0.).sqrt()
        } else {
            0.
        };
        let left = inset.round() as i32;
        if rect.width() - 2 * left > 0 {
            rows.push(Rect::new(
                rect.x() + left,
                rect.y() + y,
                rect.width() - 2 * left,
                1,
            ));
        }
    }
    Region::from_rects(&rows)
}
pub fn place(position: f64, rest: f64, pixel_ratio: f64) -> f64 {
    rest + ((position - rest) * pixel_ratio).round() / pixel_ratio
}
