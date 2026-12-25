// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Non-render source toolbar cells, button/drag, option and tooltip state.
// The real shell supplies Toolkit text sizes, audio source rows, menus and
// popup/event delivery; no alternate UI renderer or audio backend is created.
use super::{
    capture_overlay::{global_rect, js_round},
    capture_settings::{CLIPBOARD, CUSTOM, CaptureSettings, DEFAULT, DESKTOP, DOCUMENTS, Values},
    screen_capture::{Kind, Source},
};
use lawn_toolkit::base::{
    geometry::{PointF, Rect, RectF, SizeF},
    i18n::{tr, trc, trn},
};
use std::time::Duration;

pub const RADIUS: f64 = 18.;
pub const BUTTON_WIDTH: f64 = 40.;
pub const BUTTON_HEIGHT: f64 = 36.;
pub const SPACING: f64 = 2.;
pub const SEPARATOR_HEIGHT: f64 = 20.;
pub const CHEVRON_SIZE: f64 = 12.;
pub const CHEVRON_SPACING: f64 = 4.;
pub const DRAG_THRESHOLD: f64 = 10.;
pub const TOOLTIP_HIDE_DELAY: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ButtonId {
    Close,
    Mode(Kind, Source),
    Options,
    Action,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mode {
    pub kind: Kind,
    pub source: Source,
    pub icon: &'static str,
    pub tip: &'static str,
}
pub const MODES: [Mode; 6] = [
    Mode {
        kind: Kind::Image,
        source: Source::Screen,
        icon: "capture-screen.svg",
        tip: "Capture Entire Screen",
    },
    Mode {
        kind: Kind::Image,
        source: Source::Window,
        icon: "capture-window.svg",
        tip: "Capture Selected Window",
    },
    Mode {
        kind: Kind::Image,
        source: Source::Region,
        icon: "capture-selection.svg",
        tip: "Capture Selected Portion",
    },
    Mode {
        kind: Kind::Video,
        source: Source::Screen,
        icon: "record-screen.svg",
        tip: "Record Entire Screen",
    },
    Mode {
        kind: Kind::Video,
        source: Source::Window,
        icon: "record-window.svg",
        tip: "Record Selected Window",
    },
    Mode {
        kind: Kind::Video,
        source: Source::Region,
        icon: "record-selection.svg",
        tip: "Record Selected Portion",
    },
];
#[derive(Clone, Debug, PartialEq)]
pub struct ModeState {
    pub mode: Mode,
    pub checked: bool,
    pub enabled: bool,
    pub tip: String,
}
pub fn mode_states(kind: Kind, source: Source, recording: bool) -> [ModeState; 6] {
    MODES.map(|mode| ModeState {
        mode,
        checked: mode.kind == kind && mode.source == source,
        enabled: mode.kind != Kind::Video || !recording,
        tip: tr(mode.tip),
    })
}
pub fn action_text(kind: Kind) -> String {
    tr(if kind == Kind::Video {
        "Record"
    } else {
        "Capture"
    })
}
pub fn action_visible(source: Source) -> bool {
    source != Source::Window
}

#[derive(Clone, Debug, PartialEq)]
pub struct ButtonState {
    pub checked: bool,
    pub pressed: bool,
    pub hovered: bool,
    pub enabled: bool,
}
impl Default for ButtonState {
    fn default() -> Self {
        Self {
            checked: false,
            pressed: false,
            hovered: false,
            enabled: true,
        }
    }
}
impl ButtonState {
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.pressed = false;
            self.hovered = false;
        }
    }
    pub fn pointer_enter(&mut self) {
        if self.enabled {
            self.hovered = true;
        }
    }
    pub fn pointer_leave(&mut self) {
        self.hovered = false;
    }
    pub fn pointer_press(&mut self, left: bool) -> bool {
        if !self.enabled || !left {
            return false;
        }
        self.pressed = true;
        true
    }
    pub fn pointer_release(&mut self, left: bool, point: PointF, local: SizeF) -> bool {
        if !left || !self.pressed {
            return false;
        }
        self.pressed = false;
        point.x >= 0. && point.y >= 0. && point.x < local.width && point.y < local.height
    }
}
pub fn button_size(label_width: Option<f64>, chevron: bool, large_spacing: f64) -> SizeF {
    let width = label_width.map_or(BUTTON_WIDTH, |label| {
        (label
            + if chevron {
                CHEVRON_SPACING + CHEVRON_SIZE
            } else {
                0.
            }
            + 2. * large_spacing)
            .ceil()
    });
    SizeF::new(width, BUTTON_HEIGHT)
}
#[derive(Clone, Debug, PartialEq)]
pub struct ToolbarLayout {
    pub size: SizeF,
    pub buttons: [Option<RectF>; 9],
    pub separators: Vec<f64>,
}
/// Source index order: close, 6 mode buttons, Options, action. None is hidden.
pub fn layout(sizes: [Option<SizeF>; 9], padding: f64, scale: f64) -> ToolbarLayout {
    let separator = (1. / scale).ceil();
    let mut width = 0.;
    let mut items = 0;
    for s in sizes.iter().flatten() {
        width += s.width;
        items += 1;
    }
    width += 3. * (separator + 2. * padding);
    items += 3;
    let width = width + SPACING * f64::from(items - 1) + 2. * padding;
    let mut x = padding;
    let mut separators = Vec::new();
    let buttons = std::array::from_fn(|i| {
        let size = sizes[i]?;
        let rect = RectF::new(x, padding, size.width, size.height);
        x += size.width + SPACING;
        if matches!(i, 0 | 3 | 6) {
            separators.push(x + padding);
            x += separator + 2. * padding + SPACING;
        }
        Some(rect)
    });
    ToolbarLayout {
        size: SizeF::new(width, BUTTON_HEIGHT + 2. * padding),
        buttons,
        separators,
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuAction {
    Destination { video: bool, value: String },
    ChooseFolder,
    Timer(i32),
    Microphone(String),
    TogglePointer { video: bool },
    ToggleRememberSelection,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuRowKind {
    Header,
    Choice,
    Command,
    Separator,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuRow {
    pub kind: MenuRowKind,
    pub text: String,
    pub checked: bool,
    pub enabled: bool,
    pub action: Option<MenuAction>,
    pub maximum_width: Option<i32>,
}
impl MenuRow {
    fn header(text: String) -> Self {
        Self {
            kind: MenuRowKind::Header,
            text,
            checked: false,
            enabled: false,
            action: None,
            maximum_width: None,
        }
    }
    fn choice(text: String, checked: bool, action: MenuAction) -> Self {
        Self {
            kind: MenuRowKind::Choice,
            text,
            checked,
            enabled: true,
            action: Some(action),
            maximum_width: None,
        }
    }
    fn command(text: String, action: MenuAction) -> Self {
        Self {
            kind: MenuRowKind::Command,
            text,
            checked: false,
            enabled: true,
            action: Some(action),
            maximum_width: None,
        }
    }
    fn separator() -> Self {
        Self {
            kind: MenuRowKind::Separator,
            text: String::new(),
            checked: false,
            enabled: false,
            action: None,
            maximum_width: None,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Microphone {
    pub node: String,
    pub description: String,
    pub virtual_device: bool,
}
/// Exact source menu order. Microphone rows come from the host's existing
/// audio model, never from actual discovery or a second audio backend here.
pub fn options_rows(video: bool, settings: &Values, sources: &[Microphone]) -> Vec<MenuRow> {
    let (destination, custom) = if video {
        (&settings.video_destination, &settings.custom_video_folder)
    } else {
        (&settings.image_destination, &settings.custom_image_folder)
    };
    let mut rows = vec![MenuRow::header(tr("Save to"))];
    let mut destination_row = |text: String, value: &str| {
        rows.push(MenuRow::choice(
            text,
            destination == value,
            MenuAction::Destination {
                video,
                value: value.into(),
            },
        ))
    };
    destination_row(tr(if video { "Videos" } else { "Screenshots" }), DEFAULT);
    destination_row(tr("Desktop"), DESKTOP);
    destination_row(tr("Documents"), DOCUMENTS);
    if !video {
        destination_row(tr("Clipboard"), CLIPBOARD);
    }
    if !custom.is_empty() {
        destination_row(custom.rsplit('/').next().unwrap_or_default().into(), CUSTOM);
    }
    rows.push(MenuRow::command(
        tr("Other Location…"),
        MenuAction::ChooseFolder,
    ));
    rows.push(MenuRow::separator());
    rows.push(MenuRow::header(tr("Timer")));
    for seconds in [0, 5, 10] {
        rows.push(MenuRow::choice(
            if seconds == 0 {
                trc("timer", "None")
            } else {
                trn("{n} Second", "{n} Seconds", seconds as u64)
            },
            settings.timer == seconds,
            MenuAction::Timer(seconds),
        ));
    }
    if video {
        rows.push(MenuRow::separator());
        rows.push(MenuRow::header(tr("Microphone")));
        rows.push(MenuRow::choice(
            trc("microphone", "None"),
            settings.microphone.is_empty(),
            MenuAction::Microphone(String::new()),
        ));
        for source in sources.iter().filter(|source| !source.virtual_device) {
            let mut row = MenuRow::choice(
                if source.description.is_empty() {
                    source.node.clone()
                } else {
                    source.description.clone()
                },
                settings.microphone == source.node,
                MenuAction::Microphone(source.node.clone()),
            );
            row.maximum_width = Some(320);
            rows.push(row);
        }
    }
    rows.push(MenuRow::separator());
    rows.push(MenuRow::header(tr("Options")));
    rows.push(MenuRow::choice(
        tr("Show Mouse Pointer"),
        if video {
            settings.record_pointer
        } else {
            settings.show_pointer
        },
        MenuAction::TogglePointer { video },
    ));
    rows.push(MenuRow::choice(
        tr("Remember Last Selection"),
        settings.remember_selection,
        MenuAction::ToggleRememberSelection,
    ));
    rows
}
/// Returns true only for the source asynchronous Other Location action; the
/// actual shell queues its existing file chooser on the owner event loop.
pub fn activate_option(settings: &CaptureSettings, action: &MenuAction) -> bool {
    match action {
        MenuAction::Destination { video, value } => settings.set_destination(*video, value),
        MenuAction::ChooseFolder => return true,
        MenuAction::Timer(seconds) => settings.set_timer(*seconds),
        MenuAction::Microphone(node) => settings.set_microphone(node.clone()),
        MenuAction::TogglePointer { video: true } => {
            settings.set_record_pointer(!settings.values().record_pointer)
        }
        MenuAction::TogglePointer { video: false } => {
            settings.set_show_pointer(!settings.values().show_pointer)
        }
        MenuAction::ToggleRememberSelection => {
            settings.set_remember_selection(!settings.values().remember_selection)
        }
    }
    false
}

#[derive(Default)]
pub struct CaptureToolbar {
    menu_open: bool,
    closes_options: bool,
    selecting: bool,
    pressed: bool,
    drag_active: bool,
    press_point: PointF,
    press_position: PointF,
}
impl CaptureToolbar {
    pub fn is_dragging(&self) -> bool {
        self.drag_active || self.selecting
    }
    pub fn set_selecting(&mut self, selecting: bool) -> bool {
        let before = self.is_dragging();
        self.selecting = selecting;
        before != self.is_dragging()
    }
    pub fn is_options_open(&self) -> bool {
        self.menu_open
    }
    pub fn menu_opened(&mut self, opened: bool) {
        self.menu_open = opened;
    }
    pub fn menu_closed(&mut self) {
        self.menu_open = false;
    }
    pub fn pressed_outside_menu(&mut self) -> bool {
        self.closes_options = self.menu_open;
        self.menu_open = false;
        self.closes_options
    }
    /// If the press closed the previous menu, its release never reopens it.
    pub fn options_clicked(&mut self) -> bool {
        !std::mem::take(&mut self.closes_options)
    }
    pub fn release_popups(&mut self) {
        self.menu_open = false;
    }
    pub fn pointer_press(&mut self, left: bool, geometry: RectF, position: PointF) {
        if !left {
            return;
        }
        self.pressed = true;
        self.drag_active = false;
        self.press_point = geometry.origin() + position;
        self.press_position = geometry.origin();
    }
    pub fn pointer_move(
        &mut self,
        geometry: RectF,
        position: PointF,
        parent: SizeF,
    ) -> Option<RectF> {
        if !self.pressed {
            return None;
        }
        let point = geometry.origin() + position;
        let delta = point - self.press_point;
        if !self.drag_active {
            if delta.x.abs() <= DRAG_THRESHOLD && delta.y.abs() <= DRAG_THRESHOLD {
                return None;
            }
            self.drag_active = true;
        }
        let x =
            (self.press_position.x + delta.x).clamp(0., (parent.width - geometry.width()).max(0.));
        let y = (self.press_position.y + delta.y)
            .clamp(0., (parent.height - geometry.height()).max(0.));
        Some(RectF::new(x, y, geometry.width(), geometry.height()))
    }
    pub fn pointer_release(&mut self, left: bool) -> bool {
        if !left || !self.pressed {
            return false;
        }
        self.pressed = false;
        std::mem::take(&mut self.drag_active)
    }
    pub fn save_moved_geometry(settings: &CaptureSettings, screen: Rect, geometry: RectF) {
        settings.set_toolbar_geometry(global_rect(screen, geometry));
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArrowEdge {
    Top,
    Bottom,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuPlacement {
    pub arrow: ArrowEdge,
    pub anchor: PointF,
    pub popup: PointF,
    pub size: SizeF,
}
pub fn menu_placement(
    toolbar: RectF,
    button: RectF,
    gap: f64,
    above: SizeF,
    below: SizeF,
    minimum_edge_length: f64,
) -> MenuPlacement {
    let start = toolbar.x() + button.x();
    let centre = start + button.width() / 2.;
    let use_below = toolbar.y() - gap - above.height < 0.;
    let size = if use_below { below } else { above };
    let y = if use_below {
        toolbar.bottom() + gap
    } else {
        toolbar.y() - gap - size.height
    };
    let x = start.min(centre - minimum_edge_length / 2.);
    MenuPlacement {
        arrow: if use_below {
            ArrowEdge::Top
        } else {
            ArrowEdge::Bottom
        },
        anchor: PointF::new(
            centre,
            if use_below {
                toolbar.bottom()
            } else {
                toolbar.y()
            },
        ),
        popup: PointF::new(js_round(x), js_round(y)),
        size,
    }
}

/// Source tooltip's non-render lifecycle. The real host owns the Toolkit
/// 150ms single-shot timer and popup; timeout() is its callback.
#[derive(Default)]
pub struct CaptureTooltip {
    target: Option<ButtonId>,
    hovered: Option<(ButtonId, String)>,
    text: String,
    hide_pending: bool,
    released: bool,
}
impl CaptureTooltip {
    pub fn show_for(&mut self, button: ButtonId, tip: String, dragging: bool) {
        self.hovered = Some((button, tip.clone()));
        if dragging {
            return;
        }
        self.hide_pending = false;
        self.text = tip;
        self.target = Some(button);
    }
    pub fn leave(&mut self, button: ButtonId) {
        if self.hovered.as_ref().is_some_and(|(id, _)| *id == button) {
            self.hovered = None;
        }
        if self.target == Some(button) {
            self.hide_pending = true;
        }
    }
    pub fn hide_pending(&self) -> bool {
        self.hide_pending
    }
    pub fn timeout(&mut self) {
        if self.hide_pending {
            self.hide_pending = false;
            self.target = None;
        }
    }
    pub fn hide_now(&mut self) {
        self.hide_pending = false;
        self.target = None;
    }
    pub fn dragging_changed(&mut self, dragging: bool) {
        if dragging {
            self.hide_now();
        } else if let Some((button, tip)) = self.hovered.clone() {
            self.show_for(button, tip, false);
        }
    }
    pub fn release(&mut self) {
        self.released = true;
        self.hide_pending = false;
    }
    pub fn text(&self) -> &str {
        &self.text
    }
    pub fn visible(&self, toolbar_visible: bool, options_open: bool, window_shown: bool) -> bool {
        !self.released
            && self.target.is_some()
            && !self.text.is_empty()
            && toolbar_visible
            && !options_open
            && window_shown
    }
}
