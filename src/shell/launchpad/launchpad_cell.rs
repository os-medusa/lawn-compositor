// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! LaunchpadCell model + exact geometry, no fabricated glyph metrics.
use super::{
    launchpad_metrics::LaunchpadMetrics,
    launchpad_model::LaunchpadItem,
    launchpad_tween::{Spring, Tween, linear, out_back},
};
use crate::shell::common::count_badge;
use lawn_toolkit::{
    base::geometry::{PointF, RectF},
    ui::geometry::Color,
};
fn js_round(v: f64) -> f64 {
    (v + 0.5).floor()
}
pub fn ink_on(background: Color, alpha: f64) -> Color {
    let linear = |v: u8| {
        let x = f64::from(v) / 255.;
        if x <= 0.04045 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    let lum = 0.2126 * linear(background.r)
        + 0.7152 * linear(background.g)
        + 0.0722 * linear(background.b);
    let v = if 1.05 / (lum + 0.05) >= 3. { 255 } else { 0 };
    Color {
        r: v,
        g: v,
        b: v,
        a: (alpha * 255.).round() as u8,
    }
}
pub fn icon_rect(m: &LaunchpadMetrics) -> RectF {
    let size = m.icon_size as f64;
    RectF::new(
        js_round((m.cell_width as f64 - size) / 2.),
        m.cell_padding_v as f64,
        size,
        size,
    )
}
pub fn label_area(m: &LaunchpadMetrics) -> RectF {
    let w = (m.selection_width - m.cell_spacing).max(1) as f64;
    RectF::new(
        js_round((m.cell_width as f64 - w) / 2.),
        (m.cell_padding_v + m.icon_size + m.cell_spacing) as f64,
        w,
        (2 * m.label_line_height) as f64,
    )
}
pub fn folder_preview_icons(size: f64, count: usize) -> Vec<RectF> {
    let padding = js_round(size * 0.12);
    let gap = js_round(size * 0.04).max(1.);
    let icon = ((size - 2. * padding - 2. * gap) / 3.).floor();
    (0..count.min(9))
        .map(|i| {
            RectF::new(
                padding + (i % 3) as f64 * (icon + gap),
                padding + (i / 3) as f64 * (icon + gap),
                icon,
                icon,
            )
        })
        .collect()
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerAction {
    None,
    Drag,
    Click,
}
pub struct LaunchpadCell {
    pub item: LaunchpadItem,
    pub metrics: LaunchpadMetrics,
    pub selected: bool,
    pub dragging: bool,
    pub menu_open: bool,
    pub merge_target: bool,
    pub backdrop: Color,
    pub count: i64,
    pressed: bool,
    drag_armed: bool,
    press: PointF,
    move_x: Spring,
    move_y: Spring,
    folder_tween: Tween,
    folder_created: bool,
}
impl LaunchpadCell {
    pub fn new(id: String) -> Self {
        Self {
            item: LaunchpadItem {
                id,
                ..Default::default()
            },
            metrics: Default::default(),
            selected: false,
            dragging: false,
            menu_open: false,
            merge_target: false,
            backdrop: Color::rgb(0),
            count: 0,
            pressed: false,
            drag_armed: false,
            press: Default::default(),
            move_x: Default::default(),
            move_y: Default::default(),
            folder_tween: Default::default(),
            folder_created: false,
        }
    }
    pub fn icon_name(&self) -> &str {
        if self.item.is_folder() {
            "folder"
        } else if self.item.icon_name.is_empty() {
            "application-x-desktop"
        } else {
            &self.item.icon_name
        }
    }
    pub fn preview_names(&self) -> Vec<&str> {
        self.item
            .children
            .iter()
            .take(9)
            .map(|a| {
                if a.icon_name.is_empty() {
                    "application-x-desktop"
                } else {
                    &a.icon_name
                }
            })
            .collect()
    }
    pub fn set_dragging(&mut self, on: bool) {
        if self.dragging != on {
            self.dragging = on;
            self.pressed = false;
        }
    }
    pub fn press_dimmed(&self) -> bool {
        (self.pressed || self.menu_open) && !self.dragging
    }
    pub fn selection_rect(&self, label_content_height: f64) -> RectF {
        if !self.selected || self.dragging {
            return Default::default();
        }
        let m = &self.metrics;
        let icon = icon_rect(m);
        let label = label_area(m);
        let y = (icon.y() - m.selection_padding as f64).max(0.);
        let h = (m.cell_height as f64 - y)
            .min(label.y() + label_content_height + js_round(m.icon_size as f64 * 0.14) - y);
        RectF::new(
            js_round((m.cell_width - m.selection_width) as f64 / 2.),
            y,
            m.selection_width as f64,
            h,
        )
    }
    pub fn new_mark(&self, line: Option<(f64, f64, f64)>) -> RectF {
        if !self.item.new_installed || self.dragging || self.item.name.is_empty() {
            return Default::default();
        }
        let Some((width, top, height)) = line else {
            return Default::default();
        };
        let m = &self.metrics;
        let label = label_area(m);
        let size = js_round(m.icon_size as f64 * 0.06).max(5.);
        let x = label.x() + (label.width() - width) / 2.
            - size
            - js_round(m.cell_spacing as f64 / 3.).max(2.)
            - 2.;
        RectF::new(x, label.y() + top + height / 2. - size / 2., size, size)
    }
    pub fn merge_plate(&self) -> Option<RectF> {
        if !self.merge_target || self.dragging {
            return None;
        }
        let icon = icon_rect(&self.metrics);
        let grow = js_round(icon.width() * 0.12);
        Some(icon.adjusted(-grow, -grow, grow, grow))
    }
    pub fn badge(&self, measured: RectF, scale: f64) -> Option<RectF> {
        if self.dragging {
            return None;
        }
        count_badge::place(
            self.count,
            icon_rect(&self.metrics),
            count_badge::LAUNCHPAD_RATIO,
            measured,
            scale,
        )
    }
    pub fn press(&mut self, point: PointF, left: bool) {
        self.pressed = true;
        self.drag_armed = left;
        self.press = point;
    }
    pub fn motion(&mut self, p: PointF) -> PointerAction {
        if !self.drag_armed || !self.pressed || self.dragging {
            return PointerAction::None;
        }
        if (p.x - self.press.x).powi(2) + (p.y - self.press.y).powi(2) < 100. {
            return PointerAction::None;
        }
        self.drag_armed = false;
        PointerAction::Drag
    }
    pub fn release(&mut self, p: PointF) -> PointerAction {
        let was = self.pressed;
        self.pressed = false;
        self.drag_armed = false;
        let size = self.metrics.icon_size as f64;
        if !was || self.dragging || p.x < 0. || p.y < 0. || p.x >= size || p.y >= size {
            PointerAction::None
        } else {
            PointerAction::Click
        }
    }
    pub fn move_to(&mut self, to: PointF, animate: bool) {
        if animate
            && self.move_x.running()
            && self.move_x.target() == to.x
            && self.move_y.target() == to.y
        {
            return;
        }
        self.move_x.start(self.move_x.value(), to.x, animate);
        self.move_y.start(self.move_y.value(), to.y, animate);
    }
    pub fn position(&self) -> PointF {
        PointF::new(self.move_x.value(), self.move_y.value())
    }
    pub fn tick_move(&mut self, ns: u64) -> PointF {
        PointF::new(self.move_x.tick(ns), self.move_y.tick(ns))
    }
    pub fn finish_move(&mut self) {
        self.move_x.finish();
        self.move_y.finish();
    }
    pub fn play_folder_animation(&mut self, created: bool, animate: bool) {
        if !self.item.is_folder() {
            return;
        }
        self.folder_created = created;
        self.folder_tween.start(
            if created { 0.6 } else { 0. },
            1.,
            if created { 360. } else { 300. },
            if created { out_back } else { linear },
            animate,
        );
    }
    pub fn tick_folder(&mut self, ms: f64) -> (f64, Option<(usize, f64)>) {
        let t = self.folder_tween.tick(ms);
        if self.folder_created {
            (t, None)
        } else {
            let scale = 1. + 0.12 * (std::f64::consts::PI * t).sin();
            (
                scale,
                self.item
                    .children
                    .len()
                    .checked_sub(1)
                    .filter(|&i| i < 9)
                    .map(|i| (i, t)),
            )
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_icon_badges_new_marks_selection_contrast_and_drag() {
        let mut c = LaunchpadCell::new("fixture".into());
        c.metrics = LaunchpadMetrics::compute(lawn_toolkit::base::geometry::Size::new(800, 500));
        c.item.name = "Fixture".into();
        c.item.new_installed = true;
        c.selected = true;
        c.count = 11;
        let icon = icon_rect(&c.metrics);
        let badge = c.badge(RectF::new(0., 0., 12., 9.), 1.5).unwrap();
        assert!(badge.x() < icon.right() && badge.right() > icon.right());
        assert!(badge.y() < icon.y());
        assert!(c.selection_rect(16.).width() > 0.);
        assert!(c.new_mark(Some((40., 0., 16.))).width() > 0.);
        assert_eq!(ink_on(Color::rgb(0xffffff), 1.).r, 0);
        assert_eq!(ink_on(Color::rgb(0), 1.).r, 255);
        c.press(PointF::new(0., 0.), true);
        assert!(c.press_dimmed());
        assert_eq!(c.motion(PointF::new(9., 0.)), PointerAction::None);
        assert_eq!(c.motion(PointF::new(10., 0.)), PointerAction::Drag);
        c.set_dragging(true);
        assert!(c.badge(Default::default(), 1.).is_none());
        assert_eq!(c.release(PointF::new(2., 2.)), PointerAction::None);
        assert_eq!(folder_preview_icons(46., 12).len(), 9);
        assert_eq!(
            folder_preview_icons(46., 1)[0],
            RectF::new(6., 6., 10., 10.)
        );
    }
}
