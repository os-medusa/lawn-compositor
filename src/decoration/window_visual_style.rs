// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

use crate::render::renderer::Color;
use lawn_toolkit::base::geometry::Size;

/// All original tunables for the window's exterior hairline and shell look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowVisualStyle {
    pub radius: i32,
    pub outline_width_px: f64,
    pub active_outline: Color,
    pub inactive_outline: Color,
    pub highlight: Color,
    pub shell_outline: Color,
    pub dock_outline: Color,
    pub dock_highlight: Color,
    pub dim_opacity: f32,
    pub snap_preview_fill: Color,
    pub snap_preview_outline: Color,
    pub snap_preview_highlight: Color,
}
const RADIUS: i32 = 14;
const fn black(a: f32) -> Color {
    Color {
        r: 0.,
        g: 0.,
        b: 0.,
        a,
    }
}
const fn white(a: f32) -> Color {
    Color {
        r: 1.,
        g: 1.,
        b: 1.,
        a,
    }
}
const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: r as f32 / 255.,
        g: g as f32 / 255.,
        b: b as f32 / 255.,
        a: 1.,
    }
}
const ACCENT_COLORS: [Color; 7] = [
    rgb(26, 118, 255),
    rgb(255, 92, 109),
    rgb(53, 191, 86),
    rgb(130, 102, 255),
    rgb(202, 100, 172),
    rgb(254, 160, 66),
    rgb(79, 89, 107),
];
impl Default for WindowVisualStyle {
    fn default() -> Self {
        Self::new(false, 0)
    }
}
impl WindowVisualStyle {
    pub fn new(dark: bool, accent_index: i32) -> Self {
        let outline = if dark { black(0.7) } else { black(0.05) };
        let highlight = if dark { white(0.2) } else { white(0.15) };
        let accent = usize::try_from(accent_index)
            .ok()
            .and_then(|i| ACCENT_COLORS.get(i))
            .copied()
            .unwrap_or(ACCENT_COLORS[0]);
        Self {
            radius: RADIUS,
            outline_width_px: 1.,
            active_outline: outline,
            inactive_outline: outline,
            highlight,
            shell_outline: if dark { black(0.7) } else { black(0.14) },
            dock_outline: if dark { black(0.3) } else { black(0.1) },
            dock_highlight: white(0.2),
            dim_opacity: if dark { 0.25 } else { 0.15 },
            snap_preview_fill: Color {
                a: 0x40 as f32 / 255.,
                ..accent
            },
            snap_preview_outline: black(0x14 as f32 / 255.),
            snap_preview_highlight: white(if dark {
                0x0f as f32 / 255.
            } else {
                0x28 as f32 / 255.
            }),
        }
    }
    pub fn radius_for(size: Size) -> i32 {
        0.max(RADIUS.min(size.width / 2).min(size.height / 2))
    }
}
