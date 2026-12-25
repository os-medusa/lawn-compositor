// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source DockWindow's minimized and application slots and restore steering.
use super::{
    dock_icon_layout::DockIconLayout,
    dock_layout_state::DockLayoutState,
    dock_magnification::DockMagnification,
    dock_presentation::DockPresentation,
    dock_settings::{Direction, DockSettings},
    dock_window_layout::{edge_gap, fit_to_window},
};
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    wm::{window::Window, window_manager::WindowManager},
};
use lawn_toolkit::base::geometry::{Rect, RectF};
use std::collections::BTreeMap;
fn rest_slot(settings: &DockSettings, state: &DockLayoutState, window: Rect, along: f64) -> Rect {
    let m = state.metrics;
    let size = m.icon_size;
    let gap = edge_gap(settings);
    match settings.direction() {
        Direction::Bottom => Rect::new(
            along as i32,
            window.height() - gap - m.thickness() + m.outer_padding,
            size,
            size,
        ),
        Direction::Left => Rect::new(gap + m.dot_area_size(), along as i32, size, size),
        _ => Rect::new(
            window.width() - gap - m.thickness() + m.outer_padding,
            along as i32,
            size,
            size,
        ),
    }
}
pub fn application_slot(
    settings: &DockSettings,
    state: &DockLayoutState,
    window: Rect,
    position: f64,
) -> Rect {
    let settled = ((state.surface_length - state.resting_length) / 2.).floor();
    rest_slot(
        settings,
        state,
        window,
        settled + f64::from(state.metrics.length_padding) + position,
    )
}
pub fn minimized_slot(
    settings: &DockSettings,
    state: &DockLayoutState,
    window: Rect,
    applications: &DockPresentation,
    index: i32,
    count: i32,
) -> Rect {
    let m = state.metrics;
    let pitch = f64::from(m.pitch());
    let settled = applications.target_length() + applications.target_trailing_extent();
    let before = settled + f64::from(index) * pitch;
    let start = ((state.surface_length
        - (settled + f64::from(count) * pitch + f64::from(m.icon_size + 2 * m.length_padding)))
        / 2.)
        .floor();
    rest_slot(
        settings,
        state,
        window,
        start + f64::from(m.length_padding) + before,
    )
}
fn rounded(r: RectF) -> Rect {
    Rect::new(
        r.x().round() as i32,
        r.y().round() as i32,
        r.width().round() as i32,
        r.height().round() as i32,
    )
}
pub fn magnified_slot(
    direction: Direction,
    field: DockMagnification,
    gap: f64,
    rest: Rect,
) -> Rect {
    if field.is_identity() || rest.is_empty() {
        return rest;
    }
    let bottom = direction == Direction::Bottom;
    let start = if bottom { rest.x() } else { rest.y() } as f64;
    let length = if bottom { rest.width() } else { rest.height() } as f64;
    let from = field.map(start - gap / 2.);
    let to = field.map(start + length + gap / 2.);
    let scale = ((to - from - gap) / length).max(1.);
    let width = f64::from(rest.width()) * scale;
    let height = f64::from(rest.height()) * scale;
    let centre = (from + to) / 2.;
    rounded(match direction {
        Direction::Bottom => RectF::new(
            centre - width / 2.,
            f64::from(rest.bottom()) - height,
            width,
            height,
        ),
        Direction::Left => RectF::new(f64::from(rest.x()), centre - height / 2., width, height),
        _ => RectF::new(
            f64::from(rest.right()) - width,
            centre - height / 2.,
            width,
            height,
        ),
    })
}
pub fn shown_icon_rect(direction: Direction, icon: DockIconLayout) -> Rect {
    rounded(
        icon.magnified_icon(direction)
            .translated(icon.slot.x(), icon.slot.y()),
    )
}
pub fn closing_slot(
    direction: Direction,
    field: DockMagnification,
    gap: f64,
    rest_icon: RectF,
    geometry: Rect,
    open: f64,
) -> Rect {
    let thumbnail = fit_to_window(
        magnified_slot(direction, field, gap, rounded(rest_icon)),
        geometry,
    );
    if direction == Direction::Bottom {
        let width = (f64::from(thumbnail.width()) * open).round() as i32;
        Rect::new(
            thumbnail.x() + (thumbnail.width() - width) / 2,
            thumbnail.y(),
            width,
            thumbnail.height(),
        )
    } else {
        let height = (f64::from(thumbnail.height()) * open).round() as i32;
        Rect::new(
            thumbnail.x(),
            thumbnail.y() + (thumbnail.height() - height) / 2,
            thumbnail.width(),
            height,
        )
    }
}
/// Source m_sentTargets: caller chooses the target from real DockModel and MinimizedWindows state.
#[derive(Default)]
pub struct SentMinimizeTargets {
    targets: BTreeMap<u64, Rect>,
}
impl SentMinimizeTargets {
    pub fn update(
        &mut self,
        manager: &WindowManager,
        tree: &mut SurfaceHierarchy,
        panel: &Window,
        id: u64,
        target: Rect,
        window_geometry: Rect,
        fit: bool,
    ) -> bool {
        let fitted = if fit {
            fit_to_window(target, window_geometry)
        } else {
            target
        };
        if fitted.is_empty() || self.targets.get(&id) == Some(&fitted) {
            return false;
        }
        self.targets.insert(id, fitted);
        if let Some(window) = manager.window_by_id(id) {
            window.set_minimized_geometry_panel(tree, Some(panel), fitted);
        }
        true
    }
    pub fn remove(&mut self, id: u64) {
        self.targets.remove(&id);
    }
    pub fn clear(&mut self) {
        self.targets.clear();
    }
    pub fn target(&self, id: u64) -> Option<Rect> {
        self.targets.get(&id).copied()
    }
}
