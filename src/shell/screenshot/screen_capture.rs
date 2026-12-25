// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::capture_settings::CaptureSettings;
use lawn_toolkit::{
    base::geometry::{Point, Rect, RectF, Size, round_to_int},
    ui::{
        bitmap::{Bitmap, Format},
        bitmap_painter::BitmapPainter,
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Kind {
    #[default]
    Image,
    Video,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Source {
    Screen,
    Window,
    #[default]
    Region,
}
impl Source {
    fn from_int(v: i32) -> Self {
        match v.clamp(0, 2) {
            0 => Self::Screen,
            1 => Self::Window,
            _ => Self::Region,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Style {
    Toolbar,
    Selection,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub name: String,
    pub bounds: Rect,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Target {
    pub outputs: Vec<String>,
    pub region: Rect,
    pub window: Option<u64>,
    pub desktop: Option<u64>,
    pub dock: bool,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PickedKind {
    Window,
    Dock,
    Panel,
    Desktop,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Picked {
    pub kind: PickedKind,
    pub id: Option<u64>,
    pub geometry: Rect,
    pub output: String,
    pub radius: f64,
}
impl Picked {
    pub fn target(&self) -> Target {
        match self.kind {
            PickedKind::Window => Target {
                window: self.id,
                ..Default::default()
            },
            PickedKind::Dock => Target {
                outputs: vec![self.output.clone()],
                dock: true,
                ..Default::default()
            },
            PickedKind::Panel => Target {
                outputs: vec![self.output.clone()],
                region: self.geometry,
                ..Default::default()
            },
            PickedKind::Desktop => Target {
                outputs: vec![self.output.clone()],
                desktop: self.id,
                ..Default::default()
            },
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Intent {
    pub target: Target,
    pub video: bool,
    pub to_clipboard: bool,
    pub cursor: bool,
    pub pointer_settle_ms: u64,
    pub capture_epoch: u64,
}
pub fn rounded_down_center(r: Rect) -> Point {
    // Source: even-sized rectangles use the preceding central pixel, not
    // the integer boundary on the neighboring output.
    Point::new(r.x() + (r.width() - 1) / 2, r.y() + (r.height() - 1) / 2)
}
pub fn default_selection(output: Option<&Output>) -> Rect {
    output.map_or_else(Rect::default, |o| {
        let b = o.bounds;
        let c = rounded_down_center(b);
        let s = Size::new(b.width() / 2, b.height() / 2);
        Rect::new(c.x - s.width / 2, c.y - s.height / 2, s.width, s.height)
    })
}
pub fn output_name(outputs: &[Output], name: &str) -> Option<String> {
    if name.is_empty() {
        (outputs.len() == 1).then(|| outputs[0].name.clone())
    } else {
        outputs
            .iter()
            .find(|o| o.name == name)
            .map(|o| o.name.clone())
    }
}
pub fn combine(images: &[Bitmap<'static>], geometries: &[Rect]) -> Bitmap<'static> {
    if images.is_empty()
        || images.len() != geometries.len()
        || geometries.iter().any(|r| r.is_empty())
    {
        return Bitmap::default();
    }
    let mut bounds = Rect::default();
    let mut scale = 1.0f64;
    for (image, geometry) in images.iter().zip(geometries) {
        bounds = bounds.united(*geometry);
        scale = scale.max(f64::from(image.width()) / f64::from(geometry.width()));
    }
    let mut canvas = Bitmap::new(
        round_to_int(f64::from(bounds.width()) * scale),
        round_to_int(f64::from(bounds.height()) * scale),
        Format::Argb32Premultiplied,
    );
    canvas.fill(0xff000000);
    let mut painter = BitmapPainter::new(&mut canvas);
    for (image, g) in images.iter().zip(geometries) {
        painter.draw_bitmap(
            RectF::new(
                f64::from(g.x() - bounds.x()) * scale,
                f64::from(g.y() - bounds.y()) * scale,
                f64::from(g.width()) * scale,
                f64::from(g.height()) * scale,
            )
            .into(),
            image,
            true,
        );
    }
    drop(painter);
    canvas
}
pub fn crop_region(image: &Bitmap<'static>, geometry: Rect, region: Rect) -> Bitmap<'static> {
    if image.is_null() || geometry.is_empty() {
        return Bitmap::default();
    }
    let scale = f64::from(image.width()) / f64::from(geometry.width());
    let local = region.translated(-geometry.x(), -geometry.y());
    let pixels = RectF::new(
        f64::from(local.x()) * scale,
        f64::from(local.y()) * scale,
        f64::from(local.width()) * scale,
        f64::from(local.height()) * scale,
    )
    .to_enclosing_rect()
    .intersected(image.rect());
    image.copy(pixels)
}
/// Source selection/countdown model. Real overlays, exclusions, recording,
/// clipboard and file output must be supplied by the existing shell host.
pub struct ScreenCapture {
    settings: Rc<CaptureSettings>,
    allowed: Rc<dyn Fn() -> bool>,
    epoch: Rc<dyn Fn() -> u64>,
    active_epoch: Cell<u64>,
    style: Cell<Option<Style>>,
    kind: Cell<Kind>,
    source: Cell<Source>,
    selection: Cell<Rect>,
    picked: RefCell<Option<Picked>>,
    pointer: Cell<Option<Point>>,
    countdown: Cell<i32>,
    countdown_area: Cell<Rect>,
    pending: RefCell<Option<Intent>>,
    recording: Cell<bool>,
    clipboard_shortcut: Cell<bool>,
}
impl ScreenCapture {
    pub fn new(
        settings: Rc<CaptureSettings>,
        allowed: Rc<dyn Fn() -> bool>,
        epoch: Rc<dyn Fn() -> u64>,
    ) -> Self {
        Self {
            settings,
            allowed,
            epoch,
            active_epoch: Cell::new(0),
            style: Cell::new(None),
            kind: Cell::new(Kind::Image),
            source: Cell::new(Source::Region),
            selection: Cell::new(Rect::default()),
            picked: Default::default(),
            pointer: Cell::new(None),
            countdown: Cell::new(0),
            countdown_area: Cell::new(Rect::default()),
            pending: Default::default(),
            recording: Cell::new(false),
            clipboard_shortcut: Cell::new(false),
        }
    }
    pub fn active(&self) -> bool {
        self.style.get().is_some()
    }
    pub fn style(&self) -> Option<Style> {
        self.style.get()
    }
    /// Source partial-capture Space toggles window selection and crosshair.
    pub fn toggle_window_selection(&self) {
        if self.style.get() != Some(Style::Selection) {
            return;
        }
        self.source.set(if self.source.get() == Source::Window {
            Source::Region
        } else {
            Source::Window
        });
        self.picked.take();
    }
    pub fn source(&self) -> Source {
        self.source.get()
    }
    pub fn kind(&self) -> Kind {
        self.kind.get()
    }
    pub fn selection(&self) -> Rect {
        self.selection.get()
    }
    pub fn countdown(&self) -> i32 {
        self.countdown.get()
    }
    pub fn countdown_area(&self) -> Rect {
        self.countdown_area.get()
    }
    pub fn set_recording(&self, value: bool) {
        self.recording.set(value);
    }
    pub fn start_toolbar(&self, outputs: &[Output], toolbar: Option<&Output>) {
        if !self.authorized() {
            return;
        }
        if self.active() {
            if self.style.get() == Some(Style::Toolbar) {
                self.cancel();
            }
            return;
        }
        let v = self.settings.values();
        self.kind.set(if v.last_type == 1 && !self.recording.get() {
            Kind::Video
        } else {
            Kind::Image
        });
        self.source.set(Source::from_int(v.last_source));
        self.clipboard_shortcut.set(false);
        self.selection.set(
            if v.remember_selection
                && !v.last_selection.is_empty()
                && outputs
                    .iter()
                    .any(|o| o.bounds.contains_rect(v.last_selection))
            {
                v.last_selection
            } else {
                default_selection(toolbar)
            },
        );
        self.picked.take();
        self.active_epoch.set((self.epoch)());
        self.style.set(Some(Style::Toolbar));
    }
    pub fn start_partial(&self, clipboard: bool) {
        if self.active() || !(self.allowed)() {
            return;
        }
        self.kind.set(Kind::Image);
        self.source.set(Source::Region);
        self.selection.set(Rect::default());
        self.clipboard_shortcut.set(clipboard);
        self.picked.take();
        self.active_epoch.set((self.epoch)());
        self.style.set(Some(Style::Selection));
    }
    pub fn set_mode(&self, kind: Kind, source: Source, toolbar: Option<&Output>) {
        if !self.active() || self.countdown.get() > 0 || kind == Kind::Video && self.recording.get()
        {
            return;
        }
        self.kind.set(kind);
        self.source.set(source);
        self.picked.take();
        if self.style.get() == Some(Style::Toolbar) {
            self.settings.set_last_mode(kind as i32, source as i32);
            if source == Source::Region && self.selection.get().is_empty() {
                self.selection.set(default_selection(toolbar));
            }
        }
    }
    /// Source setMode immediately repicks under the last global pointer.
    pub fn set_mode_and_pick(
        &self,
        kind: Kind,
        source: Source,
        toolbar: Option<&Output>,
        resolve: &dyn Fn(Point) -> Option<Picked>,
    ) {
        if !self.active() || self.countdown.get() > 0 || kind == Kind::Video && self.recording.get()
        {
            return;
        }
        self.set_mode(kind, source, toolbar);
        self.refresh_picked(resolve);
    }
    // One global pointer, as in source ScreenCapture, for all output overlays.
    pub fn pointer_moved(&self, position: Point, resolve: &dyn Fn(Point) -> Option<Picked>) {
        self.pointer.set(Some(position));
        self.refresh_picked(resolve);
    }
    pub fn refresh_picked(&self, resolve: &dyn Fn(Point) -> Option<Picked>) {
        if self.countdown.get() > 0 {
            return;
        }
        let picked = if self.active() && self.source.get() == Source::Window {
            self.pointer.get().and_then(resolve).filter(|picked| {
                self.kind.get() != Kind::Video || picked.kind == PickedKind::Window
            })
        } else {
            None
        };
        self.picked.replace(picked);
    }
    pub fn set_selection(&self, r: Rect) {
        self.selection.set(r);
    }
    pub fn set_picked(&self, picked: Option<Picked>) {
        self.picked.replace(picked);
    }
    pub fn cancel(&self) {
        if !self.active() {
            return;
        }
        self.pointer.take();
        self.picked.take();
        if self.style.get() == Some(Style::Toolbar)
            && self.settings.values().remember_selection
            && !self.selection.get().is_empty()
        {
            self.settings.set_last_selection(self.selection.get());
        }
        self.style.set(None);
        self.pending.take();
        self.countdown.set(0);
        self.countdown_area.set(Rect::default());
    }
    fn authorized(&self) -> bool {
        (self.allowed)() && (!self.active() || self.active_epoch.get() == (self.epoch)())
    }
    fn intent(&self, target: Target, clipboard: bool) -> Option<Intent> {
        if !self.authorized() {
            self.cancel();
            return None;
        }
        let video = self.active() && self.kind.get() == Kind::Video;
        if video && self.source.get() == Source::Window && target.window.is_none() {
            return None;
        }
        let v = self.settings.values();
        Some(Intent {
            target,
            capture_epoch: (self.epoch)(),
            video,
            to_clipboard: clipboard || self.clipboard_shortcut.get(),
            pointer_settle_ms: if self.active() && !video && v.show_pointer {
                150
            } else {
                0
            },
            cursor: if video {
                v.record_pointer
            } else {
                v.show_pointer
            },
        })
    }
    /// Host uses this before a delayed pointer-settle/recording dispatch or
    /// before handing back a saved/copied image. A lock followed by an unlock
    /// invalidates old intents even if the session is active again.
    pub fn allows_intent(&self, intent: &Intent) -> bool {
        (self.allowed)() && (self.epoch)() == intent.capture_epoch
    }
    fn execute(&self, intent: Intent) -> Option<Intent> {
        if !self.authorized() || !self.allows_intent(&intent) {
            self.cancel();
            return None;
        }
        self.cancel();
        Some(intent)
    }
    fn schedule(&self, target: Target, clipboard: bool, area: Rect) -> Option<Intent> {
        let intent = self.intent(target, clipboard)?;
        let seconds = if self.style.get() == Some(Style::Toolbar) {
            self.settings.values().timer
        } else {
            0
        };
        if seconds <= 0 {
            return self.execute(intent);
        }
        self.pending.replace(Some(intent));
        self.countdown_area.set(area);
        self.countdown.set(seconds);
        None
    }
    pub fn tick_countdown(&self) -> Option<Intent> {
        if !self.authorized() {
            self.cancel();
            return None;
        }
        let remaining = self.countdown.get();
        if remaining <= 0 {
            return None;
        }
        self.countdown.set(remaining - 1);
        if remaining == 1 {
            let next = self.pending.take();
            return next.and_then(|i| self.execute(i));
        }
        None
    }
    fn region_target(&self, outputs: &[Output], selection: Rect) -> Option<Target> {
        let output = outputs
            .iter()
            .find(|o| o.bounds.contains(rounded_down_center(selection)))?;
        Some(Target {
            outputs: vec![output.name.clone()],
            region: selection.intersected(output.bounds),
            ..Default::default()
        })
    }
    pub fn finish_selection(
        &self,
        selection: Rect,
        outputs: &[Output],
        clipboard: bool,
    ) -> Option<Intent> {
        if !self.active() || selection.width() < 2 || selection.height() < 2 {
            return None;
        }
        let target = self.region_target(outputs, selection)?;
        let intent = self.intent(target, clipboard)?;
        self.execute(intent)
    }
    pub fn take_screenshot(&self, outputs: &[Output], clipboard: bool) -> Option<Intent> {
        if self.active() {
            self.cancel();
        }
        self.clipboard_shortcut.set(false);
        self.intent(
            Target {
                outputs: outputs.iter().map(|o| o.name.clone()).collect(),
                ..Default::default()
            },
            clipboard,
        )
    }
    pub fn click_at(&self, output: &str, outputs: &[Output], clipboard: bool) -> Option<Intent> {
        if !self.active() || self.countdown.get() > 0 {
            return None;
        }
        match self.source.get() {
            Source::Window => {
                let picked = self.picked.borrow().clone()?;
                self.schedule(picked.target(), clipboard, picked.geometry)
            }
            Source::Screen => {
                let o = outputs.iter().find(|o| o.name == output)?;
                self.schedule(
                    Target {
                        outputs: vec![o.name.clone()],
                        ..Default::default()
                    },
                    clipboard,
                    o.bounds,
                )
            }
            _ => None,
        }
    }
    pub fn perform(
        &self,
        outputs: &[Output],
        toolbar: Option<&Output>,
        clipboard: bool,
    ) -> Option<Intent> {
        if !self.active() || self.countdown.get() > 0 {
            return None;
        }
        let (target, area) = match self.source.get() {
            Source::Region => {
                if self.selection.get().is_empty() {
                    return None;
                }
                let target = self.region_target(outputs, self.selection.get())?;
                let area = target.region;
                (target, area)
            }
            Source::Screen => {
                let toolbar = toolbar?;
                let outputs = if self.kind.get() == Kind::Video {
                    vec![toolbar.name.clone()]
                } else {
                    outputs.iter().map(|o| o.name.clone()).collect()
                };
                (
                    Target {
                        outputs,
                        ..Default::default()
                    },
                    toolbar.bounds,
                )
            }
            Source::Window => {
                let picked = self.picked.borrow().clone()?;
                (picked.target(), picked.geometry)
            }
        };
        self.schedule(target, clipboard, area)
    }
}
