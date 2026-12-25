// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source count text, placement and label-centering geometry. Native view owns
// actual glyph measurements/paint; don't approximate them here.
use lawn_toolkit::{
    base::geometry::{RectF, SizeF},
    ui::geometry::Color,
};
pub const COLOR: Color = Color::rgb(0xff3b30);
pub const DOCK_RATIO: f64 = 0.34;
pub const LAUNCHPAD_RATIO: f64 = 0.24;
pub fn text_for(count: i64) -> String {
    if count <= 0 {
        String::new()
    } else if count > 99 {
        "99+".into()
    } else {
        count.to_string()
    }
}
pub fn height_for(icon_size: f64, ratio: f64) -> f64 {
    (icon_size * ratio).round().max(14.)
}
pub fn font_size_for(icon_size: f64, ratio: f64) -> f64 {
    (height_for(icon_size, ratio) * 0.6).round()
}
/// Exact source placement using measured label ink in the native host.
pub fn place(count: i64, icon: RectF, ratio: f64, ink: RectF, scale: f64) -> Option<RectF> {
    if count <= 0 || icon.width() <= 0. {
        return None;
    }
    let height = height_for(icon.width(), ratio);
    let width = height.max(((ink.width() + height - ink.height()) * scale).round() / scale);
    let outset = (height * 0.2).round();
    Some(RectF::new(
        icon.right() + outset - width,
        icon.y() - outset,
        width,
        height,
    ))
}
pub fn label_layout(
    badge_size: SizeF,
    label_size: SizeF,
    ink: RectF,
    baseline_offset: f64,
) -> RectF {
    let x = (badge_size.width - ink.width()) / 2. - ink.x();
    let baseline = (badge_size.height - ink.height()) / 2. - ink.y();
    RectF::new(
        x,
        baseline - baseline_offset,
        label_size.width,
        label_size.height,
    )
}
