// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::base::{json::Value, paths};
use std::{
    fs,
    path::{Path, PathBuf},
};

// Values at the clear, default and tinted ends of the dock glass tint.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TintRamp {
    pub clear: f64,
    pub middle: f64,
    pub tinted: f64,
}
// Straight, not premultiplied, each component from 0 to 1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GlassColor {
    pub red: f64,
    pub green: f64,
    pub blue: f64,
    pub alpha: f64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RimStyle {
    Line,
    Reflection,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DockMaterial {
    pub blur: Option<TintRamp>,
    pub refraction: Option<TintRamp>,
    pub chroma: Option<f64>,
    pub saturation: Option<TintRamp>,
    pub rim: Option<f64>,
    pub rim_style: Option<RimStyle>,
    pub bevel: Option<f64>,
    pub depth: Option<f64>,
    pub profile: Option<f64>,
    pub tint_light: Option<[GlassColor; 3]>,
    pub tint_dark: Option<[GlassColor; 3]>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GlassMaterial {
    pub blur: Option<f64>,
    pub refraction: Option<f64>,
    pub chroma: Option<f64>,
    pub saturation: Option<f64>,
    pub rim: Option<f64>,
    pub rim_style: Option<RimStyle>,
    pub bevel: Option<f64>,
    pub depth: Option<f64>,
    pub profile: Option<f64>,
    pub tint_light: Option<GlassColor>,
    pub tint_dark: Option<GlassColor>,
}
// Angular frequency per second; duration in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PresenceSpring {
    pub stiffness: f64,
    pub duration: f64,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PresenceStyle {
    pub open: PresenceSpring,
    pub close: PresenceSpring,
    pub lens: f64,
    pub tint: f64,
    pub rim_open: f64,
    pub rim_close: f64,
    pub swell: f64,
    pub rise: f64,
}
impl Default for PresenceStyle {
    fn default() -> Self {
        Self {
            open: PresenceSpring::default(),
            close: PresenceSpring::default(),
            lens: 1.,
            tint: 1.,
            rim_open: 1.,
            rim_close: 1.,
            swell: 0.,
            rise: 0.,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModulesStyle {
    #[default]
    Grouped,
    Separate,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DetailsStyle {
    #[default]
    Slide,
    FromModule,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KnobStyle {
    #[default]
    Solid,
    Lens,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PanelAppearance {
    #[default]
    Follow,
    Dark,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModuleOnStyle {
    #[default]
    Accent,
    White,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrostStyle {
    pub blur: Option<f64>,
    pub spread: Option<f64>,
    pub shade: Option<f64>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ModuleColors {
    pub ink: Option<GlassColor>,
    pub fill: Option<GlassColor>,
    pub fill_pressed: Option<GlassColor>,
    pub chevron: Option<GlassColor>,
    pub track: Option<GlassColor>,
    pub knob: Option<GlassColor>,
    pub knob_shadow: Option<GlassColor>,
    pub on_pressed: Option<GlassColor>,
    pub on_glyph: Option<GlassColor>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DockStyle {
    pub material: DockMaterial,
    pub radius: Option<f64>,
    pub shadow: Option<f64>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComponentStyle {
    pub material: GlassMaterial,
    pub radius: Option<f64>,
    pub shadow: Option<f64>,
    pub presence: Option<PresenceStyle>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControlCenterStyle {
    pub component: ComponentStyle,
    pub modules: ModulesStyle,
    pub module: GlassMaterial,
    pub media: GlassMaterial,
    pub module_radius: Option<f64>,
    pub media_radius: Option<f64>,
    pub frost: FrostStyle,
    pub details: DetailsStyle,
    pub knob: KnobStyle,
    pub appearance: PanelAppearance,
    pub module_on: ModuleOnStyle,
    pub colors_light: ModuleColors,
    pub colors_dark: ModuleColors,
    pub icons_directory: PathBuf,
}
impl std::ops::Deref for ControlCenterStyle {
    type Target = ComponentStyle;
    fn deref(&self) -> &Self::Target {
        &self.component
    }
}
impl std::ops::DerefMut for ControlCenterStyle {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.component
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OsdPosition {
    #[default]
    Top,
    BarItem,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OsdStyle {
    pub component: ComponentStyle,
    pub position: OsdPosition,
}
impl std::ops::Deref for OsdStyle {
    type Target = ComponentStyle;
    fn deref(&self) -> &Self::Target {
        &self.component
    }
}
impl std::ops::DerefMut for OsdStyle {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.component
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellStyle {
    pub dock: DockStyle,
    pub dock_tooltip: ComponentStyle,
    pub menubar_panel: ComponentStyle,
    pub control_center: ControlCenterStyle,
    pub osd: OsdStyle,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    pub style: ShellStyle,
}

type Range = (f64, f64);
const BLUR: Range = (0., 8.);
const REFRACTION: Range = (0., 100.);
const CHROMA: Range = (0., 0.1);
const SATURATION: Range = (0.5, 2.);
const RIM: Range = (0., 1.);
const BEVEL: Range = (2., 40.);
const DEPTH: Range = (0., 64.);
const PROFILE: Range = (1.5, 6.);
const COMPONENT: Range = (0., 1.);
const TEXT_TINT_ALPHA: Range = (0.3, 1.);
fn number(value: &Value, range: Range) -> Option<f64> {
    let Value::Number(number) = value else {
        return None;
    };
    (*number >= range.0 && *number <= range.1).then_some(*number)
}
fn numbers<const COUNT: usize>(value: &Value, range: Range) -> Option<[f64; COUNT]> {
    if let Some(single) = number(value, range) {
        return Some([single; COUNT]);
    }
    let Value::Array(values) = value else {
        return None;
    };
    if values.len() != COUNT {
        return None;
    }
    let mut result = [0.; COUNT];
    for (element, value) in result.iter_mut().zip(values) {
        *element = number(value, range)?;
    }
    Some(result)
}
fn tint_ramp(value: &Value, range: Range) -> Option<TintRamp> {
    let [clear, middle, tinted] = numbers::<3>(value, range)?;
    Some(TintRamp {
        clear,
        middle,
        tinted,
    })
}
fn rim_style(value: &Value) -> Option<RimStyle> {
    match value.as_str("") {
        "line" => Some(RimStyle::Line),
        "reflection" => Some(RimStyle::Reflection),
        _ => None,
    }
}
fn hex_digit(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}
fn color(value: &Value, alpha: Range) -> Option<GlassColor> {
    let mut components = [0., 0., 0., 1.];
    if let Value::String(text) = value {
        let bytes = text.as_bytes();
        if !matches!(bytes.len(), 7 | 9) || bytes[0] != b'#' {
            return None;
        }
        for (component, pair) in components.iter_mut().zip(bytes[1..].chunks_exact(2)) {
            *component = f64::from(hex_digit(pair[0])? * 16 + hex_digit(pair[1])?) / 255.;
        }
    } else {
        if !matches!(value, Value::Array(_)) {
            return None;
        }
        components = numbers::<4>(value, COMPONENT)?;
    }
    let [red, green, blue, alpha_value] = components;
    if !(alpha_value >= alpha.0 && alpha_value <= alpha.1) {
        return None;
    }
    Some(GlassColor {
        red,
        green,
        blue,
        alpha: alpha_value,
    })
}
fn tint_colors(value: &Value) -> Option<[GlassColor; 3]> {
    if let Some(single) = color(value, COMPONENT) {
        return Some([single; 3]);
    }
    let Value::Array(values) = value else {
        return None;
    };
    if values.len() != 3 {
        return None;
    }
    Some([
        color(&values[0], COMPONENT)?,
        color(&values[1], COMPONENT)?,
        color(&values[2], COMPONENT)?,
    ])
}
fn dock_material(role: &Value) -> DockMaterial {
    DockMaterial {
        blur: tint_ramp(&role["blur"], BLUR),
        refraction: tint_ramp(&role["refraction"], REFRACTION),
        chroma: number(&role["chroma"], CHROMA),
        saturation: tint_ramp(&role["saturation"], SATURATION),
        rim: number(&role["rim"], RIM),
        rim_style: rim_style(&role["rim_style"]),
        bevel: number(&role["bevel"], BEVEL),
        depth: number(&role["depth"], DEPTH),
        profile: number(&role["profile"], PROFILE),
        tint_light: tint_colors(&role["tint_light"]),
        tint_dark: tint_colors(&role["tint_dark"]),
    }
}
fn component_material(role: &Value, tint_alpha: Range) -> GlassMaterial {
    GlassMaterial {
        blur: number(&role["blur"], BLUR),
        refraction: number(&role["refraction"], REFRACTION),
        chroma: number(&role["chroma"], CHROMA),
        saturation: number(&role["saturation"], SATURATION),
        rim: number(&role["rim"], RIM),
        rim_style: rim_style(&role["rim_style"]),
        bevel: number(&role["bevel"], BEVEL),
        depth: number(&role["depth"], DEPTH),
        profile: number(&role["profile"], PROFILE),
        tint_light: color(&role["tint_light"], tint_alpha),
        tint_dark: color(&role["tint_dark"], tint_alpha),
    }
}
const DOCK_RADIUS: Range = (0.1, 0.5);
const RADIUS: Range = (4., 32.);
const SHADOW: Range = (0.05, 1.5);
const STIFFNESS: Range = (1., 100.);
const DURATION: Range = (50., 2000.);
const EXPONENT: Range = (0.25, 4.);
const SWELL: Range = (-0.2, 0.2);
const RISE: Range = (-32., 32.);
fn presence_spring(value: &Value) -> Option<PresenceSpring> {
    Some(PresenceSpring {
        stiffness: number(&value["stiffness"], STIFFNESS)?,
        duration: number(&value["duration"], DURATION)?,
    })
}
fn presence(value: &Value) -> Option<PresenceStyle> {
    let open = presence_spring(&value["open"])?;
    let close = presence_spring(&value["close"])?;
    let [rim_open, rim_close] = numbers::<2>(&value["rim"], EXPONENT).unwrap_or([1., 1.]);
    Some(PresenceStyle {
        open,
        close,
        lens: number(&value["lens"], EXPONENT).unwrap_or(1.),
        tint: number(&value["tint"], EXPONENT).unwrap_or(1.),
        rim_open,
        rim_close,
        swell: number(&value["swell"], SWELL).unwrap_or(0.),
        rise: number(&value["rise"], RISE).unwrap_or(0.),
    })
}
const FROST_SPREAD: Range = (0., 240.);
const FROST_SHADE: Range = (0., 0.5);
fn frost(value: &Value) -> FrostStyle {
    FrostStyle {
        blur: number(&value["blur"], BLUR),
        spread: number(&value["spread"], FROST_SPREAD),
        shade: number(&value["shade"], FROST_SHADE),
    }
}
fn module_colors(value: &Value) -> ModuleColors {
    ModuleColors {
        ink: color(&value["ink"], COMPONENT),
        fill: color(&value["fill"], COMPONENT),
        fill_pressed: color(&value["fill_pressed"], COMPONENT),
        chevron: color(&value["chevron"], COMPONENT),
        track: color(&value["track"], COMPONENT),
        knob: color(&value["knob"], COMPONENT),
        knob_shadow: color(&value["knob_shadow"], COMPONENT),
        on_pressed: color(&value["on_pressed"], COMPONENT),
        on_glyph: color(&value["on_glyph"], COMPONENT),
    }
}
fn component(value: &Value, owns_shadow: bool) -> ComponentStyle {
    ComponentStyle {
        material: component_material(&value["material"], TEXT_TINT_ALPHA),
        radius: number(&value["radius"], RADIUS),
        shadow: if owns_shadow {
            number(&value["shadow"], SHADOW)
        } else {
            None
        },
        presence: None,
    }
}
fn shell_style(root: &Value, directory: &Path) -> ShellStyle {
    let dock = &root["dock"];
    let center = &root["controlcenter"];
    let appearance = if center["appearance"].as_str("") == "dark" {
        PanelAppearance::Dark
    } else {
        PanelAppearance::Follow
    };
    let module_tint = if appearance == PanelAppearance::Dark {
        COMPONENT
    } else {
        TEXT_TINT_ALPHA
    };
    let mut center_style = ControlCenterStyle {
        component: component(center, false),
        modules: if center["modules"].as_str("") == "separate" {
            ModulesStyle::Separate
        } else {
            ModulesStyle::Grouped
        },
        module: component_material(&center["module"], module_tint),
        media: component_material(&center["media"], module_tint),
        module_radius: number(&center["module_radius"], RADIUS),
        media_radius: number(&center["media_radius"], RADIUS),
        frost: frost(&center["frost"]),
        details: if center["details"].as_str("") == "from_module" {
            DetailsStyle::FromModule
        } else {
            DetailsStyle::Slide
        },
        knob: if center["knob"].as_str("") == "lens" {
            KnobStyle::Lens
        } else {
            KnobStyle::Solid
        },
        appearance,
        module_on: if center["module_on"].as_str("") == "white" {
            ModuleOnStyle::White
        } else {
            ModuleOnStyle::Accent
        },
        colors_light: module_colors(&center["colors_light"]),
        colors_dark: module_colors(&center["colors_dark"]),
        icons_directory: if center["icons"].as_str("") == "pack" {
            directory.join("icons")
        } else {
            PathBuf::new()
        },
    };
    center_style.presence = presence(&center["presence"]);
    let osd = &root["osd"];
    let mut osd_style = OsdStyle {
        component: component(osd, true),
        position: if osd["position"].as_str("") == "bar_item" {
            OsdPosition::BarItem
        } else {
            OsdPosition::Top
        },
    };
    osd_style.presence = presence(&osd["presence"]);
    ShellStyle {
        dock: DockStyle {
            material: dock_material(&dock["material"]),
            radius: number(&dock["radius"], DOCK_RADIUS),
            shadow: number(&dock["shadow"], SHADOW),
        },
        dock_tooltip: component(&root["dock_tooltip"], false),
        menubar_panel: component(&root["menubar_panel"], false),
        control_center: center_style,
        osd: osd_style,
    }
}
pub fn read_look(id: &str) -> Look {
    if id.is_empty() || id.contains("..") {
        return Look::default();
    }
    // The source concatenates inside the XDG look directory, not an
    // absolute user-supplied path. This relative suffix preserves that.
    read_look_file(paths::data_home().join(format!("cutefish/looks/{id}/look.json")))
}
pub fn read_look_file(path: impl AsRef<Path>) -> Look {
    let path = path.as_ref();
    let Ok(text) = fs::read_to_string(path) else {
        return Look::default();
    };
    let Some(root) = Value::parse(&text) else {
        return Look::default();
    };
    let directory = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Look {
        style: shell_style(&root, directory),
    }
}
