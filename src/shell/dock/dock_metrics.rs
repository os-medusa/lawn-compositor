// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DockMetrics {
    pub icon_size: i32,
    pub icon_gap: i32,
    pub length_padding: i32,
    pub outer_padding: i32,
    pub dot_gap: i32,
    pub dot_size: i32,
    pub edge_padding: i32,
}
impl Default for DockMetrics {
    fn default() -> Self {
        Self {
            icon_size: 54,
            icon_gap: 16,
            length_padding: 16,
            outer_padding: 16,
            dot_gap: 8,
            dot_size: 4,
            edge_padding: 4,
        }
    }
}
impl DockMetrics {
    pub const BASE_ICON_SIZE: i32 = 54;
    pub const END_ROOM_SLOTS: f64 = 0.8;
    pub fn for_icon_size(icon_size: i32) -> Self {
        let icon_size = icon_size.max(1);
        let scale = f64::from(icon_size) / f64::from(Self::BASE_ICON_SIZE);
        let scaled = |value: i32| ((f64::from(value) * scale + 0.5).floor() as i32).max(1);
        Self {
            icon_size,
            icon_gap: scaled(16),
            length_padding: scaled(16),
            outer_padding: scaled(16),
            dot_gap: scaled(8),
            dot_size: scaled(4),
            edge_padding: scaled(4),
        }
    }
    pub fn thickness(self) -> i32 {
        self.edge_padding + self.dot_size + self.dot_gap + self.icon_size + self.outer_padding
    }
    pub fn section_extent(self) -> i32 {
        (f64::from(self.icon_gap) * 1.5 + 0.5).floor() as i32
    }
    pub fn pitch(self) -> i32 {
        self.icon_size + self.icon_gap
    }
    pub fn dot_area_size(self) -> i32 {
        self.edge_padding + self.dot_size + self.dot_gap
    }
    pub fn bounce_height(self) -> i32 {
        (f64::from(self.icon_size) * 0.35 + 0.5).floor() as i32
    }
    pub fn bounce_room(self) -> i32 {
        (self.bounce_height() - self.outer_padding).max(0)
    }
    pub fn end_room(self) -> i32 {
        (f64::from(self.pitch()) * Self::END_ROOM_SLOTS).ceil() as i32
    }
    pub fn length(self, item_count: i32) -> i32 {
        self.length_padding * 2
            + item_count * self.icon_size
            + (item_count - 1).max(0) * self.icon_gap
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawnDockMetrics {
    pub icon_size: f64,
    pub icon_gap: f64,
    pub length_padding: f64,
    pub outer_padding: f64,
    pub dot_gap: f64,
    pub dot_size: f64,
    pub edge_padding: f64,
    pub separator_extent: f64,
    pub thickness: f64,
}
impl Default for DrawnDockMetrics {
    fn default() -> Self {
        Self::of(DockMetrics::default())
    }
}
impl DrawnDockMetrics {
    pub fn of(metrics: DockMetrics) -> Self {
        Self {
            icon_size: f64::from(metrics.icon_size),
            icon_gap: f64::from(metrics.icon_gap),
            length_padding: f64::from(metrics.length_padding),
            outer_padding: f64::from(metrics.outer_padding),
            dot_gap: f64::from(metrics.dot_gap),
            dot_size: f64::from(metrics.dot_size),
            edge_padding: f64::from(metrics.edge_padding),
            separator_extent: f64::from(metrics.section_extent()),
            thickness: f64::from(metrics.thickness()),
        }
    }
    pub fn blend(from: Self, to: Self, progress: f64) -> Self {
        let mix = |a: f64, b: f64| a + (b - a) * progress;
        Self {
            icon_size: mix(from.icon_size, to.icon_size),
            icon_gap: mix(from.icon_gap, to.icon_gap),
            length_padding: mix(from.length_padding, to.length_padding),
            outer_padding: mix(from.outer_padding, to.outer_padding),
            dot_gap: mix(from.dot_gap, to.dot_gap),
            dot_size: mix(from.dot_size, to.dot_size),
            edge_padding: mix(from.edge_padding, to.edge_padding),
            separator_extent: mix(from.separator_extent, to.separator_extent),
            thickness: mix(from.thickness, to.thickness),
        }
    }
}
