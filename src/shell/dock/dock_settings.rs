// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::{
    core::main_loop::main_loop,
    scene::animation_types::MinimizeEffect,
    shell::common::file_thread::{run_on_file_thread, write_settings},
};
use lawn_toolkit::base::{settings::Settings, signal::Signal, thread_pool::Job, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    io,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};
pub const BASE_ICON_SIZE: i32 = 54;
pub const LARGEST_MAGNIFIED_ICON_SIZE: i32 = 128;
const SIZE_SAVE_DELAY: Duration = Duration::from_millis(300);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Bottom,
    Right,
    Unknown(i32),
}
impl Direction {
    pub fn from_int(v: i32) -> Self {
        match v {
            0 => Self::Left,
            1 => Self::Bottom,
            2 => Self::Right,
            _ => Self::Unknown(v),
        }
    }
    pub fn as_int(self) -> i32 {
        match self {
            Self::Left => 0,
            Self::Bottom => 1,
            Self::Right => 2,
            Self::Unknown(v) => v,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    AlwaysShow,
    AlwaysHide,
    IntellHide,
    Unknown(i32),
}
impl Visibility {
    pub fn from_int(v: i32) -> Self {
        match v {
            0 => Self::AlwaysShow,
            1 => Self::AlwaysHide,
            2 => Self::IntellHide,
            _ => Self::Unknown(v),
        }
    }
    pub fn as_int(self) -> i32 {
        match self {
            Self::AlwaysShow => 0,
            Self::AlwaysHide => 1,
            Self::IntellHide => 2,
            Self::Unknown(v) => v,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum Style {
    Floating = 0,
    Docked = 1,
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct Values {
    icon_size: i32,
    direction: Direction,
    visibility: Visibility,
    style: Style,
    edge_margins: i32,
    glass_tint: f64,
    minimized_area: bool,
    minimize_effect: MinimizeEffect,
    magnified_icon_size: i32,
}
impl Default for Values {
    fn default() -> Self {
        Self {
            icon_size: BASE_ICON_SIZE,
            direction: Direction::Bottom,
            visibility: Visibility::AlwaysShow,
            style: Style::Floating,
            edge_margins: 10,
            glass_tint: 0.5,
            minimized_area: true,
            minimize_effect: MinimizeEffect::Scale,
            magnified_icon_size: 0,
        }
    }
}
fn load(path: &Path) -> Values {
    let mut s = Settings::new(path);
    for (key, value) in [
        ("Dock/IconSize", 54),
        ("Dock/Direction", 1),
        ("Dock/Visibility", 0),
        ("Dock/Style", 0),
        ("Dock/EdgeMargins", 10),
        ("Dock/MinimizeEffect", 0),
        ("Dock/MagnifiedIconSize", 0),
    ] {
        if !s.contains(key) {
            s.set_int(key, value);
        }
    }
    if !s.contains("Dock/GlassTint") {
        s.set_double("Dock/GlassTint", 0.5);
    }
    if !s.contains("Dock/MinimizedArea") {
        s.set_bool("Dock/MinimizedArea", true);
    }
    let _ = s.sync();
    Values {
        icon_size: s.int_value("Dock/IconSize", 54) as i32,
        direction: Direction::from_int(s.int_value("Dock/Direction", 1) as i32),
        visibility: Visibility::from_int(s.int_value("Dock/Visibility", 0) as i32),
        style: if s.int_value("Dock/Style", 0) == 1 {
            Style::Docked
        } else {
            Style::Floating
        },
        edge_margins: s.int_value("Dock/EdgeMargins", 10) as i32,
        glass_tint: s.double_value("Dock/GlassTint", 0.5).clamp(0., 1.),
        minimized_area: s.bool_value("Dock/MinimizedArea", true),
        minimize_effect: MinimizeEffect::from_int(s.int_value("Dock/MinimizeEffect", 0) as i32),
        magnified_icon_size: s
            .int_value("Dock/MagnifiedIconSize", 0)
            .clamp(0, i64::from(LARGEST_MAGNIFIED_ICON_SIZE)) as i32,
    }
}
pub struct DockSettings {
    path: PathBuf,
    values: Cell<Values>,
    ready: Cell<bool>,
    load_job: RefCell<Option<Job>>,
    icon_size_save: Rc<Timer>,
    magnified_size_save: Rc<Timer>,
    pub ready_signal: Signal<()>,
    pub icon_size_changed: Signal<()>,
    pub direction_changed: Signal<()>,
    pub visibility_changed: Signal<()>,
    pub style_changed: Signal<()>,
    pub glass_tint_changed: Signal<()>,
    pub minimized_area_changed: Signal<()>,
    pub minimize_effect_changed: Signal<()>,
    pub magnified_icon_size_changed: Signal<()>,
}
impl DockSettings {
    pub fn new(path: PathBuf) -> io::Result<Rc<Self>> {
        let loop_ = main_loop().ok_or(io::ErrorKind::NotConnected)?;
        let this = Rc::new(Self {
            path: path.clone(),
            values: Cell::default(),
            ready: Cell::new(false),
            load_job: RefCell::default(),
            icon_size_save: Timer::new(&loop_),
            magnified_size_save: Timer::new(&loop_),
            ready_signal: Signal::default(),
            icon_size_changed: Signal::default(),
            direction_changed: Signal::default(),
            visibility_changed: Signal::default(),
            style_changed: Signal::default(),
            glass_tint_changed: Signal::default(),
            minimized_area_changed: Signal::default(),
            minimize_effect_changed: Signal::default(),
            magnified_icon_size_changed: Signal::default(),
        });
        this.icon_size_save.set_single_shot(true);
        this.magnified_size_save.set_single_shot(true);
        let weak = Rc::downgrade(&this);
        this.icon_size_save.on_timeout(move |_| {
            if let Some(s) = weak.upgrade() {
                s.write_int("Dock/IconSize", s.icon_size());
            }
        });
        let weak = Rc::downgrade(&this);
        this.magnified_size_save.on_timeout(move |_| {
            if let Some(s) = weak.upgrade() {
                s.write_int("Dock/MagnifiedIconSize", s.magnified_icon_size());
            }
        });
        let weak = Rc::downgrade(&this);
        let job = run_on_file_thread(
            &loop_,
            move || load(&path),
            move |values| {
                let Some(s) = weak.upgrade() else {
                    return;
                };
                let old = s.values.replace(values);
                s.ready.set(true);
                s.ready_signal.emit(());
                for (changed, signal) in [
                    (old.icon_size != values.icon_size, &s.icon_size_changed),
                    (old.direction != values.direction, &s.direction_changed),
                    (old.visibility != values.visibility, &s.visibility_changed),
                    (old.style != values.style, &s.style_changed),
                    (old.glass_tint != values.glass_tint, &s.glass_tint_changed),
                    (
                        old.minimized_area != values.minimized_area,
                        &s.minimized_area_changed,
                    ),
                    (
                        old.minimize_effect != values.minimize_effect,
                        &s.minimize_effect_changed,
                    ),
                    (
                        old.magnified_icon_size != values.magnified_icon_size,
                        &s.magnified_icon_size_changed,
                    ),
                ] {
                    if changed {
                        signal.emit(());
                    }
                }
            },
        );
        this.load_job.replace(Some(job));
        Ok(this)
    }
    pub fn is_ready(&self) -> bool {
        self.ready.get()
    }
    pub fn icon_size(&self) -> i32 {
        self.values.get().icon_size
    }
    pub fn direction(&self) -> Direction {
        self.values.get().direction
    }
    pub fn visibility(&self) -> Visibility {
        self.values.get().visibility
    }
    pub fn style(&self) -> Style {
        self.values.get().style
    }
    pub fn edge_margins(&self) -> i32 {
        self.values.get().edge_margins
    }
    pub fn glass_tint(&self) -> f64 {
        self.values.get().glass_tint
    }
    pub fn minimized_area(&self) -> bool {
        self.values.get().minimized_area
    }
    pub fn minimize_effect(&self) -> MinimizeEffect {
        self.values.get().minimize_effect
    }
    pub fn magnified_icon_size(&self) -> i32 {
        self.values.get().magnified_icon_size
    }
    pub fn magnification(&self) -> bool {
        self.magnified_icon_size() > 0
    }
    fn write_int(&self, key: &'static str, value: i32) {
        write_settings(self.path.clone(), move |s| s.set_int(key, value));
    }
    pub fn set_icon_size(&self, value: i32) {
        let mut v = self.values.get();
        if v.icon_size == value {
            return;
        }
        v.icon_size = value;
        self.values.set(v);
        let _ = self.icon_size_save.start_with(SIZE_SAVE_DELAY);
        self.icon_size_changed.emit(());
    }
    pub fn set_direction(&self, value: Direction) {
        let mut v = self.values.get();
        if v.direction == value {
            return;
        }
        v.direction = value;
        self.values.set(v);
        self.write_int("Dock/Direction", value.as_int());
        self.direction_changed.emit(());
    }
    pub fn set_visibility(&self, value: Visibility) {
        let mut v = self.values.get();
        if v.visibility == value {
            return;
        }
        v.visibility = value;
        self.values.set(v);
        self.write_int("Dock/Visibility", value.as_int());
        self.visibility_changed.emit(());
    }
    pub fn set_style(&self, value: Style) {
        let mut v = self.values.get();
        if v.style == value {
            return;
        }
        v.style = value;
        self.values.set(v);
        self.write_int("Dock/Style", value as i32);
        self.style_changed.emit(());
    }
    pub fn set_glass_tint(&self, value: f64) {
        let value = if value.is_finite() {
            value.clamp(0., 1.)
        } else {
            0.5
        };
        let mut v = self.values.get();
        if (v.glass_tint - value).abs() < 1e-12 {
            return;
        }
        v.glass_tint = value;
        self.values.set(v);
        write_settings(self.path.clone(), move |s| {
            s.set_double("Dock/GlassTint", value)
        });
        self.glass_tint_changed.emit(());
    }
    pub fn set_minimized_area(&self, value: bool) {
        let mut v = self.values.get();
        if v.minimized_area == value {
            return;
        }
        v.minimized_area = value;
        self.values.set(v);
        write_settings(self.path.clone(), move |s| {
            s.set_bool("Dock/MinimizedArea", value)
        });
        self.minimized_area_changed.emit(());
    }
    pub fn set_minimize_effect(&self, value: MinimizeEffect) {
        let mut v = self.values.get();
        if v.minimize_effect == value {
            return;
        }
        v.minimize_effect = value;
        self.values.set(v);
        self.write_int("Dock/MinimizeEffect", value as i32);
        self.minimize_effect_changed.emit(());
    }
    pub fn set_magnified_icon_size(&self, value: i32) {
        let value = value.clamp(0, LARGEST_MAGNIFIED_ICON_SIZE);
        let mut v = self.values.get();
        if v.magnified_icon_size == value {
            return;
        }
        v.magnified_icon_size = value;
        self.values.set(v);
        let _ = self.magnified_size_save.start_with(SIZE_SAVE_DELAY);
        self.magnified_icon_size_changed.emit(());
    }
}
