// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::core::look::*;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "lawn-look-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        Self(directory)
    }
    fn write(&self, text: &str) -> PathBuf {
        let path = self.0.join("look.json");
        fs::write(&path, text).unwrap();
        path
    }
    fn style(&self, text: &str) -> ShellStyle {
        read_look_file(self.write(text)).style
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn ramp(clear: f64, middle: f64, tinted: f64) -> Option<TintRamp> {
    Some(TintRamp {
        clear,
        middle,
        tinted,
    })
}
fn color(red: f64, green: f64, blue: f64, alpha: f64) -> GlassColor {
    GlassColor {
        red,
        green,
        blue,
        alpha,
    }
}
#[test]
fn missing_or_broken_pack_keeps_built_in() {
    let f = Fixture::new();
    assert_eq!(
        read_look_file(f.0.join("nonexistent/look.json")),
        Look::default()
    );
    for text in ["", r#"{"schema": 1"#] {
        assert_eq!(read_look_file(f.write(text)), Look::default());
    }
    assert_eq!(read_look(""), Look::default());
    assert_eq!(read_look("../escape"), Look::default());
}
#[test]
fn no_style_keeps_every_built_in_value() {
    let f = Fixture::new();
    for text in [
        r#"{"schema":1,"name":"Empty"}"#,
        r#"{"material":{},"dock":{}}"#,
        r#"{"dock":{"material":{}},"osd":{"material":{}}}"#,
    ] {
        assert_eq!(f.style(text), ShellStyle::default());
    }
    assert_eq!(
        read_look_file(f.0.join("missing/look.json")).style,
        ShellStyle::default()
    );
}
#[test]
fn styles_are_read_per_component() {
    let f = Fixture::new();
    let style=f.style(r##"{
        "dock":{"material":{"blur":[0.5,1,7],"refraction":30,"chroma":0.01,
            "saturation":[1.4,1.3,1],"rim":0.25,"rim_style":"reflection","bevel":12,"depth":20,"profile":2,
            "tint_light":["#FFFFFF22",[1,1,1,0.2],"#FFFFFF80"],"tint_dark":"#10101040"},"radius":0.3,"shadow":0.5},
        "menubar_panel":{"material":{"blur":4,"refraction":40,"chroma":0.03,"saturation":1.2,"rim":0.5,"rim_style":"line",
            "bevel":10,"depth":0,"profile":6,"tint_light":"#F0F0F0B0","tint_dark":[0.1,0.1,0.1,0.6]},"radius":14},
        "dock_tooltip":{"radius":8},
        "controlcenter":{"material":{"saturation":1.4,"rim_style":"reflection"},"radius":20},
        "osd":{"material":{"blur":3},"radius":18,"shadow":1.2}
    }"##);
    let dock = &style.dock.material;
    assert_eq!(dock.blur, ramp(0.5, 1., 7.));
    assert_eq!(dock.refraction, ramp(30., 30., 30.));
    assert_eq!(dock.chroma, Some(0.01));
    assert_eq!(dock.saturation, ramp(1.4, 1.3, 1.));
    assert_eq!(dock.rim, Some(0.25));
    assert_eq!(dock.rim_style, Some(RimStyle::Reflection));
    assert_eq!(dock.bevel, Some(12.));
    assert_eq!(dock.depth, Some(20.));
    assert_eq!(dock.profile, Some(2.));
    assert_eq!(
        dock.tint_light,
        Some([
            color(1., 1., 1., 34. / 255.),
            color(1., 1., 1., 0.2),
            color(1., 1., 1., 128. / 255.)
        ])
    );
    assert_eq!(
        dock.tint_dark,
        Some([color(16. / 255., 16. / 255., 16. / 255., 64. / 255.); 3])
    );
    assert_eq!(style.dock.radius, Some(0.3));
    assert_eq!(style.dock.shadow, Some(0.5));
    let panel = &style.menubar_panel.material;
    assert_eq!(panel.blur, Some(4.));
    assert_eq!(panel.refraction, Some(40.));
    assert_eq!(panel.chroma, Some(0.03));
    assert_eq!(panel.saturation, Some(1.2));
    assert_eq!(panel.rim, Some(0.5));
    assert_eq!(panel.rim_style, Some(RimStyle::Line));
    assert_eq!(panel.bevel, Some(10.));
    assert_eq!(panel.depth, Some(0.));
    assert_eq!(panel.profile, Some(6.));
    assert_eq!(
        panel.tint_light,
        Some(color(240. / 255., 240. / 255., 240. / 255., 176. / 255.))
    );
    assert_eq!(panel.tint_dark, Some(color(0.1, 0.1, 0.1, 0.6)));
    assert_eq!(style.menubar_panel.radius, Some(14.));
    assert_eq!(style.dock_tooltip.radius, Some(8.));
    assert_eq!(style.dock_tooltip.material, GlassMaterial::default());
    assert_eq!(style.control_center.material.saturation, Some(1.4));
    assert_eq!(
        style.control_center.material.rim_style,
        Some(RimStyle::Reflection)
    );
    assert_eq!(style.control_center.radius, Some(20.));
    assert_eq!(style.osd.material.blur, Some(3.));
    assert_eq!(style.osd.radius, Some(18.));
    assert_eq!(style.osd.shadow, Some(1.2));
}
#[test]
fn out_of_range_or_mistyped_values_are_dropped() {
    let f = Fixture::new();
    assert_eq!(f.style(r##"{
        "dock":{"material":{"blur":9,"refraction":[10,20],"chroma":"0.01","saturation":[1,1,3],"rim":-0.1,
        "rim_style":"mirror","bevel":1,"depth":65,"profile":1,"tint_light":["#FFFFFF","#FFFFFF"],"tint_dark":"#1010"},"radius":0.9,"shadow":2},
        "menubar_panel":{"material":{"blur":[1,2,3],"refraction":101,"chroma":0.2,"saturation":0.4,"rim":2,
        "rim_style":1,"bevel":"18","depth":-1,"profile":[2,2,2],"tint_light":"#FFFFFF20","tint_dark":[0.1,0.1,1.1,0.6]},"radius":2,"shadow":1},
        "controlcenter":{"material":{"tint_light":"#GGFFFFFF","tint_dark":[0.1,0.1,0.1],"depth":"16","profile":6.5},"radius":"16","shadow":0.5},
        "dock_tooltip":{"radius":40,"shadow":1},"osd":{"material":[],"radius":-1,"shadow":0}
    }"##),ShellStyle::default());
}
#[test]
fn one_bad_value_keeps_the_rest() {
    let f = Fixture::new();
    let style =
        f.style(r#"{"menubar_panel":{"material":{"blur":20,"saturation":1.1},"radius":99}}"#);
    assert_eq!(style.menubar_panel.material.blur, None);
    assert_eq!(style.menubar_panel.material.saturation, Some(1.1));
    assert_eq!(style.menubar_panel.radius, None);
}
#[test]
fn pack_artwork_is_relative_to_the_pack() {
    let f = Fixture::new();
    for text in [
        r#"{"controlcenter":{}}"#,
        r#"{"controlcenter":{"icons":"theme"}}"#,
        r#"{"controlcenter":{"icons":"/usr/share/icons"}}"#,
        r#"{"osd":{"icons":"pack"}}"#,
    ] {
        assert!(
            f.style(text)
                .control_center
                .icons_directory
                .as_os_str()
                .is_empty()
        );
    }
    assert_eq!(
        f.style(r#"{"controlcenter":{"icons":"pack"}}"#)
            .control_center
            .icons_directory,
        f.0.join("icons")
    );
}
#[test]
fn presence_is_read_for_control_center_and_osd() {
    let f = Fixture::new();
    let style=f.style(r#"{
        "controlcenter":{"presence":{"open":{"stiffness":24,"duration":400},"close":{"stiffness":30,"duration":300},"lens":1.5,"tint":2,"rim":[2,1.5],"swell":0.01,"rise":1.5}},
        "osd":{"presence":{"open":{"stiffness":20,"duration":250},"close":{"stiffness":40,"duration":200},"rim":3,"swell":-0.04}},
        "menubar_panel":{"presence":{"open":{"stiffness":24,"duration":400},"close":{"stiffness":30,"duration":300}}}
    }"#);
    let center = PresenceStyle {
        open: PresenceSpring {
            stiffness: 24.,
            duration: 400.,
        },
        close: PresenceSpring {
            stiffness: 30.,
            duration: 300.,
        },
        lens: 1.5,
        tint: 2.,
        rim_open: 2.,
        rim_close: 1.5,
        swell: 0.01,
        rise: 1.5,
    };
    let osd = PresenceStyle {
        open: PresenceSpring {
            stiffness: 20.,
            duration: 250.,
        },
        close: PresenceSpring {
            stiffness: 40.,
            duration: 200.,
        },
        rim_open: 3.,
        rim_close: 3.,
        swell: -0.04,
        ..Default::default()
    };
    assert_eq!(style.control_center.presence, Some(center));
    assert_eq!(style.osd.presence, Some(osd));
    assert_eq!(style.menubar_panel.presence, None);
    assert_eq!(style.dock_tooltip.presence, None);
}
#[test]
fn presence_needs_both_springs_and_drops_bad_values() {
    let f = Fixture::new();
    for text in [
        r#"{"osd":{"presence":{}}}"#,
        r#"{"osd":{"presence":true}}"#,
        r#"{"osd":{"presence":{"open":{"stiffness":24,"duration":400}}}}"#,
        r#"{"osd":{"presence":{"open":{"stiffness":24,"duration":400},"close":{"stiffness":30}}}}"#,
        r#"{"osd":{"presence":{"open":{"stiffness":0.5,"duration":400},"close":{"stiffness":30,"duration":300}}}}"#,
        r#"{"osd":{"presence":{"open":{"stiffness":24,"duration":400},"close":{"stiffness":30,"duration":3000}}}}"#,
    ] {
        assert_eq!(f.style(text).osd.presence, None);
    }
    let center=f.style(r#"{"controlcenter":{"presence":{"open":{"stiffness":24,"duration":400},"close":{"stiffness":30,"duration":300},"lens":5,"tint":"2","rim":[2,1.5,1],"swell":0.5,"rise":-40}}}"#);
    assert_eq!(
        center.control_center.presence,
        Some(PresenceStyle {
            open: PresenceSpring {
                stiffness: 24.,
                duration: 400.
            },
            close: PresenceSpring {
                stiffness: 30.,
                duration: 300.
            },
            ..Default::default()
        })
    );
}
#[test]
fn control_center_modules_and_frost() {
    let f = Fixture::new();
    let style=f.style(r##"{
        "controlcenter":{"modules":"separate","module":{"blur":2.3,"refraction":20,"rim_style":"reflection","tint_dark":"#20202040"},"frost":{"blur":1.6,"spread":160,"shade":0.06}},
        "osd":{"modules":"separate","module":{"blur":2},"frost":{"spread":40}}
    }"##);
    let center = style.control_center;
    assert_eq!(center.modules, ModulesStyle::Separate);
    assert_eq!(center.module.blur, Some(2.3));
    assert_eq!(center.module.refraction, Some(20.));
    assert_eq!(center.module.rim_style, Some(RimStyle::Reflection));
    assert_eq!(center.module.tint_dark, None);
    assert_eq!(center.material, GlassMaterial::default());
    assert_eq!(
        center.frost,
        FrostStyle {
            blur: Some(1.6),
            spread: Some(160.),
            shade: Some(0.06)
        }
    );
    assert_eq!(center.module_radius, None);
    assert_eq!(center.media_radius, None);
    assert_eq!(style.osd, OsdStyle::default());
    let rounder=f.style(r#"{"controlcenter":{"radius":20,"module_radius":22,"media_radius":28},"osd":{"module_radius":22}}"#);
    assert_eq!(rounder.control_center.radius, Some(20.));
    assert_eq!(rounder.control_center.module_radius, Some(22.));
    assert_eq!(rounder.control_center.media_radius, Some(28.));
    assert_eq!(rounder.osd, OsdStyle::default());
    let invalid = f.style(r#"{"controlcenter":{"module_radius":40,"media_radius":2}}"#);
    assert_eq!(invalid.control_center.module_radius, None);
    assert_eq!(invalid.control_center.media_radius, None);
}
#[test]
fn modules_default_grouped_details_slide_knobs_solid_and_partial_frost() {
    let f = Fixture::new();
    for text in [
        r#"{"controlcenter":{}}"#,
        r#"{"controlcenter":{"modules":"apart","module":[],"frost":{"blur":9,"spread":300,"shade":0.6}}}"#,
    ] {
        assert_eq!(f.style(text).control_center, ControlCenterStyle::default());
    }
    for text in [
        r#"{"controlcenter":{"modules":"grouped"}}"#,
        r#"{"controlcenter":{"modules":1}}"#,
    ] {
        assert_eq!(f.style(text).control_center.modules, ModulesStyle::Grouped);
    }
    assert_eq!(
        f.style(r#"{"controlcenter":{"details":"from_module"}}"#)
            .control_center
            .details,
        DetailsStyle::FromModule
    );
    for text in [
        r#"{"controlcenter":{"details":"slide"}}"#,
        r#"{"controlcenter":{"details":"grow"}}"#,
        r#"{"osd":{"details":"from_module"}}"#,
    ] {
        assert_eq!(f.style(text).control_center.details, DetailsStyle::Slide);
    }
    assert_eq!(
        f.style(r#"{"controlcenter":{"knob":"lens"}}"#)
            .control_center
            .knob,
        KnobStyle::Lens
    );
    for text in [
        r#"{"controlcenter":{"knob":"solid"}}"#,
        r#"{"controlcenter":{"knob":true}}"#,
    ] {
        assert_eq!(f.style(text).control_center.knob, KnobStyle::Solid);
    }
    assert_eq!(
        f.style(r#"{"controlcenter":{"frost":{"blur":-1,"spread":120,"shade":"0.1"}}}"#)
            .control_center
            .frost,
        FrostStyle {
            blur: None,
            spread: Some(120.),
            shade: None
        }
    );
}
#[test]
fn control_center_follows_appearance_unless_dark() {
    let f = Fixture::new();
    for text in [
        r#"{"controlcenter":{}}"#,
        r#"{"controlcenter":{"appearance":"follow"}}"#,
        r#"{"controlcenter":{"appearance":"light"}}"#,
        r#"{"osd":{"appearance":"dark"}}"#,
    ] {
        assert_eq!(
            f.style(text).control_center.appearance,
            PanelAppearance::Follow
        );
    }
    let center=f.style(r##"{"controlcenter":{"appearance":"dark","material":{"tint_dark":"#20202040"},"module":{"tint_dark":"#20202040","tint_light":[1,1,1,0]}}}"##).control_center;
    assert_eq!(center.appearance, PanelAppearance::Dark);
    assert_eq!(center.module.tint_dark.unwrap().alpha, 64. / 255.);
    assert!(center.module.tint_light.is_some());
    assert_eq!(center.material.tint_dark, None);
}
#[test]
fn osd_position_defaults_top_or_bar_item() {
    let f = Fixture::new();
    for text in [
        r#"{"osd":{}}"#,
        r#"{"osd":{"position":"top"}}"#,
        r#"{"osd":{"position":"center"}}"#,
        r#"{"osd":{"position":1}}"#,
        r#"{"controlcenter":{"position":"bar_item"}}"#,
    ] {
        assert_eq!(f.style(text).osd.position, OsdPosition::Top);
    }
    let osd = f
        .style(r#"{"osd":{"position":"bar_item","radius":20}}"#)
        .osd;
    assert_eq!(osd.position, OsdPosition::BarItem);
    assert_eq!(osd.radius, Some(20.));
}
#[test]
fn module_on_defaults_accent_or_white() {
    let f = Fixture::new();
    for text in [
        r#"{"controlcenter":{}}"#,
        r#"{"controlcenter":{"module_on":"accent"}}"#,
        r#"{"controlcenter":{"module_on":"black"}}"#,
        r#"{"controlcenter":{"module_on":1}}"#,
    ] {
        assert_eq!(
            f.style(text).control_center.module_on,
            ModuleOnStyle::Accent
        );
    }
    assert_eq!(
        f.style(r#"{"controlcenter":{"module_on":"white"}}"#)
            .control_center
            .module_on,
        ModuleOnStyle::White
    );
}
#[test]
fn control_center_colors_per_appearance() {
    let f = Fixture::new();
    let empty = f.style(r#"{"controlcenter":{}}"#).control_center;
    assert_eq!(empty.colors_light, ModuleColors::default());
    assert_eq!(empty.colors_dark, ModuleColors::default());
    let style=f.style(r##"{
        "controlcenter":{"colors_dark":{"ink":"#FFFFFFF2","fill":"#FFFFFF29","fill_pressed":[1,1,1,0.26],"chevron":"#FFFFFF8C","track":"#FFFFFF29","knob":"#EDEDF0","knob_shadow":"#00000028","on_pressed":"#DBDBE0","on_glyph":"#000000D9"},"colors_light":{"knob":"#EDEDF0","track":"#00000014"}},
        "osd":{"colors_dark":{"knob":"#EDEDF0"}}
    }"##);
    let dark = style.control_center.colors_dark;
    assert_eq!(dark.ink.unwrap().alpha, 242. / 255.);
    assert_eq!(dark.fill.unwrap().alpha, 41. / 255.);
    assert_eq!(dark.fill_pressed, Some(color(1., 1., 1., 0.26)));
    assert_eq!(dark.chevron.unwrap().alpha, 140. / 255.);
    assert_eq!(dark.track.unwrap().alpha, 41. / 255.);
    assert_eq!(dark.knob.unwrap().red, 237. / 255.);
    assert_eq!(dark.knob.unwrap().alpha, 1.);
    assert_eq!(dark.knob_shadow.unwrap().alpha, 40. / 255.);
    assert!(dark.on_pressed.is_some() && dark.on_glyph.is_some());
    let light = style.control_center.colors_light;
    assert!(light.knob.is_some() && light.track.is_some());
    assert!(light.ink.is_none() && light.fill.is_none());
    assert_eq!(style.osd, OsdStyle::default());
    let kept=f.style(r##"{"controlcenter":{"colors_dark":{"ink":"white","knob":"#EDEDF","track":[0,0,0,2],"chevron":"#00FF00"}}}"##).control_center.colors_dark;
    assert_eq!(
        kept,
        ModuleColors {
            chevron: Some(color(0., 1., 0., 1.)),
            ..Default::default()
        }
    );
    assert_eq!(
        f.style(r##"{"controlcenter":{"colors_dark":"#FFFFFF"}}"##)
            .control_center
            .colors_dark,
        ModuleColors::default()
    );
}
#[test]
fn media_has_own_material() {
    let f = Fixture::new();
    assert_eq!(
        f.style(r#"{"controlcenter":{}}"#).control_center.media,
        GlassMaterial::default()
    );
    let center=f.style(r#"{"controlcenter":{"module":{"refraction":57.6,"bevel":14.35},"media":{"refraction":75.6,"bevel":18.8,"chroma":0.023}}}"#).control_center;
    assert_eq!(center.module.refraction, Some(57.6));
    assert_eq!(center.media.refraction, Some(75.6));
    assert_eq!(center.media.bevel, Some(18.8));
    assert_eq!(center.media.chroma, Some(0.023));
    assert_eq!(center.media.blur, None);
    assert_eq!(
        f.style(r#"{"controlcenter":{"media":{"refraction":-4}}}"#)
            .control_center
            .media
            .refraction,
        None
    );
}
