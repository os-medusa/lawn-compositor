// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source shell/secrets/secret_dialog.cpp. The native shell surface is
// real, while the content host supplies the original Toolkit measurements.
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    shell::shell_window_surface::ShellWindowSurface,
    wm::{types::WindowRole, window::Window, window_manager::WindowManager},
};
use lawn_toolkit::{
    base::{event_loop::EventLoop, geometry::Size, i18n::tr},
    ui::{
        geometry::{Color, PointF, RectF, SizeF},
        label::Label,
        theme::Theme,
    },
};
use std::{cell::Cell, collections::BTreeMap, rc::Rc};
pub const WIDTH: f64 = 360.;
pub const MARGIN: f64 = 16.;
pub const SPACING: f64 = 16.;
const TITLE_GAP: f64 = 4.;
const BUTTON_SPACING: f64 = 8.;
const DRAG_DISTANCE: f64 = 10.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RowId {
    Wireless,
    ShowPassword,
    VpnField(usize),
    PairingCode,
    PairingEntered,
    PairingField,
    PairingError,
}
#[derive(Clone, Copy, Debug)]
pub struct Row {
    pub id: RowId,
    pub spacing: f64,
    pub fill_width: bool,
    pub visible: bool,
}
impl Row {
    pub fn fill(id: RowId) -> Self {
        Self {
            id,
            spacing: SPACING,
            fill_width: true,
            visible: true,
        }
    }
}
#[derive(Clone)]
pub struct Frame {
    pub title: Label,
    pub body: Label,
    pub cancel: String,
    pub primary: String,
    pub primary_visible: bool,
    pub primary_enabled: bool,
    pub rows: Vec<Row>,
    pub row_labels: BTreeMap<RowId, Label>,
    pub focus: Option<RowId>, // None: primary button
}
impl Default for Frame {
    fn default() -> Self {
        let mut title = Label::default();
        title.set_font_size(14.);
        title.set_weight(600);
        title.set_wrap(true);
        let mut body = Label::default();
        body.set_font_size(14.);
        body.set_fixed_line_height(20.);
        body.set_wrap(true);
        Self {
            title,
            body,
            cancel: tr("Cancel"),
            primary: String::new(),
            primary_visible: true,
            primary_enabled: true,
            rows: vec![],
            row_labels: BTreeMap::new(),
            focus: None,
        }
    }
}
impl Frame {
    pub fn apply_theme(&mut self, theme: &Theme) -> Color {
        self.body.set_color(Some(theme.disabled_text.into()));
        theme.second_background
    }
}
#[derive(Clone, Debug)]
pub struct Measurements {
    pub title_height: f64,
    pub body_height: f64,
    /// Row hint width/height for non-fill rows; height-for-width of the
    /// actual native Toolkit control at WIDTH-2*MARGIN for fill rows.
    /// One item per row, including invisible rows.
    pub rows: Vec<SizeF>,
    pub cancel: SizeF,
    pub primary: SizeF,
}
#[derive(Clone, Debug)]
pub struct Layout {
    pub title: RectF,
    pub body: RectF,
    pub rows: Vec<(RowId, RectF)>,
    pub cancel: RectF,
    pub primary: Option<RectF>,
    pub height: f64,
}
impl Layout {
    pub fn arrange(frame: &Frame, measurements: &Measurements) -> Self {
        assert_eq!(frame.rows.len(), measurements.rows.len());
        let inner = WIDTH - 2. * MARGIN;
        let rect = |x, y, width, height| RectF {
            x,
            y,
            width,
            height,
        };
        let title = rect(MARGIN, MARGIN, inner, measurements.title_height);
        let body = rect(
            MARGIN,
            title.y + title.height + TITLE_GAP,
            inner,
            measurements.body_height,
        );
        let mut y = body.y + body.height;
        let mut rows = vec![];
        for (row, m) in frame.rows.iter().zip(&measurements.rows) {
            if !row.visible {
                continue;
            }
            y += row.spacing;
            rows.push((
                row.id,
                rect(
                    MARGIN,
                    y,
                    if row.fill_width { inner } else { m.width },
                    m.height,
                ),
            ));
            y += m.height;
        }
        y += SPACING;
        let primary_size = if frame.primary_visible {
            measurements.primary
        } else {
            SizeF::default()
        };
        let buttons_height = measurements.cancel.height.max(primary_size.height);
        let mut right = WIDTH - MARGIN;
        let primary = frame.primary_visible.then(|| {
            let bounds = rect(
                right - primary_size.width,
                y + (buttons_height - primary_size.height) / 2.,
                primary_size.width,
                primary_size.height,
            );
            right -= primary_size.width + BUTTON_SPACING;
            bounds
        });
        let cancel = rect(
            right - measurements.cancel.width,
            y + (buttons_height - measurements.cancel.height) / 2.,
            measurements.cancel.width,
            measurements.cancel.height,
        );
        Self {
            title,
            body,
            rows,
            cancel,
            primary,
            height: (y + buttons_height + MARGIN).ceil(),
        }
    }
}
pub type Measure = Rc<dyn Fn(&Frame) -> Measurements>;
pub type Zone = Rc<dyn Fn() -> u64>;
pub struct SecretDialog {
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    ev: Rc<EventLoop>,
    zone: Zone,
    measure: Measure,
    window: Option<ShellWindowSurface>,
    layout: Option<Layout>,
    pressed: Cell<Option<PointF>>,
}
impl SecretDialog {
    pub fn new(
        dispatcher: SurfaceDispatcher,
        manager: Rc<WindowManager>,
        ev: Rc<EventLoop>,
        zone: Zone,
        measure: Measure,
    ) -> Self {
        Self {
            dispatcher,
            manager,
            ev,
            zone,
            measure,
            window: None,
            layout: None,
            pressed: Cell::new(None),
        }
    }
    pub fn is_open(&self) -> bool {
        self.window.as_ref().is_some_and(|w| w.shown())
    }
    pub fn window(&self) -> Option<&ShellWindowSurface> {
        self.window.as_ref()
    }
    pub fn wm_window(&self) -> Option<Rc<Window>> {
        self.window.as_ref()?.window()
    }
    pub fn layout(&self) -> Option<&Layout> {
        self.layout.as_ref()
    }
    pub fn refresh(&mut self, t: &mut SurfaceHierarchy, frame: &Frame) {
        if let Some(window) = &mut self.window {
            window
                .shell_surface()
                .set_title(t, frame.title.text().to_owned());
            let layout = Layout::arrange(frame, &(self.measure)(frame));
            window.set_size(t, Size::new(WIDTH as i32, layout.height as i32));
            self.layout = Some(layout);
        }
    }
    pub fn open(&mut self, t: &mut SurfaceHierarchy, frame: &Frame, dismiss: Rc<dyn Fn()>) -> bool {
        if self.window.is_none() {
            let Some(mut window) = ShellWindowSurface::new(
                t,
                self.dispatcher.clone(),
                self.manager.clone(),
                (self.zone)(),
                WindowRole::Normal,
            ) else {
                return false;
            };
            window.set_dialog(t, true);
            window.set_protected_from_control(t, true);
            t.set_always_on_top(window.surface(), true);
            window.set_close_callback(Some(dismiss));
            self.window = Some(window);
        }
        self.refresh(t, frame);
        if let Some(window) = &mut self.window {
            if !window.shown() {
                window.show(t);
            }
            window.activate(t);
            return true;
        }
        false
    }
    pub fn close(&mut self, t: &mut SurfaceHierarchy) {
        self.pressed.set(None);
        self.layout = None;
        if let Some(mut window) = self.window.take() {
            window.hide(t);
            self.ev.post(move |_| drop(window));
        }
    }
    pub fn pointer_press(&self, position: PointF, left: bool) {
        if left {
            self.pressed.set(Some(position));
        }
    }
    pub fn pointer_move(
        &self,
        t: &mut SurfaceHierarchy,
        position: PointF,
        touch: bool,
        contact: Option<i32>,
    ) -> bool {
        let Some(start) = self.pressed.get() else {
            return false;
        };
        if (position.x - start.x).hypot(position.y - start.y) < DRAG_DISTANCE {
            return false;
        }
        self.pressed.set(None);
        self.window
            .as_ref()
            .is_some_and(|w| w.shell_surface().start_move(t, touch, contact))
    }
    pub fn pointer_release(&self) {
        self.pressed.set(None);
    }
}
