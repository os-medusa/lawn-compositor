// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::look::{ShellStyle, read_look_file},
    render::{
        glass::{GlassParams, GlassRim},
        renderer::{Color, set_opaque_backdrop},
    },
    shell::{
        shell_data::{
            fishui_glass, glass_fixed, popup_glass, set_shell_data_directory_for_testing,
            shell_data_file,
        },
        shell_style::*,
    },
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    sync::{Mutex, MutexGuard},
};
static LOCK: Mutex<()> = Mutex::new(());
struct Fixture {
    _guard: MutexGuard<'static, ()>,
    directory: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let directory = std::env::temp_dir().join(format!(
            "lawn-shell-style-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        set_shell_style(&ShellStyle::default());
        set_opaque_backdrop(None);
        Self {
            _guard: guard,
            directory,
        }
    }
    fn set(&self, text: &str) {
        let path = self.directory.join("look.json");
        fs::write(&path, text).unwrap();
        set_shell_style(&read_look_file(path).style);
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        set_shell_style(&ShellStyle::default());
        set_opaque_backdrop(None);
        let _ = fs::remove_dir_all(&self.directory);
    }
}
const STEP: f32 = 1. / 256. + 1e-6;
fn near(a: f32, b: f32) {
    assert!((a - b).abs() <= STEP, "{a} differs from {b}");
}
fn same(a: GlassParams, b: GlassParams) {
    assert_eq!(a.enabled, b.enabled);
    assert_eq!(a.ignores_opaque_backdrop, b.ignores_opaque_backdrop);
    assert_eq!(a.rim_style, b.rim_style);
    for (x, y) in [
        (a.blur_sigma, b.blur_sigma),
        (a.bevel, b.bevel),
        (a.depth, b.depth),
        (a.profile, b.profile),
        (a.displacement, b.displacement),
        (a.chroma, b.chroma),
        (a.saturation, b.saturation),
        (a.rim, b.rim),
        (a.tint_red, b.tint_red),
        (a.tint_green, b.tint_green),
        (a.tint_blue, b.tint_blue),
        (a.tint_alpha, b.tint_alpha),
    ] {
        near(x, y);
    }
}
fn bubble() -> GlassParams {
    popup_glass(1., 1., 1., 0.6)
}
#[test]
fn source_default_style_keeps_built_in_glass_and_radius() {
    let _f = Fixture::new();
    let bubble = bubble();
    for component in [
        ShellComponent::DockTooltip,
        ShellComponent::MenubarPanel,
        ShellComponent::ControlCenter,
        ShellComponent::Osd,
    ] {
        assert_eq!(component_glass(component, bubble, false), bubble);
        assert_eq!(component_radius(component, 16.), 16.);
    }
}
#[test]
fn source_classic_popup_values_change_no_glass() {
    let f = Fixture::new();
    f.set(r#"{
        "dock_tooltip":{"material":{"blur":6,"refraction":20,"chroma":0.03,"saturation":1.2,"rim":0,"rim_style":"line","bevel":14,"depth":16,"profile":2.5,"tint_light":[1,1,1,0.6],"tint_dark":[0.17,0.17,0.19,0.6]}},
        "osd":{"material":{"blur":6,"refraction":20,"chroma":0.03,"saturation":1.2,"rim":0,"rim_style":"line","bevel":14,"depth":16,"profile":2.5,"tint_light":[0.9,0.9,0.92,0.72],"tint_dark":[0.1,0.1,0.11,0.75]}}
    }"#);
    for (component, dark, tint) in [
        (ShellComponent::DockTooltip, false, [1., 1., 1., 0.6]),
        (ShellComponent::DockTooltip, true, [0.17, 0.17, 0.19, 0.6]),
        (ShellComponent::Osd, false, [0.9, 0.9, 0.92, 0.72]),
        (ShellComponent::Osd, true, [0.1, 0.1, 0.11, 0.75]),
    ] {
        let b = popup_glass(tint[0], tint[1], tint[2], tint[3]);
        same(b, component_glass(component, b, dark));
    }
}
#[test]
fn source_value_reaches_its_component_only() {
    let f = Fixture::new();
    let b = bubble();
    f.set(r##"{"controlcenter":{"material":{"blur":2,"refraction":10,"saturation":1.5,"bevel":21,"tint_light":"#202020C0"},"radius":20},"menubar_panel":{"radius":12}}"##);
    let glass = component_glass(ShellComponent::ControlCenter, b, false);
    assert_eq!(glass.blur_sigma, glass_fixed(2.));
    assert_eq!(glass.displacement, glass_fixed(10.));
    assert_eq!(glass.saturation, glass_fixed(1.5));
    assert_eq!(glass.bevel, glass_fixed(21.));
    assert_eq!(glass.depth, glass_fixed(24.));
    near(glass.tint_red, 32. / 255.);
    near(glass.tint_alpha, 192. / 255.);
    assert_eq!(glass.chroma, b.chroma);
    assert_eq!(glass.rim, b.rim);
    assert_eq!(
        b.tint_alpha,
        component_glass(ShellComponent::ControlCenter, b, true).tint_alpha
    );
    assert_eq!(component_glass(ShellComponent::MenubarPanel, b, false), b);
    assert_eq!(component_glass(ShellComponent::Osd, b, false), b);
    assert_eq!(component_radius(ShellComponent::ControlCenter, 16.), 20.);
    assert_eq!(component_radius(ShellComponent::MenubarPanel, 16.), 12.);
    assert_eq!(component_radius(ShellComponent::Osd, 18.), 18.);
    f.set(r#"{"osd":{"radius":14.5}}"#);
    assert_eq!(component_radius(ShellComponent::Osd, 18.), 15.);
}
#[test]
fn source_lip_depth_profile_and_bevel() {
    let f = Fixture::new();
    let b = bubble();
    f.set(r#"{"controlcenter":{"material":{"depth":30,"profile":2}},"osd":{"material":{"bevel":21,"depth":10}},"menubar_panel":{"material":{"bevel":21,"profile":4}}}"#);
    let c = component_glass(ShellComponent::ControlCenter, b, false);
    assert_eq!(c.depth, glass_fixed(30.));
    assert_eq!(c.profile, glass_fixed(2.));
    assert_eq!(c.bevel, b.bevel);
    let o = component_glass(ShellComponent::Osd, b, false);
    assert_eq!(o.bevel, glass_fixed(21.));
    assert_eq!(o.depth, glass_fixed(10.));
    assert_eq!(o.profile, b.profile);
    let p = component_glass(ShellComponent::MenubarPanel, b, false);
    assert_eq!(p.depth, glass_fixed(24.));
    assert_eq!(p.profile, glass_fixed(4.));
}
#[test]
fn source_rim_style_reaches_its_component() {
    let f = Fixture::new();
    let b = bubble();
    assert_eq!(b.rim_style, GlassRim::Line);
    f.set(r#"{"controlcenter":{"material":{"rim":1,"rim_style":"reflection"}},"osd":{"material":{"rim":1,"rim_style":"line"}},"menubar_panel":{"material":{"rim":1,"rim_style":"mirror"}}}"#);
    for (component, rim) in [
        (ShellComponent::ControlCenter, GlassRim::Reflection),
        (ShellComponent::Osd, GlassRim::Line),
        (ShellComponent::MenubarPanel, GlassRim::Line),
        (ShellComponent::DockTooltip, GlassRim::Line),
    ] {
        assert_eq!(component_glass(component, b, false).rim_style, rim);
    }
    let reflecting = GlassParams {
        rim_style: GlassRim::Reflection,
        ..b
    };
    assert_eq!(
        component_glass(ShellComponent::MenubarPanel, reflecting, false).rim_style,
        GlassRim::Reflection
    );
    assert_eq!(
        component_glass(ShellComponent::Osd, reflecting, false).rim_style,
        GlassRim::Line
    );
}
#[test]
fn source_reduce_transparency_wins_except_radius() {
    let f = Fixture::new();
    let b = bubble();
    set_opaque_backdrop(Some(Color {
        r: 0.96,
        g: 0.96,
        b: 0.98,
        a: 1.,
    }));
    f.set(r##"{"dock_tooltip":{"material":{"blur":1,"tint_light":"#FF000080"},"radius":6}}"##);
    assert_eq!(component_glass(ShellComponent::DockTooltip, b, false), b);
    assert_eq!(component_radius(ShellComponent::DockTooltip, 10.), 6.);
}
#[test]
fn source_module_inherits_center_and_media_inherits_module() {
    let f = Fixture::new();
    let b = bubble();
    assert_eq!(module_glass(b, false), b);
    assert_eq!(media_glass(b, false), b);
    f.set(r#"{"controlcenter":{"material":{"saturation":1.5,"refraction":30}}}"#);
    assert_eq!(
        module_glass(b, false),
        component_glass(ShellComponent::ControlCenter, b, false)
    );
    f.set(r##"{"controlcenter":{"material":{"saturation":1.5,"refraction":30},"module":{"refraction":12,"rim":0.4,"tint_dark":"#10101080"},"media":{"depth":20}}}"##);
    let m = module_glass(b, true);
    assert_eq!(m.displacement, glass_fixed(12.));
    assert_eq!(m.rim, glass_fixed(0.4));
    assert_eq!(m.saturation, glass_fixed(1.5));
    near(m.tint_red, 16. / 255.);
    assert_eq!(
        component_glass(ShellComponent::ControlCenter, b, true).displacement,
        glass_fixed(30.)
    );
    assert_eq!(module_glass(b, false).tint_alpha, b.tint_alpha);
    assert_eq!(media_glass(b, true).depth, glass_fixed(20.));
    assert_eq!(media_glass(b, true).displacement, m.displacement);
    set_opaque_backdrop(Some(Color {
        r: 0.96,
        g: 0.96,
        b: 0.98,
        a: 1.,
    }));
    assert_eq!(module_glass(b, true), b);
    assert_eq!(media_glass(b, true), b);
}
#[test]
fn source_generation_builtin_quantization_and_data_directory() {
    let f = Fixture::new();
    let generation = shell_style_generation();
    f.set("{}");
    assert_eq!(shell_style_generation(), generation + 1);
    set_shell_style(&shell_style());
    assert_eq!(shell_style_generation(), generation + 2);
    let glass = fishui_glass();
    assert!(glass.enabled);
    assert_eq!(glass.blur_sigma, glass_fixed(1.2));
    assert_eq!(glass.ior, glass_fixed(1.7));
    assert_eq!(
        glass.tint_alpha,
        glass_fixed((0.12f64 * 65535.).round() / 65535.)
    );
    assert_eq!(glass_fixed(0.5 / 256.), 1. / 256.);
    assert_eq!(glass_fixed(-0.5 / 256.), -1. / 256.);
    set_shell_data_directory_for_testing(&f.directory);
    assert_eq!(
        shell_data_file("nested/icon.svg"),
        f.directory.join("nested/icon.svg")
    );
    assert_eq!(
        shell_data_file("/nested/icon.svg"),
        f.directory.join("nested/icon.svg")
    );
    set_shell_data_directory_for_testing(
        option_env!("CUTEFISH_SHELL_DATA_DIR")
            .unwrap_or("/usr/local/share/cutefish-compositor/shell"),
    );
}
