// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::look::{GlassColor, RimStyle, ShellStyle, TintRamp},
    render::{
        glass::GlassRim,
        renderer::{Color, set_opaque_backdrop},
    },
    shell::{
        dock::{
            dock_material::{corner_radius, device_step, dock_glass, glass_amount, glass_blend},
            dock_settings::Style,
        },
        shell_data::glass_fixed,
        shell_style::set_shell_style,
    },
};
use lawn_toolkit::ui::theme::Theme;
use std::sync::{Mutex, MutexGuard};
static LOCK: Mutex<()> = Mutex::new(());
struct Fixture {
    _guard: MutexGuard<'static, ()>,
}
impl Fixture {
    fn new() -> Self {
        let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_shell_style(&ShellStyle::default());
        set_opaque_backdrop(None);
        Self { _guard: guard }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        set_shell_style(&ShellStyle::default());
        set_opaque_backdrop(None);
    }
}
fn ramp(clear: f64, middle: f64, tinted: f64) -> TintRamp {
    TintRamp {
        clear,
        middle,
        tinted,
    }
}
fn color(red: f64, green: f64, blue: f64, alpha: f64) -> GlassColor {
    GlassColor {
        red,
        green,
        blue,
        alpha,
    }
}
fn near(a: f32, b: f32) {
    assert!((a - b).abs() <= 1. / 256. + 1e-6, "{a} != {b}");
}
#[test]
fn source_dock_look_applies_only_chosen_material_and_radius() {
    let _f = Fixture::new();
    let theme = Theme::light();
    let built_in = dock_glass(&theme, 0.5);
    let radius = corner_radius(Style::Floating, 86., 86);
    let mut style = ShellStyle::default();
    style.dock.material.blur = Some(ramp(3., 3., 3.));
    style.dock.material.rim = Some(0.5);
    style.dock.material.depth = Some(24.);
    style.dock.material.profile = Some(2.);
    style.dock.material.rim_style = Some(RimStyle::Reflection);
    style.dock.material.tint_light = Some([color(1., 0., 0., 0.5); 3]);
    style.dock.material.tint_dark = style.dock.material.tint_light;
    style.dock.radius = Some(0.25);
    set_shell_style(&style);
    let glass = dock_glass(&theme, 0.5);
    assert_eq!(glass.blur_sigma, glass_fixed(3.));
    assert_eq!(glass.rim, glass_fixed(0.5));
    assert_eq!(glass.depth, glass_fixed(24.));
    assert_eq!(glass.profile, glass_fixed(2.));
    assert_eq!(glass.bevel, built_in.bevel);
    assert_eq!(glass.displacement, built_in.displacement);
    assert_eq!(built_in.rim_style, GlassRim::Line);
    assert_eq!(glass.rim_style, GlassRim::Reflection);
    near(glass.tint_red, 1.);
    near(glass.tint_green, 0.);
    near(glass.tint_alpha, 0.5);
    assert_eq!(corner_radius(Style::Floating, 86., 86), 21.5);
    assert_eq!(corner_radius(Style::Docked, 86., 86), 21.5 * 20. / 28.);
    set_shell_style(&ShellStyle::default());
    assert_eq!(dock_glass(&theme, 0.5), built_in);
    assert_eq!(corner_radius(Style::Floating, 86., 86), radius);
}
#[test]
fn source_classic_dock_material_matches_builtin_in_both_modes() {
    let _f = Fixture::new();
    let mut classic = ShellStyle::default();
    let m = &mut classic.dock.material;
    m.blur = Some(ramp(0.6, 1., 8.));
    m.refraction = Some(ramp(36., 36., 0.));
    m.chroma = Some(0.);
    m.saturation = Some(ramp(1.4, 1.3, 1.));
    m.rim = Some(1.);
    m.rim_style = Some(RimStyle::Line);
    m.bevel = Some(14.);
    m.depth = Some(16.);
    m.profile = Some(2.5);
    m.tint_light = Some([
        color(0.375, 0.375, 0.375, 0.16),
        color(0.6, 0.6, 0.6, 0.25),
        color(1., 1., 1., 0.53),
    ]);
    m.tint_dark = Some([
        color(0.046 / 0.12, 0.046 / 0.12, 0.046 / 0.12, 0.12),
        color(0.11 / 0.29, 0.11 / 0.29, 0.11 / 0.29, 0.29),
        color(0.38, 0.38, 0.38, 0.5),
    ]);
    classic.dock.radius = Some(28. / 86.);
    for theme in [Theme::light(), Theme::dark()] {
        set_shell_style(&ShellStyle::default());
        let b = dock_glass(&theme, 0.5);
        let radius = corner_radius(Style::Floating, 86., 86);
        set_shell_style(&classic);
        let glass = dock_glass(&theme, 0.5);
        for (x, y) in [
            (b.blur_sigma, glass.blur_sigma),
            (b.displacement, glass.displacement),
            (b.saturation, glass.saturation),
            (b.bevel, glass.bevel),
            (b.depth, glass.depth),
            (b.profile, glass.profile),
            (b.rim, glass.rim),
            (b.tint_red, glass.tint_red),
            (b.tint_alpha, glass.tint_alpha),
        ] {
            near(x, y);
        }
        assert_eq!(b.rim_style, glass.rim_style);
        assert!((radius - corner_radius(Style::Floating, 86., 86)).abs() < 1e-9);
    }
}
#[test]
fn source_dock_opaque_policy_and_premultiplied_tint() {
    let _f = Fixture::new();
    let theme = Theme::light();
    let mut style = ShellStyle::default();
    style.dock.material.tint_light = Some([
        color(1., 0., 0., 0.),
        color(0., 1., 0., 0.5),
        color(0., 0., 1., 1.),
    ]);
    set_shell_style(&style);
    let clear = dock_glass(&theme, 0.);
    assert_eq!(clear.tint_alpha, 0.);
    assert_eq!(clear.tint_red, 0.);
    let middle = dock_glass(&theme, 0.5);
    near(middle.tint_green, 1.);
    near(middle.tint_alpha, 0.5);
    set_opaque_backdrop(Some(Color {
        r: 0.96,
        g: 0.96,
        b: 0.98,
        a: 1.,
    }));
    let opaque = dock_glass(&theme, 0.5);
    assert!(opaque.ignores_opaque_backdrop);
    assert_eq!(opaque.blur_sigma, 30.);
    assert_eq!(opaque.displacement, 0.);
    assert_eq!(opaque.chroma, 0.);
    assert_eq!(opaque.saturation, 1.);
    assert_eq!(opaque.rim, 1.);
    near(opaque.tint_alpha, 0.7);
    assert_eq!(opaque, dock_glass(&theme, 0.));
    assert_eq!(opaque, dock_glass(&theme, 1.));
}
#[test]
fn source_dock_tint_pace_and_device_step() {
    let _f = Fixture::new();
    assert_eq!(glass_amount(0.), 0.);
    assert_eq!(glass_amount(0.5), 0.5);
    assert_eq!(glass_amount(1.), 1.);
    assert_eq!(glass_blend(0., 1., 2., 3.), 1.);
    assert_eq!(glass_blend(0.5, 1., 2., 3.), 2.);
    assert_eq!(glass_blend(1., 1., 2., 3.), 3.);
    for i in 0..100 {
        let a = glass_amount(i as f64 / 100.);
        let b = glass_amount((i + 1) as f64 / 100.);
        assert!(a <= b);
    }
    assert_eq!(device_step(1.), 1);
    assert_eq!(device_step(1.25), 4);
    assert_eq!(device_step(1.5), 2);
    assert_eq!(device_step(1.2), 5);
}
