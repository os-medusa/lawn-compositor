// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::base::geometry::{Rect, Size};
#[derive(Clone, Debug, PartialEq)]
pub struct LaunchpadMetrics {
    pub width: i32,
    pub height: i32,
    pub outer_margin_h: i32,
    pub outer_margin_v: i32,
    pub section_spacing: i32,
    pub search_pixel_size: i32,
    pub search_field_width: i32,
    pub search_field_height: i32,
    pub search_icon_size: i32,
    pub search_icon_gap: i32,
    pub indicator_dot_size: i32,
    pub not_found_pixel_size: i32,
    pub content: Rect,
    pub sidebar: Rect,
    pub grid_header: Rect,
    pub search_row: Rect,
    pub grid_area: Rect,
    pub indicator_row: Rect,
    pub columns: i32,
    pub rows: i32,
    pub page_count: i32,
    pub cell_width: i32,
    pub cell_height: i32,
    pub label_pixel_size: i32,
    pub label_line_height: i32,
    pub icon_size: i32,
    pub cell_spacing: i32,
    pub cell_padding_v: i32,
    pub selection_width: i32,
    pub selection_padding: i32,
}
impl Default for LaunchpadMetrics {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            outer_margin_h: 0,
            outer_margin_v: 0,
            section_spacing: 0,
            search_pixel_size: 0,
            search_field_width: 0,
            search_field_height: 0,
            search_icon_size: 0,
            search_icon_gap: 6,
            indicator_dot_size: 0,
            not_found_pixel_size: 0,
            content: Default::default(),
            sidebar: Default::default(),
            grid_header: Default::default(),
            search_row: Default::default(),
            grid_area: Default::default(),
            indicator_row: Default::default(),
            columns: 1,
            rows: 1,
            page_count: 1,
            cell_width: 64,
            cell_height: 64,
            label_pixel_size: 11,
            label_line_height: 14,
            icon_size: 32,
            cell_spacing: 6,
            cell_padding_v: 0,
            selection_width: 0,
            selection_padding: 0,
        }
    }
}
impl LaunchpadMetrics {
    pub const PANEL_RADIUS: i32 = 18;
    pub fn compute(surface: Size) -> Self {
        use std::cmp::{max, min};
        let mut m = Self::default();
        m.width = surface.width;
        m.height = surface.height;
        m.outer_margin_h = min(18, m.width / 16);
        m.outer_margin_v = min(14, m.height / 18);
        m.section_spacing = 8;
        m.search_pixel_size = 13;
        m.search_icon_size = 16;
        m.indicator_dot_size = 7;
        m.not_found_pixel_size = 16;
        let left = m.outer_margin_h;
        let top = m.outer_margin_v;
        m.content = Rect::new(
            left,
            top,
            max(0, m.width - 2 * left),
            max(0, m.height - 2 * top),
        );

        let cw = m.content.width();
        let ch = m.content.height();
        let header = min(32, ch / 7);
        m.search_field_width = cw;
        m.search_field_height = min(38, ch / 5);
        m.search_row = Rect::new(
            left,
            m.content.bottom() - m.search_field_height,
            cw,
            m.search_field_height,
        );
        let sidebar = if cw >= 624 && ch >= 200 {
            (cw / 4).clamp(155, 190)
        } else {
            0
        };
        let inset = if sidebar != 0 { sidebar + 16 } else { 0 };
        m.sidebar = Rect::new(left, top, sidebar, max(0, m.search_row.y() - top - 12));
        m.grid_header = Rect::new(left + inset, top, cw - inset, header);
        m.indicator_row = Rect::new(
            m.grid_header.x(),
            m.search_row.y() - min(24, ch / 9),
            m.grid_header.width(),
            min(20, ch / 12),
        );
        m.grid_area = Rect::new(
            m.grid_header.x(),
            m.grid_header.bottom(),
            m.grid_header.width(),
            max(0, m.indicator_row.y() - m.grid_header.bottom()),
        );

        m.columns = (m.grid_area.width() / 88).clamp(1, 6);
        m.rows = (m.grid_area.height() / 84).clamp(1, 4);
        m.page_count = m.columns * m.rows;
        m.cell_width = max(1, m.grid_area.width() / m.columns);
        m.cell_height = max(1, m.grid_area.height() / m.rows);
        m.label_pixel_size = 12;
        m.label_line_height = 16;
        m.icon_size = max(1, 46i32.min(m.cell_width - 8).min(m.cell_height - 28));
        m.cell_spacing = 5;
        m.cell_padding_v = max(
            0,
            (m.cell_height - m.icon_size - m.cell_spacing - 2 * m.label_line_height) / 2,
        );
        m.selection_width = max(1, m.cell_width - 4);
        m.selection_padding = 4;
        m
    }
    pub fn page_grid(&self) -> Rect {
        let w = self.cell_width * self.columns;
        let h = self.cell_height * self.rows;
        let half = |v: i32| (v as f64 / 2. + 0.5).floor() as i32;
        Rect::new(
            self.grid_area.x() + half(self.grid_area.width() - w),
            self.grid_area.y() + half(self.grid_area.height() - h),
            w,
            h,
        )
    }
    pub fn cell_rect(&self, index: i32) -> Rect {
        let g = self.page_grid();
        Rect::new(
            g.x() + (index % self.columns) * self.cell_width,
            g.y() + (index / self.columns) * self.cell_height,
            self.cell_width,
            self.cell_height,
        )
    }
    pub fn pages_for(&self, count: i32) -> i32 {
        if count > 0 {
            (count + self.page_count - 1) / self.page_count
        } else {
            0
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}
pub fn move_launchpad_selection(
    selected: i32,
    page: i32,
    total: i32,
    columns: i32,
    page_count: i32,
    direction: Direction,
) -> i32 {
    if total <= 0 || columns <= 0 || page_count <= 0 {
        return -1;
    }
    let page = page.max(0);
    let page_start = page * page_count;
    if selected < 0 || selected / page_count != page {
        return page_start.min(total - 1);
    }
    let i = selected;
    let col = (i - page_start) % columns;
    let row = (i - page_start) / columns;
    let mut next;
    if matches!(direction, Direction::Left | Direction::Right) {
        let forward = direction == Direction::Right;
        let edge = if forward {
            col == columns - 1 || i == total - 1
        } else {
            col == 0
        };
        if !edge {
            next = if forward { i + 1 } else { i - 1 };
        } else {
            let target = if forward { page + 1 } else { page - 1 };
            if target < 0 || target * page_count >= total {
                return -1;
            }
            let start = target * page_count;
            let last = ((start + page_count).min(total) - 1 - start) / columns;
            next = (total - 1)
                .min(start + row.min(last) * columns + if forward { 0 } else { columns - 1 });
        }
    } else {
        next = if direction == Direction::Up {
            i - columns
        } else {
            i + columns
        };
        if next < page_start || next >= page_start + page_count {
            return -1;
        }
        if next >= total && (total - 1 - page_start) / columns > row {
            next = total - 1;
        }
    }
    if next < 0 || next >= total { -1 } else { next }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windowed_grid_and_search_fit_large_and_narrow_cards() {
        for size in [
            Size::new(800, 500),
            Size::new(600, 400),
            Size::new(390, 360),
        ] {
            let m = LaunchpadMetrics::compute(size);
            let client = Rect::new(0, 0, size.width, size.height);
            assert!(client.contains_rect(m.content));
            assert!(client.contains_rect(m.search_row));
            assert!(m.content.contains_rect(m.grid_area));
            assert!(m.search_row.y() >= m.grid_area.bottom());
            assert!(m.icon_size >= 24);
            assert!(m.grid_area.contains_rect(m.cell_rect(0)));
            assert!(m.grid_area.contains_rect(m.cell_rect(m.page_count - 1)));
            assert_eq!(m.columns * m.rows, m.page_count);
        }
    }
    #[test]
    fn arrows_move_within_page_and_turn_at_edges() {
        let m = |i, p, d| move_launchpad_selection(i, p, 30, 6, 24, d);
        use Direction::*;
        for (i, p, d, expected) in [
            (-1, 0, Right, 0),
            (-1, 1, Down, 24),
            (0, 0, Right, 1),
            (0, 0, Left, -1),
            (0, 0, Down, 6),
            (0, 0, Up, -1),
            (17, 0, Right, 24),
            (24, 1, Left, 5),
            (19, 0, Down, -1),
        ] {
            assert_eq!(m(i, p, d), expected);
        }
    }
}
