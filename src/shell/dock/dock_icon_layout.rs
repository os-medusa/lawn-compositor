// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source DockWindow::layoutItems slot geometry and DockIcon::magnifiedIconRect.
use super::{
    dock_layout_state::DockLayoutState,
    dock_magnification::{DockMagnification, DockMagnifier},
    dock_presentation::{DockPresentation, Entry},
    dock_settings::{Direction, DockSettings, LARGEST_MAGNIFIED_ICON_SIZE},
    dock_window_layout::{edge_gap, magnified_icon_size},
};
use lawn_toolkit::base::geometry::{Rect, RectF};

#[derive(Clone, Copy, Debug)]
pub struct DockIconLayout {
    pub rest_slot: RectF,
    pub rest_icon: RectF,
    pub slot: RectF,
    pub icon: RectF, // slot-local as in DockIcon
    pub dot: RectF,
    pub magnification: f64,
    pub raster_size: i32,
    pub presentation_scale: f64,
    pub opacity: f64,
}
impl DockIconLayout {
    pub fn magnified_icon(self, direction: Direction) -> RectF {
        magnified_icon_rect(self.icon, self.magnification, direction)
    }
}
pub fn magnified_icon_rect(rect: RectF, scale: f64, direction: Direction) -> RectF {
    if scale == 1. {
        return rect;
    }
    let w = rect.width() * scale;
    let h = rect.height() * scale;
    let cx = rect.x() + rect.width() / 2.;
    let cy = rect.y() + rect.height() / 2.;
    match direction {
        Direction::Left => RectF::new(rect.x(), cy - h / 2., w, h),
        Direction::Right => RectF::new(rect.right() - w, cy - h / 2., w, h),
        _ => RectF::new(cx - w / 2., rect.bottom() - h, w, h),
    }
}

pub struct DockSlotLayout<'a> {
    state: &'a DockLayoutState,
    settings: &'a DockSettings,
    pub panel: Rect,
    pub drawn_panel: Rect,
    pub field: DockMagnification,
    origin: f64,
    panel_along: f64,
    thickness: f64,
    across: f64,
    gap: f64,
    pixel_ratio: f64,
}
impl<'a> DockSlotLayout<'a> {
    pub fn new(
        state: &'a DockLayoutState,
        settings: &'a DockSettings,
        window: Rect,
        magnifier: &DockMagnifier,
        pixel_ratio: f64,
    ) -> Self {
        let drawn = state.drawn;
        let bottom = settings.direction() == Direction::Bottom;
        let left = settings.direction() == Direction::Left;
        let panel = state.resting_panel(settings, window);
        let panel_along = f64::from(if bottom { panel.x() } else { panel.y() });
        let thickness = drawn.thickness.round();
        let gap = f64::from(edge_gap(settings));
        let far_padding = drawn.outer_padding + thickness - drawn.thickness;
        let across = if left {
            gap + drawn.edge_padding + drawn.dot_size + drawn.dot_gap
        } else {
            far_padding
        };
        let origin = drawn.length_padding + state.start - panel_along;
        let slots_start = state.start + drawn.length_padding - drawn.icon_gap / 2.;
        let slots_end = state.start + state.length - drawn.length_padding + drawn.icon_gap / 2.;
        let field = if magnifier.amount() <= 0. || drawn.icon_size <= 0. || slots_end <= slots_start
        {
            DockMagnification::default()
        } else {
            let peak = drawn
                .icon_size
                .max(f64::from(settings.magnified_icon_size()))
                / drawn.icon_size;
            let icon = f64::from(state.metrics.icon_size);
            let slot_peak = (peak * icon + drawn.icon_gap) / (icon + drawn.icon_gap);
            DockMagnification::new(
                magnifier.focus().clamp(slots_start, slots_end),
                magnifier.amount(),
                slot_peak,
                icon + drawn.icon_gap,
            )
        };
        let drawn_panel = if field.is_identity() {
            panel
        } else {
            let panel_end = panel_along
                + f64::from(if bottom {
                    panel.width()
                } else {
                    panel.height()
                });
            let start = (field.map(slots_start) - (slots_start - panel_along)).round() as i32;
            let end = (field.map(slots_end) + (panel_end - slots_end)).round() as i32;
            if bottom {
                Rect::new(start, panel.y(), end - start, panel.height())
            } else {
                Rect::new(panel.x(), start, panel.width(), end - start)
            }
        };
        Self {
            state,
            settings,
            panel,
            drawn_panel,
            field,
            origin,
            panel_along,
            thickness,
            across,
            gap,
            pixel_ratio,
        }
    }
    fn drawn_along(&self, position: f64) -> f64 {
        self.field.map(self.panel_along + position) - self.panel_along
    }
    fn item_growth(&self) -> f64 {
        (self.state.drawn.icon_size - f64::from(self.state.metrics.icon_size)) / 2.
    }
    fn along(&self, position: f64, rest: f64) -> f64 {
        self.state.along(position, rest, self.pixel_ratio)
    }
    pub fn place_icon(&self, position: f64, scale: f64, opacity: f64) -> DockIconLayout {
        let bottom = self.settings.direction() == Direction::Bottom;
        let left = self.settings.direction() == Direction::Left;
        let drawn = self.state.drawn;
        let metrics = self.state.metrics;
        let size = f64::from(metrics.icon_size);
        let start = self.origin + position;
        let rest = if bottom {
            RectF::new(
                start - drawn.icon_gap / 2.,
                0.,
                size + drawn.icon_gap,
                self.thickness + self.gap,
            )
        } else {
            RectF::new(
                if left { -self.gap } else { 0. },
                start - drawn.icon_gap / 2.,
                self.thickness + self.gap,
                size + drawn.icon_gap,
            )
        };
        let rest_icon = if bottom {
            RectF::new(drawn.icon_gap / 2., self.across, size, size)
        } else {
            RectF::new(self.across, drawn.icon_gap / 2., size, size)
        };
        let rest_slot = rest.translated(f64::from(self.panel.x()), f64::from(self.panel.y()));
        let rest_icon_abs = rest_icon.translated(rest_slot.x(), rest_slot.y());
        let mut slot = rest;
        let mut icon = rest_icon;
        let mut magnification = 1.;
        if !self.field.is_identity() {
            let rest_start = if bottom { rest.x() } else { rest.y() };
            let rest_length = if bottom { rest.width() } else { rest.height() };
            let start = self.drawn_along(rest_start);
            let length = self.drawn_along(rest_start + rest_length) - start;
            magnification = (length - drawn.icon_gap) / size;
            if (magnification - 1.).abs() < 1e-9 {
                magnification = 1.;
            }
            if bottom {
                slot = RectF::new(start, slot.y(), length, slot.height());
                icon.set_x((length - size) / 2.);
            } else {
                slot = RectF::new(slot.x(), start, slot.width(), length);
                icon.set_y((length - size) / 2.);
            }
        }
        let reach = if self.settings.magnification() {
            f64::from((LARGEST_MAGNIFIED_ICON_SIZE - metrics.icon_size).max(0))
        } else {
            0.
        };
        if bottom {
            slot = RectF::new(
                slot.x(),
                slot.y() - reach,
                slot.width(),
                slot.height() + reach,
            );
            icon.set_y(icon.y() + reach);
        } else {
            slot = RectF::new(
                slot.x() - if left { 0. } else { reach },
                slot.y(),
                slot.width() + reach,
                slot.height(),
            );
            if !left {
                icon.set_x(icon.x() + reach);
            }
        }
        let dot = f64::from(metrics.dot_size);
        let dot_gap = f64::from(metrics.dot_gap);
        let dot = if bottom {
            RectF::new(
                icon.x() + (size - dot) / 2.,
                icon.y() + size + dot_gap,
                dot,
                dot,
            )
        } else if left {
            RectF::new(
                icon.x() - (dot_gap + dot),
                icon.y() + (size - dot) / 2.,
                dot,
                dot,
            )
        } else {
            RectF::new(
                icon.x() + size + dot_gap,
                icon.y() + (size - dot) / 2.,
                dot,
                dot,
            )
        };
        DockIconLayout {
            rest_slot,
            rest_icon: rest_icon_abs,
            slot: slot.translated(f64::from(self.panel.x()), f64::from(self.panel.y())),
            icon,
            dot,
            magnification,
            raster_size: if self.field.is_identity() {
                0
            } else {
                magnified_icon_size(self.settings, metrics)
            },
            presentation_scale: scale * drawn.icon_size / size,
            opacity,
        }
    }
    pub fn application(&self, p: &DockPresentation, entry: &Entry) -> DockIconLayout {
        self.place_icon(
            self.along(p.position(entry), p.target_position(entry)) + self.item_growth(),
            p.icon_scale(entry),
            p.appearance(entry),
        )
    }
    pub fn minimized(
        &self,
        applications: &DockPresentation,
        minimized: &DockPresentation,
        entry: &Entry,
        landed: bool,
        flown_in: bool,
    ) -> DockIconLayout {
        let settled = applications.target_length() + applications.target_trailing_extent();
        self.place_icon(
            self.along(
                self.state.minimized_start + minimized.position(entry),
                settled + minimized.target_position(entry),
            ) + self.item_growth(),
            if flown_in {
                1.
            } else {
                minimized.icon_scale(entry)
            },
            if !landed {
                0.
            } else if flown_in {
                1.
            } else {
                minimized.appearance(entry)
            },
        )
    }
    pub fn trash(
        &self,
        applications: &DockPresentation,
        minimized: &DockPresentation,
    ) -> DockIconLayout {
        let settled = applications.target_length() + applications.target_trailing_extent();
        self.place_icon(
            self.along(
                self.state.minimized_start + minimized.length(),
                settled + minimized.target_length(),
            ) + self.item_growth(),
            1.,
            1.,
        )
    }
    fn line_rect(&self, position: f64) -> RectF {
        let length = (self.thickness * 48. / 86.).round();
        let across = ((self.thickness - length) / 2.).round();
        let start = if self.field.is_identity() {
            self.origin + position
        } else {
            self.drawn_along(self.origin + position)
        };
        if self.settings.direction() == Direction::Bottom {
            RectF::new(start, across, 1., length)
        } else {
            RectF::new(across, start, length, 1.)
        }
    }
    pub fn dividers(&self, p: &DockPresentation) -> (RectF, RectF, f64) {
        let drawn = self.state.drawn;
        let middle = (drawn.separator_extent - drawn.icon_gap) / 2. - 0.5;
        let primary = self.line_rect(self.along(
            p.section_position() + middle,
            p.target_section_position() + middle,
        ));
        let extent = p.trailing_extent();
        let opacity = 0.8 * ((extent - 2.) / (drawn.separator_extent - 2.)).clamp(0., 1.);
        let trailing = if opacity > 0. {
            self.line_rect(self.along(
                p.length() + middle * extent / drawn.separator_extent,
                p.target_length()
                    + middle * p.target_trailing_extent()
                        / f64::from(self.state.metrics.section_extent()),
            ))
        } else {
            RectF::default()
        };
        (primary, trailing, opacity)
    }
}
