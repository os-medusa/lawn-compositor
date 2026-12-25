// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! UserGrid and outer AuthScreen layout in src/auth/auth_view.cpp.
use lawn_toolkit::{
    base::geometry::{RectF, SizeF},
    ui::cell_layout::centered_start,
};
const AVATAR: f64 = 64.;
const TILE: f64 = 96.;
const HALO: f64 = 6.;
const COLUMN_GAP: f64 = 8.;
const ROW_GAP: f64 = 16.;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridAction {
    Ignored,
    Handled,
    Activate(Option<usize>),
    Cancel,
}
#[derive(Default, Debug)]
pub struct UserGrid {
    count: usize,
    current: Option<usize>,
    highlight: usize,
    keyboard: bool,
}
impl UserGrid {
    pub fn set_users(&mut self, count: usize) {
        self.count = count;
    }
    pub fn set_current_index(&mut self, current: Option<usize>) {
        self.current = current;
    }
    pub fn reset(&mut self) {
        self.highlight = self.current.unwrap_or(0).min(self.count.saturating_sub(1));
        self.keyboard = false;
    }
    pub fn highlight(&self) -> Option<usize> {
        (self.keyboard && self.count > 0).then_some(self.highlight)
    }
    pub fn tile_alpha(&self, idx: usize, hover: bool) -> f64 {
        if hover || self.highlight() == Some(idx) {
            0.24
        } else if self.current == Some(idx) {
            0.12
        } else {
            0.0
        }
    }
    fn columns(&self, width: f64) -> usize {
        (((width + COLUMN_GAP) / (TILE + COLUMN_GAP)).floor() as usize).clamp(1, self.count.max(1))
    }
    fn tile_height(&self, first_name_height: f64) -> f64 {
        if self.count == 0 {
            0.
        } else {
            AVATAR + 2. * HALO + 6. + first_name_height
        }
    }
    pub fn size_for(&self, width: f64, first_name_height: f64) -> SizeF {
        if self.count == 0 {
            return SizeF::default();
        }
        let cols = self.columns(width);
        let rows = self.count.div_ceil(cols);
        SizeF::new(
            cols as f64 * TILE + (cols - 1) as f64 * COLUMN_GAP,
            rows as f64 * self.tile_height(first_name_height) + (rows - 1) as f64 * ROW_GAP,
        )
    }
    pub fn layout(&self, width: f64, first_name_height: f64) -> Vec<RectF> {
        let cols = self.columns(width);
        let h = self.tile_height(first_name_height);
        (0..self.count)
            .map(|i| {
                let row = i / cols;
                let in_row = cols.min(self.count - row * cols);
                let w = in_row as f64 * TILE + (in_row - 1) as f64 * COLUMN_GAP;
                RectF::new(
                    centered_start(width, w) + (i % cols) as f64 * (TILE + COLUMN_GAP),
                    row as f64 * (h + ROW_GAP),
                    TILE,
                    h,
                )
            })
            .collect()
    }
    pub fn key(&mut self, keysym: u32, width: f64) -> GridAction {
        let cols = self.columns(width);
        let last = self.count.saturating_sub(1);
        self.highlight = match keysym {
            0xff51 => self.highlight.saturating_sub(1),
            0xff53 => self.highlight.saturating_add(1).min(last),
            0xff52 => self.highlight.checked_sub(cols).unwrap_or(self.highlight),
            0xff54 => self
                .highlight
                .checked_add(cols)
                .filter(|&v| v < self.count)
                .unwrap_or(self.highlight),
            0xff0d | 0xff8d => {
                return if self.count == 0 {
                    GridAction::Handled
                } else {
                    GridAction::Activate(if self.keyboard {
                        Some(self.highlight)
                    } else {
                        self.current
                    })
                };
            }
            0xff1b => return GridAction::Cancel,
            _ => return GridAction::Ignored,
        }
        .min(last);
        self.keyboard = true;
        GridAction::Handled
    }
}
pub struct ScreenLayout {
    pub date: RectF,
    pub time: RectF,
    pub pod: RectF,
    pub picker: RectF,
}
/// Layout uses preferred sizes from actual toolkit widgets. Never estimates
/// label metrics from character count or decides which users can authenticate.
pub fn screen_layout(
    screen: SizeF,
    date: SizeF,
    time: SizeF,
    pod_height: f64,
    grid: SizeF,
) -> ScreenLayout {
    let time_width = (time.width - 3.5).max(0.);
    let col = date.width.max(time_width);
    let left = centered_start(screen.width, col);
    let pod_width = (screen.width - 48.).min(240.);
    ScreenLayout {
        date: RectF::new(
            left + centered_start(col, date.width),
            56.,
            date.width,
            date.height,
        ),
        time: RectF::new(
            left + centered_start(col, time_width),
            56. + date.height - 4.,
            time.width,
            time.height,
        ),
        pod: RectF::new(
            centered_start(screen.width, pod_width),
            screen.height - 64. - pod_height,
            pod_width,
            pod_height,
        ),
        picker: RectF::new(
            centered_start(screen.width, grid.width),
            (screen.height - 64. - pod_height - HALO).min(screen.height - 64. - grid.height),
            grid.width,
            grid.height,
        ),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rows_are_centered_and_arrow_keys_keep_the_column_at_edges() {
        let mut g = UserGrid::default();
        assert_eq!(g.size_for(0., 15.), SizeF::default());
        g.set_users(5);
        g.set_current_index(Some(2));
        g.reset();
        assert_eq!(g.key(0xff0d, 304.), GridAction::Activate(Some(2)));
        assert_eq!(g.highlight(), None);
        assert_eq!(g.tile_alpha(2, false), 0.12);
        assert_eq!(g.size_for(304., 15.), SizeF::new(304., 210.));
        let rects = g.layout(304., 15.);
        assert_eq!(rects[3], RectF::new(52., 113., 96., 97.));
        assert_eq!(rects[4].x(), 156.);
        assert_eq!(g.key(0xff54, 304.), GridAction::Handled);
        assert_eq!(g.highlight(), Some(2));
        g.key(0xff51, 304.);
        g.key(0xff54, 304.);
        assert_eq!(g.highlight(), Some(4));
        assert_eq!(g.tile_alpha(4, false), 0.24);
        g.key(0xff52, 304.);
        assert_eq!(g.key(0xff8d, 304.), GridAction::Activate(Some(1)));
        assert_eq!(g.key(0xff1b, 304.), GridAction::Cancel);
    }
    #[test]
    fn auth_screen_uses_original_clock_spacing_and_pod_bottom_margin() {
        let l = screen_layout(
            SizeF::new(801., 600.),
            SizeF::new(81., 20.),
            SizeF::new(103.5, 70.),
            140.,
            SizeF::new(304., 210.),
        );
        assert_eq!(l.date.y(), 56.);
        assert_eq!(l.time.y(), 72.);
        assert_eq!(l.pod, RectF::new(281., 396., 240., 140.));
        assert_eq!(l.picker.y(), 326.);
    }
}
