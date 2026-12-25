// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use lawn_toolkit::ui::{
    color_id::ColorId, color_mixer::ColorMixer, color_provider::ColorProvider, geometry::Color,
    theme::Theme,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum CompositorColor {
    SwitcherName = ColorId::ApplicationFirst as u16,
    DockDivider,
    LevelTrackBackground,
    LevelTrackOutline,
    LevelTrackFill,
    LevelTrackKnob,
    LevelTrackKnobShadow,
    LevelTrackSunkenBackground,
    LevelTrackSunkenOutline,
    LevelTrackSunkenKnobOutline,
    LevelTrackSunkenKnobShadow,
    ClipboardSurface,
    ClipboardHairline,
    NotificationSecondaryText,
    NotificationBannerSurface,
    NotificationCentreCard,
    NotificationCentreEmptyText,
}
impl From<CompositorColor> for u16 {
    fn from(v: CompositorColor) -> Self {
        v as u16
    }
}
impl CompositorColor {
    pub const ALL: [Self; 17] = [
        Self::SwitcherName,
        Self::DockDivider,
        Self::LevelTrackBackground,
        Self::LevelTrackOutline,
        Self::LevelTrackFill,
        Self::LevelTrackKnob,
        Self::LevelTrackKnobShadow,
        Self::LevelTrackSunkenBackground,
        Self::LevelTrackSunkenOutline,
        Self::LevelTrackSunkenKnobOutline,
        Self::LevelTrackSunkenKnobShadow,
        Self::ClipboardSurface,
        Self::ClipboardHairline,
        Self::NotificationSecondaryText,
        Self::NotificationBannerSurface,
        Self::NotificationCentreCard,
        Self::NotificationCentreEmptyText,
    ];
}
const WHITE: Color = Color::rgb(0xffffff);
const BLACK: Color = Color::rgb(0);
/// Original extra mixer. All values remain native Toolkit ColorRecipes.
pub fn add_compositor_colors(m: &mut ColorMixer, theme: &Theme) {
    use CompositorColor::*;
    let dark = theme.dark_mode;
    let v = if dark { WHITE } else { BLACK };
    let entries = [
        (SwitcherName, v.with_alpha(if dark { 0.92 } else { 0.85 })),
        (DockDivider, v),
        (
            LevelTrackBackground,
            BLACK.with_alpha(if dark { 0.2 } else { 0.04 }),
        ),
        (
            LevelTrackOutline,
            BLACK.with_alpha(if dark { 0.3 } else { 0.08 }),
        ),
        (
            LevelTrackFill,
            if dark { Color::rgb(0x6c6c72) } else { WHITE },
        ),
        (
            LevelTrackKnob,
            if dark { Color::rgb(0x7c7c82) } else { WHITE },
        ),
        (
            LevelTrackKnobShadow,
            BLACK.with_alpha(if dark { 0.35 } else { 0.18 }),
        ),
        (
            LevelTrackSunkenBackground,
            BLACK.with_alpha(if dark { 0.3 } else { 0.08 }),
        ),
        (
            LevelTrackSunkenOutline,
            BLACK.with_alpha(if dark { 0.4 } else { 0.1 }),
        ),
        (
            LevelTrackSunkenKnobOutline,
            BLACK.with_alpha(if dark { 0.3 } else { 0.08 }),
        ),
        (
            LevelTrackSunkenKnobShadow,
            BLACK.with_alpha(if dark { 0.3 } else { 0.12 }),
        ),
        (
            ClipboardSurface,
            Color::rgb(if dark { 0x242529 } else { 0xfafafc }),
        ),
        (ClipboardHairline, v.with_alpha(0.1)),
        (
            NotificationSecondaryText,
            v.with_alpha(if dark { 0.55 } else { 0.5 }),
        ),
        (
            NotificationBannerSurface,
            if dark {
                Color::rgb(0x4d4d4d).with_alpha(0.65)
            } else {
                Color::rgb(0xf0f0f0).with_alpha(0.82)
            },
        ),
        (
            NotificationCentreCard,
            WHITE.with_alpha(if dark { 0.1 } else { 0.8 }),
        ),
        (
            NotificationCentreEmptyText,
            v.with_alpha(if dark { 0.5 } else { 0.45 }),
        ),
    ];
    for (id, color) in entries {
        m.set(id, color);
    }
}
/// Pinned Lawn Toolkit takes explicit mixers rather than a process-global C++
/// static initializer. Preserve built-in theme colors and use that owner.
pub fn provider(theme: &Theme) -> ColorProvider {
    ColorProvider::with_mixers(theme, &[Box::new(add_compositor_colors)])
}
pub fn provider_for_mode(theme: &Theme, dark: bool) -> ColorProvider {
    ColorProvider::for_mode(theme, dark, &[Box::new(add_compositor_colors)])
}
