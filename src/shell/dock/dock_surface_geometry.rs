// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source DockWindow::inputBand, updateGlass, updateStrut.
use super::{
    dock_material::{corner_radius, dock_glass},
    dock_metrics::DockMetrics,
    dock_settings::{Direction, DockSettings, Style, Visibility},
    dock_window_layout::{edge_gap, magnified_reach, rounded_region},
};
use crate::{compositor::surface::Surface, render::glass::GlassParams, wm::types::ScreenEdge};
use lawn_toolkit::{
    base::{geometry::Rect, region::Region},
    ui::theme::Theme,
};

fn radius(settings: &DockSettings, rest: Rect, metrics: DockMetrics) -> f64 {
    let thickness = if settings.direction() == Direction::Bottom {
        rest.height()
    } else {
        rest.width()
    };
    corner_radius(settings.style(), f64::from(thickness), metrics.thickness())
}
pub fn primary_geometry(rest: Rect, window: Rect) -> Rect {
    rest.translated(window.x(), window.y())
}
pub fn input_band(
    settings: &DockSettings,
    rest: Rect,
    window: Rect,
    metrics: DockMetrics,
    tracking: bool,
) -> Region {
    let mut rect = rest;
    let reach = if tracking {
        magnified_reach(settings, metrics)
    } else {
        0
    };
    let direction = settings.direction();
    let gap = match direction {
        Direction::Bottom => Rect::from_edges(
            rect.x(),
            rect.y() + rect.height() / 2,
            rect.right(),
            window.height(),
        ),
        Direction::Left => {
            Rect::from_edges(0, rect.y(), rect.x() + rect.width() / 2, rect.bottom())
        }
        _ => Rect::from_edges(
            rect.x() + rect.width() / 2,
            rect.y(),
            window.width(),
            rect.bottom(),
        ),
    };
    match direction {
        Direction::Bottom => rect.set_top(rect.y() - reach),
        Direction::Left => rect.set_right(rect.right() + reach),
        _ => rect.set_left(rect.x() - reach),
    }
    rounded_region(rect, radius(settings, rest, metrics)).united(&Region::from(gap))
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DockGlassGeometry {
    pub rect: Rect,
    pub radius: i32,
    pub glass: GlassParams,
}
pub fn glass_geometry(
    settings: &DockSettings,
    theme: &Theme,
    rest: Rect,
    drawn: Rect,
    metrics: DockMetrics,
) -> Option<DockGlassGeometry> {
    if drawn.is_empty() {
        return None;
    }
    let r = radius(settings, rest, metrics).min(f64::from(drawn.width().min(drawn.height())) / 2.);
    let glass = dock_glass(theme, settings.glass_tint());
    let mut rect = drawn;
    if settings.style() == Style::Docked {
        let extend = r.max(f64::from(glass.bevel)).ceil() as i32;
        match settings.direction() {
            Direction::Left => rect.set_left(rect.x() - extend),
            Direction::Right => rect.set_right(rect.right() + extend),
            Direction::Bottom => rect.set_bottom(rect.bottom() + extend),
            Direction::Unknown(_) => {}
        }
    }
    Some(DockGlassGeometry {
        rect,
        radius: r.round() as i32,
        glass,
    })
}
impl DockGlassGeometry {
    /// Queue on the existing compositor surface. Shell host owns commit timing.
    pub fn apply(self, surface: &mut Surface) {
        surface.set_background_blur(self.rect, self.radius);
        surface.set_glass(self.glass);
        surface.set_background_blur_shape(Default::default());
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DockStrut {
    pub edge: ScreenEdge,
    pub thickness: i32,
    pub yields_to_maximized: bool,
}
pub fn strut(settings: &DockSettings, metrics: DockMetrics, has_output: bool) -> Option<DockStrut> {
    if !has_output {
        return None;
    }
    let edge = match settings.direction() {
        Direction::Left => ScreenEdge::Left,
        Direction::Right => ScreenEdge::Right,
        _ => ScreenEdge::Bottom,
    };
    let thickness = metrics.thickness() + edge_gap(settings) + 1;
    let (thickness, yields) = match settings.visibility() {
        Visibility::AlwaysShow => (thickness, false),
        Visibility::IntellHide => (thickness, true),
        Visibility::AlwaysHide => (0, false),
        Visibility::Unknown(_) => return None,
    };
    Some(DockStrut {
        edge,
        thickness,
        yields_to_maximized: yields,
    })
}
impl DockStrut {
    pub fn apply(
        self,
        manager: &crate::wm::window_manager::WindowManager,
        tree: &mut crate::compositor::sub_surface::SurfaceHierarchy,
        token: u64,
        output_name: &str,
    ) {
        manager.set_exclusive_zone(
            tree,
            token,
            self.edge,
            self.thickness,
            output_name,
            self.yields_to_maximized,
        );
    }
}
