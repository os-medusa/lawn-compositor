// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use lawn_toolkit::base::geometry::{PointF, Rect, RectF, Size, SizeF};

const FIRST_GROWTH: f64 = 1. / 64.;
const LAST_GROWTH_PIXELS: f64 = 0.5;
const SCALE_TOLERANCE: f64 = 1e-3;
#[derive(Default)]
struct Row {
    windows: Vec<usize>,
    width: f64,
    height: f64,
}
#[derive(Default)]
struct Layout {
    rows: Vec<Row>,
    scale: f64,
}
struct Cell {
    centre: PointF,
    size: SizeF,
}

fn rows_of(windows: &[Cell], count: usize) -> Vec<Row> {
    let mut order: Vec<_> = (0..windows.len()).collect();
    order.sort_by(|&a, &b| windows[a].centre.y.total_cmp(&windows[b].centre.y));
    let total = windows.iter().map(|window| window.size.width).sum::<f64>();
    let share = total / count as f64;
    let mut rows = vec![Row::default()];
    for index in order {
        let width = windows[index].size.width;
        let row = rows.last().unwrap();
        if !row.windows.is_empty()
            && rows.len() < count
            && row.width + width - share > share - row.width
        {
            rows.push(Row::default());
        }
        let target = rows.last_mut().unwrap();
        target.windows.push(index);
        target.width += width;
        target.height = target.height.max(windows[index].size.height);
    }
    for row in &mut rows {
        row.windows
            .sort_by(|&a, &b| windows[a].centre.x.total_cmp(&windows[b].centre.x));
    }
    rows
}
fn fitting_scale(rows: &[Row], area: RectF, gap: f64) -> f64 {
    let mut scale: f64 = 1.;
    let mut heights = 0.;
    for row in rows {
        let room = area.width() - (row.windows.len() - 1) as f64 * gap;
        scale = scale.min(room / row.width);
        heights += row.height;
    }
    scale = scale.min((area.height() - (rows.len() - 1) as f64 * gap) / heights);
    scale.max(0.)
}
fn gap_between(a: RectF, b: RectF) -> f64 {
    let horizontal = (b.x() - a.right()).max(a.x() - b.right());
    let vertical = (b.y() - a.bottom()).max(a.y() - b.bottom());
    horizontal.max(vertical)
}
fn fits(rects: &[RectF], inside: RectF, candidate: RectF, index: usize, gap: f64) -> bool {
    if !inside.contains_rect(candidate) {
        return false;
    }
    rects
        .iter()
        .enumerate()
        .all(|(other, &rect)| other == index || gap_between(candidate, rect) >= gap - 1e-6)
}
fn fill_gaps(rects: &mut [RectF], windows: &[Rect], area: RectF, gap: f64) {
    let inside = area.adjusted(-1e-6, -1e-6, 1e-6, 1e-6);
    let widest = windows
        .iter()
        .map(|window| window.width())
        .max()
        .unwrap_or(0);
    const ANCHORS: [(f64, f64); 5] = [(0.5, 0.5), (0., 0.), (1., 0.), (0., 1.), (1., 1.)];
    let mut growth = FIRST_GROWTH;
    while growth * f64::from(widest) >= LAST_GROWTH_PIXELS {
        let mut grew = true;
        while grew {
            grew = false;
            for index in 0..rects.len() {
                let rect = rects[index];
                let window = windows[index].size();
                if rect.width() >= f64::from(window.width) {
                    continue;
                }
                let width =
                    f64::from(window.width).min(rect.width() + f64::from(window.width) * growth);
                let height = width * f64::from(window.height) / f64::from(window.width);
                let dw = width - rect.width();
                let dh = height - rect.height();
                for (ax, ay) in ANCHORS {
                    let candidate =
                        RectF::new(rect.x() - dw * ax, rect.y() - dh * ay, width, height);
                    if fits(rects, inside, candidate, index, gap) {
                        rects[index] = candidate;
                        grew = true;
                        break;
                    }
                }
            }
        }
        growth /= 2.;
    }
}
fn snapped(value: f64, device_scale: f64) -> f64 {
    (value * device_scale).round() / device_scale
}

/// Original spreadLayout. Gap in logical pixels, final edges on whole device
/// pixels, returned in input window order. Stable row ordering is significant.
pub fn spread_layout(windows: &[Rect], area: Rect, gap: i32, device_scale: f64) -> Vec<RectF> {
    if windows.is_empty() || area.is_empty() {
        return Vec::new();
    }
    let device_scale = if device_scale > 0. { device_scale } else { 1. };
    let required = f64::from(gap) + 1. / device_scale;
    let bounds = RectF::from(area);
    let sizes: Vec<_> = windows
        .iter()
        .map(|w| Rect::from_origin_size(w.top_left(), w.size().expanded_to(Size::new(1, 1))))
        .collect();
    let largest = sizes
        .iter()
        .map(|w| f64::from(w.width()) * f64::from(w.height()))
        .fold(0., f64::max);
    let cells: Vec<_> = sizes
        .iter()
        .map(|w| {
            let boost = (largest / (f64::from(w.width()) * f64::from(w.height()))).powf(0.25);
            Cell {
                centre: RectF::from(*w).center(),
                size: SizeF::from(w.size()) * boost,
            }
        })
        .collect();
    let mut best = Layout::default();
    for count in 1..=cells.len() {
        let rows = rows_of(&cells, count);
        if rows.len() < count {
            continue;
        }
        let scale = fitting_scale(&rows, bounds, required);
        if best.rows.is_empty() || scale > best.scale * (1. + SCALE_TOLERANCE) {
            best = Layout { rows, scale };
        }
    }
    let mut placed = vec![RectF::default(); sizes.len()];
    let mut height = (best.rows.len() - 1) as f64 * required;
    for row in &best.rows {
        height += row.height * best.scale;
    }
    let mut y = bounds.center().y - height / 2.;
    for row in &best.rows {
        let mut x = bounds.center().x
            - (row.width * best.scale + (row.windows.len() - 1) as f64 * required) / 2.;
        let row_height = row.height * best.scale;
        for &index in &row.windows {
            let cell = cells[index].size * best.scale;
            let size = if cell.width > f64::from(sizes[index].width()) {
                SizeF::from(sizes[index].size())
            } else {
                cell
            };
            placed[index] = RectF::new(
                x + (cell.width - size.width) / 2.,
                y + (row_height - size.height) / 2.,
                size.width,
                size.height,
            );
            x += cell.width + required;
        }
        y += row_height + required;
    }
    fill_gaps(&mut placed, &sizes, bounds, required);
    let extent = placed.iter().copied().fold(RectF::default(), RectF::united);
    let shift = bounds.center() - extent.center();
    placed
        .into_iter()
        .map(|rect| {
            let moved = rect.translated(shift.x, shift.y);
            RectF::from_edges(
                snapped(moved.x(), device_scale),
                snapped(moved.y(), device_scale),
                snapped(moved.right(), device_scale),
                snapped(moved.bottom(), device_scale),
            )
        })
        .collect()
}
