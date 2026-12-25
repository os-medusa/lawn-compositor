// SPDX-License-Identifier: BSD-3-Clause
//! Shared source backdrop judgment for embedded and external panel hosts.
//! Does not expose wallpaper pixels or grant any foreign-surface control.
use super::menu_bar::{BackgroundPreferences, BackgroundTone};
use crate::shell::wallpaper::bar_backdrop::{Style, prefers_white, relative_luminance};
use lawn_toolkit::ui::geometry::Color;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub fill: Color,
    pub gradient: Option<Color>,
    pub light_contents: bool,
    pub maximized: bool,
}
impl Default for Look {
    fn default() -> Self {
        Self {
            fill: Color {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            },
            gradient: None,
            light_contents: false,
            maximized: false,
        }
    }
}
fn gradient_prefers_white(top: Color, wallpaper: Color) -> bool {
    let alpha = top.a as f64 / 255.;
    let lum = |a: f64, f: f64| {
        let blend = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * a) * f;
        relative_luminance(
            blend(wallpaper.r, top.r),
            blend(wallpaper.g, top.g),
            blend(wallpaper.b, top.b),
        )
    };
    let dark_trans = (255. - 217.) / 255.;
    let contrast = |a: f64| (lum(a, 1.) + 0.05) / (lum(a, dark_trans) + 0.05);
    1.05 / (lum(alpha, 1.).max(lum(0., 1.)) + 0.05) >= contrast(alpha).min(contrast(0.))
}

pub fn look_for(
    prefs: BackgroundPreferences,
    dark: bool,
    opaque: bool,
    maxed: bool,
    backdrop: Option<Style>,
) -> Look {
    let mut look = Look {
        light_contents: backdrop.map_or(dark, |b| b.use_light_foreground),
        maximized: maxed,
        ..Default::default()
    };
    if maxed {
        look.fill = Color::rgb(0);
        look.light_contents = true;
    } else if opaque {
        look.fill = Color::rgb(if dark { 0x202020 } else { 0xdadada });
        look.light_contents = dark;
    } else if prefs.shown {
        let mean = backdrop.map_or(Color::rgb(if dark { 0x1e1e1e } else { 0xf6f6f6 }), |b| {
            b.mean_color
        });
        let tint = Color::rgb(
            if prefs.tone == BackgroundTone::Dark || (prefs.tone == BackgroundTone::System && dark)
            {
                0x1e1e1e
            } else {
                0xf6f6f6
            },
        );
        let alpha = f64::from(prefs.opacity.clamp(20, 100)) / 100.;
        let fill = tint.with_alpha(alpha);
        if prefs.gradient {
            look.gradient = Some(fill);
            look.light_contents = gradient_prefers_white(fill, mean);
        } else {
            look.fill = fill;
            let blend = |a: u8, b: u8| a as f64 + (b as f64 - a as f64) * alpha;
            look.light_contents = prefers_white(relative_luminance(
                blend(mean.r, tint.r),
                blend(mean.g, tint.g),
                blend(mean.b, tint.b),
            ));
        }
    }
    look
}
/// State consumed by one external panel for an applied output. If
/// wallpaper_valid is false, color comes from the configured/system theme,
/// not a fabricated sample. Fullscreen hides the panel, independently of max.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PanelAppearance {
    pub look: Look,
    pub wallpaper_valid: bool,
    pub fullscreen: bool,
    pub blur_allowed: bool,
}
impl PanelAppearance {
    pub fn new(
        prefs: BackgroundPreferences,
        dark: bool,
        opaque: bool,
        maxed: bool,
        fullscreen: bool,
        backdrop: Option<Style>,
    ) -> Self {
        Self {
            look: look_for(prefs, dark, opaque, maxed, backdrop),
            wallpaper_valid: backdrop.is_some(),
            fullscreen,
            blur_allowed: !(maxed || fullscreen || opaque),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn maximized_is_black_rejects_gradient_and_blur_but_not_fullscreen() {
        let prefs = BackgroundPreferences {
            shown: true,
            gradient: true,
            ..Default::default()
        };
        let max = PanelAppearance::new(prefs, false, false, true, false, None);
        assert_eq!(max.look.fill, Color::rgb(0));
        assert!(max.look.light_contents && max.look.gradient.is_none());
        assert!(!max.blur_allowed && !max.fullscreen && !max.wallpaper_valid);
        let normal = PanelAppearance::new(prefs, true, false, false, false, None);
        assert_eq!(
            normal.look.gradient.unwrap(),
            Color::rgb(0x1e1e1e).with_alpha(0.6)
        );
        assert!(normal.blur_allowed);
        let full = PanelAppearance::new(prefs, true, false, false, true, None);
        assert!(full.fullscreen && !full.blur_allowed && !full.look.maximized);
    }
}
