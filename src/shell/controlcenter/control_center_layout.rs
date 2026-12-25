// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    control_center_view::{Tile, ViewState},
    panel_style::*,
};
use crate::core::look::DetailsStyle;
use lawn_toolkit::base::geometry::{RectF, SizeF};
pub const WIDTH: f64 = 330.;
pub const GAP: f64 = 10.;
pub const INNER_WIDTH: f64 = WIDTH - 2. * GAP;
pub const COLUMN: f64 = (INNER_WIDTH - GAP) / 2.;
pub const ROW_STEP: f64 = CARD_HEIGHT + GAP;
pub const SEPARATE_WIDTH: f64 = 4. * MODULE_CELL + 3. * MODULE_GAP;
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Measurements {
    pub privacy_width: f64,
    pub privacy_height: f64,
    pub brightness_height: f64,
    pub sound_height: f64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Module {
    Privacy,
    Card(Tile),
    Media,
    Brightness,
    Sound,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub module: Module,
    pub bounds: RectF,
    pub clipped: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct CenterLayout {
    pub size: SizeF,
    pub placements: Vec<Placement>,
}
fn whole_window_height(height: f64, scale: f64, separate: bool) -> f64 {
    let mut size = height.ceil();
    if separate && scale.is_finite() && scale > 0. {
        for _ in 0..120 {
            if (size * scale - (size * scale).round()).abs() <= 0.001 {
                break;
            }
            size += 1.;
        }
    }
    size
}
/// Exact original grouped/separate layout arithmetic with measured text and
/// slider heights supplied by the existing UI host.
pub fn layout(
    state: &ViewState,
    separate: bool,
    m: Measurements,
    connection_extent: f64,
    scale: f64,
) -> CenterLayout {
    let mut placements = vec![];
    let mut add = |module, x, y, w, h, clipped| {
        placements.push(Placement {
            module,
            bounds: RectF::new(x, y, w, h),
            clipped,
        })
    };
    let circles = [
        Tile::DarkMode,
        Tile::DoNotDisturb,
        Tile::Camera,
        Tile::Microphone,
    ];
    let sliders = [
        (
            Module::Brightness,
            state.brightness_visible,
            m.brightness_height,
        ),
        (Module::Sound, state.sound_visible, m.sound_height),
    ];
    let (width, height) = if separate {
        let half = 2. * MODULE_CELL + MODULE_GAP;
        let mut y = 0.;
        if state.users_visible {
            let width = m.privacy_width.min(SEPARATE_WIDTH);
            add(
                Module::Privacy,
                (SEPARATE_WIDTH - width) / 2.,
                y,
                width,
                m.privacy_height,
                false,
            );
            y += m.privacy_height + MODULE_GAP;
        }
        let mut pill_y = y;
        for card in &state.cards {
            if card.visible && matches!(card.tile, Tile::Wireless | Tile::Bluetooth) {
                add(
                    Module::Card(card.tile),
                    0.,
                    pill_y,
                    half,
                    MODULE_CELL,
                    false,
                );
                pill_y += MODULE_CELL + MODULE_GAP;
            }
        }
        add(Module::Media, half + MODULE_GAP, y, half, half, false);
        y += half + MODULE_GAP;
        for (module, visible, h) in sliders {
            if visible {
                add(module, 0., y, SEPARATE_WIDTH, h, false);
                y += h + MODULE_GAP;
            }
        }
        for (i, tile) in circles.into_iter().enumerate() {
            add(
                Module::Card(tile),
                i as f64 * (MODULE_CELL + MODULE_GAP),
                y,
                MODULE_CELL,
                MODULE_CELL,
                false,
            );
        }
        (SEPARATE_WIDTH, y + MODULE_CELL)
    } else {
        let connections = state
            .cards
            .iter()
            .filter(|c| {
                c.visible && matches!(c.tile, Tile::Wireless | Tile::Ethernet | Tile::Bluetooth)
            })
            .map(|c| c.tile)
            .collect::<Vec<_>>();
        let mut y = GAP;
        if state.users_visible {
            add(
                Module::Privacy,
                GAP,
                y,
                INNER_WIDTH,
                m.privacy_height,
                false,
            );
            y += m.privacy_height + GAP;
        }
        let area = CARD_HEIGHT + connection_extent;
        let clip = connection_extent < ROW_STEP;
        if connections.len() == 2 {
            let row = (area - GAP) / 2.;
            add(Module::Card(connections[0]), GAP, y, COLUMN, row, clip);
            add(
                Module::Card(connections[1]),
                GAP,
                y + row + GAP,
                COLUMN,
                row,
                clip,
            );
            add(Module::Media, COLUMN + 2. * GAP, y, COLUMN, area, false);
        } else {
            if let Some(tile) = connections.first() {
                add(
                    Module::Card(*tile),
                    GAP,
                    y,
                    INNER_WIDTH,
                    (connection_extent - GAP).max(0.),
                    clip,
                );
            }
            add(
                Module::Media,
                GAP,
                y + connection_extent,
                INNER_WIDTH,
                CARD_HEIGHT,
                false,
            );
        }
        y += area + GAP;
        for (i, tile) in circles.into_iter().enumerate() {
            add(
                Module::Card(tile),
                GAP + (i % 2) as f64 * (COLUMN + GAP),
                y + (i / 2) as f64 * ROW_STEP,
                COLUMN,
                CARD_HEIGHT,
                false,
            );
        }
        y += 2. * ROW_STEP;
        for (module, visible, h) in sliders {
            if visible {
                add(module, GAP, y, INNER_WIDTH, h, false);
                y += h + GAP;
            }
        }
        (WIDTH, y)
    };
    CenterLayout {
        size: SizeF::new(width, whole_window_height(height, scale, separate)),
        placements,
    }
}
fn lerp(from: f64, to: f64, t: f64) -> f64 {
    from + (to - from) * t
}
fn ramp(from: f64, to: f64, t: f64) -> f64 {
    ((t - from) / (to - from)).clamp(0., 1.)
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PagePresentation {
    pub window_height: f64,
    pub main_opacity: f64,
    pub detail_opacity: f64,
    pub main_offset: f64,
    pub detail_offset: f64,
    pub sheet: Option<RectF>,
    pub sheet_radius: f64,
    pub morph_rect: RectF,
    pub holds_room: bool,
    pub detail_height: f64,
}
/// Original ControlCenterPager geometry. External owner retains both page
/// surfaces while the shared host animates progress and submits frames.
pub fn page_presentation(
    style: DetailsStyle,
    width: f64,
    main_height: f64,
    detail_bottom: Option<f64>,
    source: Option<RectF>,
    source_radius: f64,
    page_radius: f64,
    progress: f64,
    scale: f64,
) -> PagePresentation {
    let t = progress.clamp(0., 1.);
    let detail_height = detail_bottom.map_or(0., |h| h.round().max(1.));
    let growing = style == DetailsStyle::FromModule;
    let holds_room = growing && detail_bottom.is_some() && t > 0. && t < 1.;
    let window_height = if detail_bottom.is_none() || t <= 0. {
        main_height
    } else if t >= 1. {
        detail_height
    } else if holds_room {
        main_height.max(detail_height)
    } else {
        lerp(main_height, detail_height, t).round()
    };
    let source = source.unwrap_or(RectF::new(0., 0., width, detail_height));
    let sheet_rect = RectF::new(
        lerp(source.x(), 0., t),
        lerp(source.y(), 0., t),
        lerp(source.width(), width, t),
        lerp(source.height(), detail_height, t),
    );
    let sheet_radius =
        lerp(source_radius, page_radius, t).min(sheet_rect.width().min(sheet_rect.height()) / 2.);
    let snapped = |x| snap_to_device(x, scale);
    PagePresentation {
        window_height,
        holds_room,
        detail_height: detail_bottom.map_or(0., |v| v.ceil().max(1.)),
        main_opacity: if detail_bottom.is_none() {
            1.
        } else if growing {
            1. - ramp(0., 0.35, t)
        } else {
            1. - t
        },
        detail_opacity: if growing { ramp(0.25, 0.85, t) } else { t },
        main_offset: if growing { 0. } else { snapped(-90. * t) },
        detail_offset: if growing { 0. } else { snapped(90. * (1. - t)) },
        sheet: if growing && detail_bottom.is_some() {
            Some(RectF::new(
                snapped(sheet_rect.x()),
                snapped(sheet_rect.y()),
                snapped(sheet_rect.width()),
                snapped(sheet_rect.height()),
            ))
        } else {
            None
        },
        sheet_radius,
        morph_rect: RectF::new(0., 0., width, lerp(main_height, detail_height, t)),
    }
}
