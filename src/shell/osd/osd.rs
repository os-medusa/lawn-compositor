// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source Osd's service and presentation state. Source controls are supplied
// by the real embedded host, with their measured geometry; no new renderer.
use super::{level_track::LevelTrack, osd_levels::OsdLevels};
use crate::{
    core::look::{ModulesStyle, OsdPosition, ShellStyle},
    ipc::local_dispatch::{LocalEndpoint, LocalProxy},
    shell::{
        glass_presence::{GlassPresence, GlassPresenceAnimator},
        shell_data::shell_data_file,
    },
};
use lawn_toolkit::{
    base::{
        dbus::{Connection, Object},
        event_loop::EventLoop,
        geometry::{Point, Rect, Size},
        i18n::tr,
        signal::{Signal, Subscription},
        timer::Timer,
    },
    ui::{frame_client::FrameClients, geometry::RectF},
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};
pub const WIDTH: i32 = 280;
pub const TRACK_HEIGHT: i32 = 22;
pub const PADDING: i32 = 16;
pub const HEIGHT: i32 = 54;
pub const TOP_MARGIN: i32 = 6;
pub const RADIUS: f64 = 18.;
pub const MODULE_WIDTH: i32 = 292;
pub const VOLUME_STEPS: i32 = 25;
pub const BRIGHTNESS_STEPS: i32 = 16;
pub const KNOB_FADE: Duration = Duration::from_millis(150);
pub const HIDE_DELAY: Duration = Duration::from_millis(1500);
pub const SETTLE: Duration = Duration::from_millis(500);
const VOLUME_STEP: f64 = 1. / VOLUME_STEPS as f64;
const BRIGHTNESS_STEP: f64 = 100. / BRIGHTNESS_STEPS as f64;
pub const SERVICE: &str = "org.cutefish.Osd";
pub const PATH: &str = "/Osd";
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Volume,
    Microphone,
    Brightness,
    KeyboardBrightness,
    KeyboardLayout,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Volume,
    Display,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Sound,
    ControlCenter,
    KeyboardLayout,
}
pub trait BarItems {
    fn bar_geometry(&self) -> Option<Rect>;
    fn level_anchor(&self, item: Item) -> Option<Rect>;
    fn show_level(&self, item: Option<Item>);
    fn shows_level_controls(&self, level: Level) -> bool;
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Output {
    pub screen: Rect,
    pub work_area: Rect,
    pub bar_covered: bool,
}
#[derive(Default)]
struct Pending {
    volume: Option<f64>,
    muted: Option<bool>,
    microphone_muted: Option<bool>,
    brightness: Option<f64>,
    keyboard: Option<i32>,
}
pub struct Osd {
    this: Weak<Self>,
    kind: Cell<Kind>,
    levels: Rc<dyn OsdLevels>,
    pending: RefCell<Pending>,
    shown: Cell<bool>,
    hung: Cell<bool>,
    separate: Cell<bool>,
    module_height: Cell<i32>,
    style: RefCell<ShellStyle>,
    pub track: Rc<LevelTrack>,
    frames: FrameClients,
    presence: Rc<GlassPresenceAnimator>,
    bar: RefCell<Option<Weak<dyn BarItems>>>,
    output: Cell<Option<Output>>,
    hovered: Cell<bool>,
    pressed: Cell<bool>,
    last_layout: RefCell<String>,
    layout_label: RefCell<String>,
    hide_timer: Rc<Timer>,
    settle_timer: Rc<Timer>,
    bus: Option<Connection>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    object: RefCell<Option<Object<Wire>>>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub changed: Signal<()>,
}
struct Wire {
    local: LocalProxy<Osd>,
}
#[zbus::interface(name = "org.cutefish.Osd")]
impl Wire {
    #[zbus(name = "volumeDown")]
    async fn volume_down(&self) -> zbus::fdo::Result<()> {
        self.local
            .call(|s| s.volume_down())
            .await
            .ok_or_else(missing)
    }
    #[zbus(name = "volumeUp")]
    async fn volume_up(&self) -> zbus::fdo::Result<()> {
        self.local.call(|s| s.volume_up()).await.ok_or_else(missing)
    }
    #[zbus(name = "toggleMute")]
    async fn toggle_mute(&self) -> zbus::fdo::Result<()> {
        self.local
            .call(|s| s.toggle_mute())
            .await
            .ok_or_else(missing)
    }
    #[zbus(name = "toggleMicrophoneMute")]
    async fn toggle_microphone_mute(&self) -> zbus::fdo::Result<()> {
        self.local
            .call(|s| s.toggle_microphone_mute())
            .await
            .ok_or_else(missing)
    }
    #[zbus(name = "brightnessDown")]
    async fn brightness_down(&self) -> zbus::fdo::Result<()> {
        self.local
            .call(|s| s.brightness_down())
            .await
            .ok_or_else(missing)
    }
    #[zbus(name = "brightnessUp")]
    async fn brightness_up(&self) -> zbus::fdo::Result<()> {
        self.local
            .call(|s| s.brightness_up())
            .await
            .ok_or_else(missing)
    }
    #[zbus(name = "keyboardBrightnessDown")]
    async fn keyboard_brightness_down(&self) -> zbus::fdo::Result<()> {
        self.local
            .call(|s| s.keyboard_brightness_down())
            .await
            .ok_or_else(missing)
    }
    #[zbus(name = "keyboardBrightnessUp")]
    async fn keyboard_brightness_up(&self) -> zbus::fdo::Result<()> {
        self.local
            .call(|s| s.keyboard_brightness_up())
            .await
            .ok_or_else(missing)
    }
}
fn missing() -> zbus::fdo::Error {
    zbus::fdo::Error::Failed("OSD no longer available".into())
}
impl Osd {
    pub fn new(
        ev: &Rc<EventLoop>,
        bus: Option<Connection>,
        levels: Rc<dyn OsdLevels>,
        style: ShellStyle,
        frames: FrameClients,
        module_height: i32,
    ) -> std::io::Result<Rc<Self>> {
        // The source animator is constructed with core/mainLoop. Keep the
        // callback weak, as no animation may outlive the view.
        let slot = Rc::new(RefCell::new(Weak::<Self>::new()));
        let callback = slot.clone();
        let presence = GlassPresenceAnimator::new(move || {
            if let Some(s) = callback.borrow().upgrade() {
                s.changed.emit(());
            }
        })?;
        let hung = style.osd.position == OsdPosition::BarItem;
        let separate = hung && style.control_center.modules == ModulesStyle::Separate;
        let s = Rc::new_cyclic(|w| Self {
            this: w.clone(),
            kind: Default::default(),
            levels: levels.clone(),
            pending: Default::default(),
            shown: Default::default(),
            hung: Cell::new(hung),
            separate: Cell::new(separate),
            module_height: Cell::new(module_height),
            style: RefCell::new(style),
            track: LevelTrack::new(Some(&frames)),
            frames,
            presence,
            bar: Default::default(),
            output: Default::default(),
            hovered: Default::default(),
            pressed: Default::default(),
            last_layout: Default::default(),
            layout_label: Default::default(),
            hide_timer: Timer::new(ev),
            settle_timer: Timer::new(ev),
            bus,
            endpoint: Default::default(),
            object: Default::default(),
            subscriptions: Default::default(),
            changed: Default::default(),
        });
        *slot.borrow_mut() = s.this.clone();
        *s.endpoint.borrow_mut() = Some(LocalEndpoint::register(&s, ev));
        s.hide_timer.set_single_shot(true);
        s.hide_timer.set_interval(HIDE_DELAY);
        let w = s.this.clone();
        s.hide_timer.on_timeout(move |_| {
            if let Some(s) = w.upgrade() {
                s.hide();
            }
        });
        s.settle_timer.set_single_shot(true);
        s.settle_timer.set_interval(SETTLE);
        let w = s.this.clone();
        s.settle_timer.on_timeout(move |_| {
            if let Some(s) = w.upgrade() {
                s.pending.replace(Pending::default());
                s.update();
            }
        });
        let w = s.this.clone();
        s.subscriptions
            .borrow_mut()
            .push(levels.changed().connect(move |()| {
                if let Some(s) = w.upgrade() {
                    s.update();
                }
            }));
        let w = s.this.clone();
        s.subscriptions
            .borrow_mut()
            .push(levels.keyboard_changed_by_firmware().connect(move |()| {
                if let Some(s) = w.upgrade() {
                    s.present(Kind::KeyboardBrightness);
                }
            }));
        s.update();
        Ok(s)
    }
    pub fn register_service(&self) -> bool {
        if self.object.borrow().is_some() {
            return true;
        }
        let Some(bus) = &self.bus else {
            return false;
        };
        let wire = Wire {
            local: self.endpoint.borrow().as_ref().unwrap().proxy(),
        };
        let Ok(object) = async_io::block_on(Object::publish(bus, PATH, wire)) else {
            return false;
        };
        if !async_io::block_on(bus.request_name(SERVICE)).unwrap_or(false) {
            let _ = async_io::block_on(object.unpublish());
            return false;
        }
        self.object.replace(Some(object));
        true
    }
    pub fn kind(&self) -> Kind {
        self.kind.get()
    }
    pub fn is_shown(&self) -> bool {
        self.shown.get()
    }
    pub fn is_closing(&self) -> bool {
        self.presence.is_hiding()
    }
    pub fn hangs_from_bar(&self) -> bool {
        self.hung.get()
    }
    pub fn separate(&self) -> bool {
        self.separate.get()
    }
    pub fn style(&self) -> ShellStyle {
        self.style.borrow().clone()
    }
    pub fn presence(&self) -> GlassPresence {
        if self.style.borrow().osd.presence.is_some() {
            self.presence.state()
        } else {
            GlassPresence::default()
        }
    }
    pub fn accepts_input(&self) -> bool {
        self.hung.get() && self.kind() != Kind::KeyboardLayout && !self.is_closing()
    }
    pub fn layout_label(&self) -> String {
        self.layout_label.borrow().clone()
    }
    pub fn follow_keyboard_layout(&self, active: &str) {
        self.last_layout.replace(active.into());
    }
    pub fn keyboard_layout_changed(&self, active: &str) {
        if *self.last_layout.borrow() != active {
            self.last_layout.replace(active.into());
            self.layout_label
                .replace(lawn_toolkit::base::strings::to_upper(active));
            self.present(Kind::KeyboardLayout);
        }
    }
    pub fn slider_enabled(&self) -> bool {
        self.kind() != Kind::Microphone
    }
    pub fn style_changed(&self, style: ShellStyle) {
        let hung = style.osd.position == OsdPosition::BarItem;
        if hung != self.hung.get() {
            self.cut();
            self.hung.set(hung);
        }
        self.separate
            .set(hung && style.control_center.modules == ModulesStyle::Separate);
        self.style.replace(style);
        self.update();
    }
    pub fn set_module_height(&self, h: i32) {
        if self.module_height.replace(h) != h {
            self.changed.emit(());
        }
    }
    pub fn set_output(&self, output: Option<Output>) {
        if self.output.replace(output) != output && self.shown.get() {
            self.changed.emit(());
        }
    }
    fn bar(&self) -> Option<Rc<dyn BarItems>> {
        self.bar.borrow().as_ref()?.upgrade()
    }
    pub fn set_bar_items(&self, items: Option<&Rc<dyn BarItems>>) {
        let prev = self.bar();
        if match (&prev, items) {
            (None, None) => self.bar.borrow().is_none(),
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            _ => false,
        } {
            return;
        }
        if let Some(items) = items {
            if self.hung.get()
                && self.shown.get()
                && let Some(prev) = prev
            {
                prev.show_level(None);
            }
            self.bar.replace(Some(Rc::downgrade(items)));
            if self.hung.get() && self.shown.get() {
                self.present(self.kind());
            }
        } else {
            self.bar.take();
            if self.hung.get() {
                self.cut();
            }
        }
    }
    pub fn level_of(kind: Kind) -> Option<Level> {
        match kind {
            Kind::Volume => Some(Level::Volume),
            Kind::Brightness => Some(Level::Display),
            _ => None,
        }
    }
    pub fn item(&self) -> Option<Item> {
        let bar = self
            .bar()
            .filter(|_| !self.output.get().is_some_and(|o| o.bar_covered))?;
        if self.kind() == Kind::KeyboardLayout {
            return bar
                .level_anchor(Item::KeyboardLayout)
                .map(|_| Item::KeyboardLayout);
        }
        if self.kind() == Kind::Volume && bar.level_anchor(Item::Sound).is_some() {
            return Some(Item::Sound);
        }
        bar.level_anchor(Item::ControlCenter)
            .map(|_| Item::ControlCenter)
    }
    fn light(&self) {
        if self.hung.get()
            && let Some(bar) = self.bar()
        {
            bar.show_level(self.item());
        }
    }
    pub fn size(&self) -> Size {
        if self.hung.get() {
            Size::new(
                MODULE_WIDTH,
                if self.separate.get() {
                    64
                } else {
                    self.module_height.get()
                },
            )
        } else {
            Size::new(WIDTH, HEIGHT)
        }
    }
    pub fn geometry(&self) -> Rect {
        let size = self.size();
        let Some(output) = self.output.get() else {
            return Rect::from_origin_size(Point::default(), size);
        };
        let center = |area: Rect, y: i32| {
            Rect::from_origin_size(
                Point::new(
                    (f64::from(area.x()) + (f64::from(area.width()) - f64::from(size.width)) / 2.)
                        .round() as i32,
                    y,
                ),
                size,
            )
        };
        let area = output.work_area;
        if !self.hung.get() {
            return center(area, area.y() + TOP_MARGIN);
        }
        let bar = self.bar();
        let geometry = bar.as_ref().and_then(|b| b.bar_geometry());
        if output.bar_covered {
            return center(
                output.screen,
                output.screen.y()
                    + geometry
                        .map(|r| r.height())
                        .unwrap_or(area.y() - output.screen.y())
                    + TOP_MARGIN,
            );
        }
        let Some(anchor) = self
            .item()
            .and_then(|item| bar.as_ref()?.level_anchor(item))
        else {
            return center(area, area.y() + TOP_MARGIN);
        };
        let origin = geometry.map(Rect::top_left).unwrap_or_default();
        let centre = f64::from(origin.x + anchor.x()) + f64::from(anchor.width()) / 2.;
        let x = (centre - f64::from(size.width) / 2.).round() as i32;
        let min = area.x() + 6;
        let max = (area.right() - size.width - 6).max(min);
        Rect::from_origin_size(
            Point::new(
                x.clamp(min, max),
                origin.y + anchor.y() + anchor.height() + TOP_MARGIN,
            ),
            size,
        )
    }
    fn settle(&self) {
        let _ = self.settle_timer.start();
    }
    pub fn volume(&self) -> f64 {
        self.pending.borrow().volume.unwrap_or_else(|| {
            if self.levels.has_sink() {
                self.levels.volume()
            } else {
                0.
            }
        })
    }
    pub fn muted(&self) -> bool {
        self.pending
            .borrow()
            .muted
            .unwrap_or_else(|| self.levels.has_sink() && self.levels.muted())
    }
    pub fn microphone_muted(&self) -> bool {
        self.pending
            .borrow()
            .microphone_muted
            .unwrap_or_else(|| self.levels.has_microphone() && self.levels.microphone_muted())
    }
    pub fn brightness(&self) -> f64 {
        self.pending
            .borrow()
            .brightness
            .unwrap_or_else(|| f64::from(self.levels.brightness()))
    }
    pub fn keyboard_brightness(&self) -> i32 {
        self.pending
            .borrow()
            .keyboard
            .unwrap_or_else(|| self.levels.keyboard_brightness())
    }
    pub fn volume_up(&self) {
        if !self.levels.has_sink() {
            return;
        }
        if self.muted() {
            self.pending.borrow_mut().muted = Some(false);
            self.levels.set_muted(false);
        }
        let current = self.volume();
        let value = current.max(
            ((current / VOLUME_STEP).round() + 1.)
                .mul_add(VOLUME_STEP, 0.)
                .min(1.),
        );
        self.pending.borrow_mut().volume = Some(value);
        self.settle();
        self.levels.set_volume(value);
        self.present(Kind::Volume);
    }
    pub fn volume_down(&self) {
        if !self.levels.has_sink() {
            return;
        }
        if !self.muted() {
            let value = (((self.volume() / VOLUME_STEP).round() - 1.) * VOLUME_STEP).max(0.);
            self.pending.borrow_mut().volume = Some(value);
            self.settle();
            self.levels.set_volume(value);
            if value == 0. {
                self.pending.borrow_mut().muted = Some(true);
                self.levels.set_muted(true);
            }
        }
        self.present(Kind::Volume);
    }
    pub fn toggle_mute(&self) {
        if !self.levels.has_sink() {
            return;
        }
        let v = !self.muted();
        self.pending.borrow_mut().muted = Some(v);
        self.settle();
        self.levels.set_muted(v);
        self.present(Kind::Volume);
    }
    pub fn toggle_microphone_mute(&self) {
        if !self.levels.has_microphone() {
            return;
        }
        let v = !self.microphone_muted();
        self.pending.borrow_mut().microphone_muted = Some(v);
        self.settle();
        self.levels.set_microphone_muted(v);
        self.present(Kind::Microphone);
    }
    fn step_brightness(&self, steps: i32) {
        if !self.levels.brightness_enabled() {
            return;
        }
        let value = (((self.brightness() / BRIGHTNESS_STEP).round() + f64::from(steps))
            * BRIGHTNESS_STEP)
            .round()
            .clamp(0., 100.) as i32;
        self.pending.borrow_mut().brightness = Some(f64::from(value));
        self.settle();
        self.levels.set_brightness(value);
        self.present(Kind::Brightness);
    }
    pub fn brightness_up(&self) {
        self.step_brightness(1)
    }
    pub fn brightness_down(&self) {
        self.step_brightness(-1)
    }
    fn keyboard_step(&self) -> i32 {
        ((f64::from(self.levels.keyboard_maximum()) / 10.).round() as i32).max(1)
    }
    fn step_keyboard(&self, steps: i32) {
        let max = self.levels.keyboard_maximum();
        if max <= 0 {
            return;
        }
        let step = self.keyboard_step();
        let index =
            (f64::from(self.keyboard_brightness()) / f64::from(step)).round() as i32 + steps;
        let value = (index.saturating_mul(step)).clamp(0, max);
        self.pending.borrow_mut().keyboard = Some(value);
        self.settle();
        self.levels.set_keyboard_brightness(value);
        self.present(Kind::KeyboardBrightness);
    }
    pub fn keyboard_brightness_up(&self) {
        self.step_keyboard(1)
    }
    pub fn keyboard_brightness_down(&self) {
        self.step_keyboard(-1)
    }
    pub fn moved(&self, fraction: f64) {
        match self.kind() {
            Kind::Volume => {
                self.pending.borrow_mut().volume = Some(fraction);
                self.levels.set_volume(fraction);
                let v = fraction <= 0.;
                if self.muted() != v {
                    self.pending.borrow_mut().muted = Some(v);
                    self.levels.set_muted(v);
                }
            }
            Kind::Brightness => {
                let v = (fraction * 100.).round();
                self.pending.borrow_mut().brightness = Some(v);
                self.levels.set_brightness(v as i32);
            }
            Kind::KeyboardBrightness => {
                let v = (fraction * f64::from(self.levels.keyboard_maximum())).round() as i32;
                self.pending.borrow_mut().keyboard = Some(v);
                self.levels.set_keyboard_brightness(v);
            }
            _ => return,
        }
        self.settle();
        self.update();
    }
    pub fn position(&self) -> f64 {
        match self.kind() {
            Kind::Brightness => (self.brightness() / 100.).clamp(0., 1.),
            Kind::KeyboardBrightness => {
                let max = self.levels.keyboard_maximum();
                if max > 0 {
                    f64::from(self.keyboard_brightness()) / f64::from(max)
                } else {
                    0.
                }
            }
            Kind::KeyboardLayout => 0.,
            Kind::Microphone => {
                if !self.levels.has_microphone() || self.microphone_muted() {
                    0.
                } else {
                    self.levels.microphone_volume().clamp(0., 1.)
                }
            }
            Kind::Volume => {
                if self.muted() {
                    0.
                } else {
                    self.volume().clamp(0., 1.)
                }
            }
        }
    }
    pub fn icon_name(&self) -> &'static str {
        match self.kind() {
            Kind::KeyboardLayout => "",
            Kind::Brightness => "brightness.svg",
            Kind::KeyboardBrightness => "keyboard-brightness.svg",
            Kind::Microphone => {
                if self.microphone_muted() {
                    "microphone-muted.svg"
                } else {
                    "microphone.svg"
                }
            }
            Kind::Volume => {
                let percent = self.volume() * 100.;
                if self.muted() || percent <= 0. {
                    "audio-volume-muted-symbolic.svg"
                } else if percent <= 25. {
                    "audio-volume-low-symbolic.svg"
                } else if percent <= 75. {
                    "audio-volume-medium-symbolic.svg"
                } else {
                    "audio-volume-high-symbolic.svg"
                }
            }
        }
    }
    pub fn module_title(&self) -> String {
        match self.kind() {
            Kind::KeyboardLayout => String::new(),
            Kind::Microphone => tr("Microphone"),
            Kind::Brightness => tr("Display"),
            Kind::KeyboardBrightness => tr("Keyboard Brightness"),
            Kind::Volume => {
                let out = if self.separate.get() {
                    self.levels.sink_name()
                } else {
                    String::new()
                };
                if out.is_empty() { tr("Sound") } else { out }
            }
        }
    }
    pub fn steps(&self) -> i32 {
        match self.kind() {
            Kind::Volume => VOLUME_STEPS,
            Kind::Brightness => BRIGHTNESS_STEPS,
            Kind::KeyboardBrightness => {
                let max = self.levels.keyboard_maximum();
                if max > 0 {
                    let step = self.keyboard_step();
                    (max + step - 1) / step
                } else {
                    0
                }
            }
            _ => 0,
        }
    }
    pub fn step_position(&self, i: i32) -> f64 {
        if self.kind() == Kind::KeyboardBrightness {
            let max = self.levels.keyboard_maximum();
            if max > 0 {
                f64::from(i.saturating_mul(self.keyboard_step()).min(max)) / f64::from(max)
            } else {
                0.
            }
        } else {
            let n = self.steps();
            if n > 0 {
                f64::from(i) / f64::from(n)
            } else {
                0.
            }
        }
    }
    pub fn dot_rects(&self, slider: RectF, scale: f64, line: bool) -> Vec<RectF> {
        let steps = self.steps();
        if steps <= 0 {
            return vec![];
        }
        let inset = if line { 2. } else { slider.height / 2. };
        let snap = |v: f64| (v * scale).round() / scale;
        let y = snap(if line {
            slider.y + slider.height / 2. + 2. + 4.
        } else {
            slider.y + slider.height + 4.
        });
        (0..=steps)
            .map(|i| RectF {
                x: snap(
                    slider.x + inset + (slider.width - 2. * inset) * self.step_position(i) - 1.,
                ),
                y,
                width: 2.,
                height: 2.,
            })
            .collect()
    }
    fn update(&self) {
        if self.kind() != Kind::KeyboardLayout && !self.hung.get() {
            self.track.set_animated(self.shown.get());
            self.track.set_position(self.position());
            let icon = self.icon_name();
            self.track.set_icon(if icon.is_empty() {
                String::new()
            } else {
                shell_data_file(icon).to_string_lossy().into_owned()
            });
        }
        self.changed.emit(());
    }
    fn hold_open(&self) {
        if !self.hung.get() || self.kind() == Kind::KeyboardLayout {
            return;
        }
        if self.hovered.get() || self.pressed.get() {
            self.hide_timer.stop();
        } else if self.shown.get() && !self.is_closing() {
            let _ = self.hide_timer.start();
        }
    }
    pub fn set_hovered(&self, v: bool) {
        self.hovered.set(v);
        self.hold_open();
    }
    pub fn set_slider_pressed(&self, v: bool) {
        self.pressed.set(v);
        self.hold_open();
    }
    pub fn present(&self, kind: Kind) {
        if self.hung.get()
            && Self::level_of(kind)
                .is_some_and(|level| self.bar().is_some_and(|b| b.shows_level_controls(level)))
        {
            self.dismiss();
            return;
        }
        let previous = self.kind.replace(kind);
        if (previous == Kind::KeyboardLayout) != (kind == Kind::KeyboardLayout) {
            self.pressed.set(false);
        }
        self.update();
        self.light();
        let presence = self.style.borrow().osd.presence.clone();
        if presence.is_none() {
            self.presence.set_whole();
        } else if !self.shown.get() {
            self.presence.set_none();
        }
        self.shown.set(true);
        if let Some(presence) = presence {
            self.presence.show(&self.frames, presence.open);
        }
        let _ = self.hide_timer.start();
        self.hold_open();
        self.changed.emit(());
    }
    pub fn dismiss(&self) {
        if self.hung.get() && self.shown.get() {
            self.hide();
        }
    }
    fn hide(&self) {
        self.hide_timer.stop();
        if self.hung.get() {
            if let Some(b) = self.bar() {
                b.show_level(None);
            }
            self.pressed.set(false);
        }
        let presence = self.style.borrow().osd.presence.clone();
        if let Some(p) = presence.filter(|_| self.shown.get()) {
            let w = self.this.clone();
            self.presence.hide(
                &self.frames,
                p.close,
                Some(Box::new(move || {
                    if let Some(s) = w.upgrade() {
                        s.shown.set(false);
                        s.changed.emit(());
                    }
                })),
            );
        } else {
            self.shown.set(false);
        }
        self.changed.emit(());
    }
    fn cut(&self) {
        if self.hung.get()
            && let Some(b) = self.bar()
        {
            b.show_level(None);
        }
        self.shown.set(false);
        self.pressed.set(false);
        self.hide_timer.stop();
        self.changed.emit(());
    }
}
impl Drop for Osd {
    fn drop(&mut self) {
        if let Some(object) = self.object.get_mut().take() {
            if let Some(bus) = &self.bus {
                let _ = async_io::block_on(bus.release_name(SERVICE));
            }
            let _ = async_io::block_on(object.unpublish());
        }
    }
}
