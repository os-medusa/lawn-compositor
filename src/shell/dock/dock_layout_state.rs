// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Original DockWindow::updateMetrics, updateLayoutStart and layoutItems' resting panel.
use super::{
    dock_metrics::{DockMetrics, DrawnDockMetrics},
    dock_presentation::DockPresentation,
    dock_settings::{Direction, DockSettings},
    dock_window_layout::{DockOutput, edge_gap, fitted_metrics, place},
};
use lawn_toolkit::base::geometry::Rect;

#[derive(Clone, Copy, Debug)]
pub struct DockLayoutState {
    pub metrics: DockMetrics,
    pub from_metrics: DrawnDockMetrics,
    pub drawn: DrawnDockMetrics,
    pub surface_length: f64,
    pub start: f64,
    pub length: f64,
    pub minimized_start: f64,
    pub resting_length: f64,
    resting_surface: f64,
    from_length: f64,
    bias: f64,
    from_bias: f64,
    to_bias: f64,
    from_ends: f64,
}
impl Default for DockLayoutState {
    fn default() -> Self {
        Self {
            metrics: DockMetrics::default(),
            from_metrics: DrawnDockMetrics::default(),
            drawn: DrawnDockMetrics::default(),
            surface_length: 0.,
            start: 0.,
            length: 0.,
            minimized_start: 0.,
            resting_length: -1.,
            resting_surface: -1.,
            from_length: 0.,
            bias: 0.,
            from_bias: 0.,
            to_bias: 0.,
            from_ends: -1.,
        }
    }
}
impl DockLayoutState {
    #[allow(clippy::too_many_arguments)]
    pub fn update_metrics(
        &mut self,
        settings: &DockSettings,
        output: Option<DockOutput>,
        applications: &DockPresentation,
        minimized: &DockPresentation,
        application_count: i32,
        pinned_count: i32,
        minimized_count: i32,
        drop_gap: bool,
        animate: bool,
    ) {
        let metrics = fitted_metrics(
            settings,
            output,
            application_count,
            pinned_count,
            minimized_count,
            drop_gap,
        );
        let animate = animate && applications.animations_enabled();
        if metrics != self.metrics {
            self.from_ends = f64::from(self.metrics.icon_size + 2 * self.metrics.length_padding);
            self.from_metrics = if animate {
                self.drawn
            } else {
                DrawnDockMetrics::of(metrics)
            };
            self.metrics = metrics;
            applications.set_pitch(f64::from(metrics.pitch()), animate);
            minimized.set_pitch(f64::from(metrics.pitch()), animate);
            applications.set_item_size(f64::from(metrics.icon_size));
            minimized.set_item_size(f64::from(metrics.icon_size));
            if !animate {
                self.from_ends = -1.;
            }
        }
        applications.set_section(pinned_count, f64::from(metrics.section_extent()), animate);
    }
    pub fn update_layout_start(
        &mut self,
        applications: &DockPresentation,
        minimized: &DockPresentation,
    ) {
        let target = f64::from(self.metrics.icon_size + 2 * self.metrics.length_padding);
        let resize = applications.resize_progress();
        let ends = if self.from_ends < 0. {
            target
        } else {
            self.from_ends + (target - self.from_ends) * resize
        };
        self.minimized_start = applications.length() + applications.trailing_extent();
        self.length = self.minimized_start + minimized.length() + ends;
        let resting = applications.target_length()
            + applications.target_trailing_extent()
            + minimized.target_length()
            + target;
        let resting_start = |surface: f64, length: f64| ((surface - length) / 2.).floor();
        if resting != self.resting_length || self.surface_length != self.resting_surface {
            self.from_length = self.length;
            let bias =
                resting_start(self.surface_length, resting) - (self.surface_length - resting) / 2.;
            self.from_bias = if self.resting_length < 0. {
                bias
            } else {
                self.bias
            };
            self.to_bias = bias;
            self.resting_length = resting;
            self.resting_surface = self.surface_length;
        }
        let distance = self.resting_length - self.from_length;
        let progress = if resize < 1. {
            resize
        } else if distance.abs() < 1e-9 {
            1.
        } else {
            ((self.length - self.from_length) / distance).clamp(0., 1.)
        };
        self.bias = self.from_bias + (self.to_bias - self.from_bias) * progress;
        self.start = (self.surface_length - self.length) / 2. + self.bias;
        if resize >= 1. {
            self.from_ends = -1.;
        }
        self.drawn = DrawnDockMetrics::blend(
            self.from_metrics,
            DrawnDockMetrics::of(self.metrics),
            resize,
        );
    }
    pub fn resting_panel(&self, settings: &DockSettings, window: Rect) -> Rect {
        let direction = settings.direction();
        let bottom = direction == Direction::Bottom;
        let left = direction == Direction::Left;
        let drawn_thickness = self.drawn.thickness.round() as i32;
        let start = (self.start + 0.5).floor() as i32;
        let end = (self.start + self.length + 0.5).floor() as i32;
        let gap = edge_gap(settings);
        let far_side = if bottom {
            window.height()
        } else {
            window.width()
        } - gap;
        if bottom {
            Rect::new(
                start,
                far_side - drawn_thickness,
                end - start,
                drawn_thickness,
            )
        } else {
            Rect::new(
                if left {
                    gap
                } else {
                    far_side - drawn_thickness
                },
                start,
                drawn_thickness,
                end - start,
            )
        }
    }
    pub fn along(&self, position: f64, rest: f64, pixel_ratio: f64) -> f64 {
        let layout_origin = self.start + self.drawn.length_padding;
        let settled = ((self.surface_length - self.resting_length) / 2.).floor()
            + f64::from(self.metrics.length_padding);
        place(layout_origin + position, settled + rest, pixel_ratio) - layout_origin
    }
}
