// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source shell/notresponding/not_responding_sheets.cpp. Native WM sheet
// lifetime and source geometry; the content host supplies real Toolkit text
// measurements, rendering and button/focus dispatch.
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    shell::{common::applications::DesktopEntryPtr, shell_window_surface::ShellWindowSurface},
    wm::{
        types::WindowRole,
        window::{Window, WindowObserverId},
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
        window_observer::WindowObserver,
    },
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::Size,
        i18n::{format, tr},
    },
    ui::{
        geometry::{Color, RectF, SizeF},
        keys,
        label::Label,
        theme::Theme,
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    rc::{Rc, Weak},
};

pub const WIDTH: i32 = 400;
const PADDING: f64 = 16.;
const ICON_SIZE: f64 = 48.;
const ROW_SPACING: f64 = 14.;
const TEXT_SPACING: f64 = 4.;
const BUTTONS_GAP: f64 = 20.;
const BUTTON_SPACING: f64 = 8.;

#[derive(Clone, Copy, Debug)]
pub struct ViewMeasurements {
    pub title_height: f64,
    pub body_height: f64,
    pub wait: SizeF,
    pub force_quit: SizeF,
}
#[derive(Clone, Copy, Debug)]
pub struct ViewLayout {
    pub icon: RectF,
    pub title: RectF,
    pub body: RectF,
    pub force_quit: RectF,
    pub wait: RectF,
    pub height: f64,
}
impl ViewLayout {
    pub fn arrange(width: f64, m: ViewMeasurements) -> Self {
        let text_x = PADDING + ICON_SIZE + ROW_SPACING;
        let text_width = width - PADDING - text_x;
        let text_height = m.title_height + TEXT_SPACING + m.body_height;
        let row_height = ICON_SIZE.max(text_height);
        let text_y = PADDING + (row_height - text_height) / 2.;
        let buttons_height = m.wait.height.max(m.force_quit.height);
        let buttons_y = PADDING + row_height + BUTTONS_GAP;
        let wait_x = width - PADDING - m.wait.width;
        let rect = |x, y, width, height| RectF {
            x,
            y,
            width,
            height,
        };
        Self {
            icon: rect(PADDING, PADDING, ICON_SIZE, ICON_SIZE),
            title: rect(text_x, text_y, text_width, m.title_height),
            body: rect(
                text_x,
                text_y + m.title_height + TEXT_SPACING,
                text_width,
                m.body_height,
            ),
            wait: rect(
                wait_x,
                buttons_y + (buttons_height - m.wait.height) / 2.,
                m.wait.width,
                m.wait.height,
            ),
            force_quit: rect(
                wait_x - BUTTON_SPACING - m.force_quit.width,
                buttons_y + (buttons_height - m.force_quit.height) / 2.,
                m.force_quit.width,
                m.force_quit.height,
            ),
            height: buttons_y + buttons_height + PADDING,
        }
    }
}
#[derive(Clone)]
pub struct NotRespondingView {
    name: String,
    pub icon: String,
    pub title: Label,
    pub body: Label,
    pub force_quit_text: String,
    pub wait_text: String,
}
impl NotRespondingView {
    pub fn new(name: String, icon: String) -> Self {
        let mut title = Label::default();
        title.set_wrap(true);
        title.set_font_size(14.);
        title.set_weight(600);
        let mut body = Label::default();
        body.set_wrap(true);
        body.set_font_size(12.);
        let mut view = Self {
            name,
            icon,
            title,
            body,
            force_quit_text: String::new(),
            wait_text: String::new(),
        };
        view.retranslate();
        view
    }
    pub fn retranslate(&mut self) {
        self.title.set_text(format(
            &tr("“{name}” is not responding"),
            &[("name", &self.name)],
        ));
        self.body.set_text(tr("You can wait for it to respond, or force quit it. Anything it has not saved will be lost."));
        self.force_quit_text = tr("Force Quit");
        self.wait_text = tr("Wait");
    }
    /// Apply source theme on content host's frame; the compositor supplies
    /// corner clipping, outline and shadow, not the content host.
    pub fn apply_theme(&mut self, theme: &Theme) -> Color {
        self.title.set_color(Some(theme.text.into()));
        self.body.set_color(Some(theme.disabled_text.into()));
        theme.second_background
    }
    pub fn initial_focus(&self) -> SheetAction {
        SheetAction::Wait
    }
    pub fn text_width(width: f64) -> f64 {
        width - 2. * PADDING - ICON_SIZE - ROW_SPACING
    }
}
pub type EntryResolver = Rc<dyn Fn(u64) -> Option<DesktopEntryPtr>>;
pub type Measure = Rc<dyn Fn(&NotRespondingView, f64) -> ViewMeasurements>;
pub type Zone = Rc<dyn Fn() -> u64>;
struct Sheet {
    window: ShellWindowSurface,
    view: NotRespondingView,
    layout: ViewLayout,
    parent: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetAction {
    Wait,
    ForceQuit,
}
impl SheetAction {
    pub fn primary(self) -> bool {
        self == Self::ForceQuit
    }
    pub fn destructive(self) -> bool {
        self == Self::ForceQuit
    }
}

pub struct NotRespondingSheets {
    dispatcher: SurfaceDispatcher,
    event_loop: Rc<EventLoop>,
    manager: Rc<WindowManager>,
    resolver: EntryResolver,
    measure: Measure,
    zone: Zone,
    this: Weak<Self>,
    sheets: RefCell<BTreeMap<i64, Sheet>>,
    waiting: RefCell<BTreeSet<i64>>,
    observed: RefCell<BTreeMap<u64, (Weak<Window>, WindowObserverId)>>,
    closed: RefCell<Vec<ShellWindowSurface>>,
    observer: Cell<Option<ManagerObserverId>>,
}
impl NotRespondingSheets {
    pub fn new(
        dispatcher: SurfaceDispatcher,
        event_loop: Rc<EventLoop>,
        manager: Rc<WindowManager>,
        resolver: EntryResolver,
        measure: Measure,
        zone: Zone,
    ) -> Rc<Self> {
        let sheets = Rc::new_cyclic(|this| Self {
            dispatcher,
            event_loop,
            manager,
            resolver,
            measure,
            zone,
            this: this.clone(),
            sheets: RefCell::default(),
            waiting: RefCell::default(),
            observed: RefCell::default(),
            closed: RefCell::default(),
            observer: Cell::default(),
        });
        let m: Rc<dyn WindowManagerObserver> = sheets.clone();
        sheets.observer.set(Some(sheets.manager.add_observer(&m)));
        for w in sheets.manager.windows() {
            sheets.observe(&w);
        }
        let weak = sheets.this.clone();
        sheets
            .manager
            .set_not_responding_prompt(Some(Rc::new(move |w| {
                let Some(s) = weak.upgrade() else {
                    return false;
                };
                if w.is_shell_window() || w.is_popup() {
                    return false;
                }
                // ping()/request_close() has no hierarchy argument. When called
                // from WM input dispatch, the same hierarchy is already borrowed.
                // Drain on that dispatcher's idle boundary, never recurse into it.
                let id = w.id();
                let weak = s.this.clone();
                s.dispatcher.mutate_when_idle(move |t| {
                    let Some(s) = weak.upgrade() else { return };
                    if let Some(w) = s.manager.window_by_id(id).filter(|w| !w.is_responsive()) {
                        s.prompt(t, &w);
                    }
                });
                true
            })));
        sheets
    }
    pub fn application_of(w: &Window) -> i64 {
        if w.process_id() > 0 {
            w.process_id()
        } else {
            -(w.id() as i64)
        }
    }
    fn observe(&self, w: &Window) {
        if w.is_shell_window() || w.is_popup() || self.observed.borrow().contains_key(&w.id()) {
            return;
        }
        if let Some(s) = self.this.upgrade() {
            let observer: Rc<dyn WindowObserver> = s;
            let id = w.add_observer(&observer);
            self.observed
                .borrow_mut()
                .insert(w.id(), (w.reference(), id));
        }
    }
    fn unobserve(&self, w: &Window) {
        if let Some((_, id)) = self.observed.borrow_mut().remove(&w.id()) {
            w.remove_observer(id);
        }
    }
    pub fn sheet_count(&self) -> usize {
        self.sheets.borrow().len()
    }
    pub fn is_waiting(&self, application: i64) -> bool {
        self.waiting.borrow().contains(&application)
    }
    pub fn parent_window(&self, application: i64) -> u64 {
        self.sheets
            .borrow()
            .get(&application)
            .map_or(0, |s| s.parent)
    }
    pub fn window(&self, application: i64) -> Option<Rc<Window>> {
        self.sheets.borrow().get(&application)?.window.window()
    }
    pub fn view(&self, application: i64) -> Option<(NotRespondingView, ViewLayout)> {
        self.sheets
            .borrow()
            .get(&application)
            .map(|s| (s.view.clone(), s.layout))
    }
    /// Real embedded content producer may submit its texture through this
    /// window. It must not mutate the sheet collection during this callback.
    pub fn with_window(&self, application: i64, f: impl FnOnce(&ShellWindowSurface)) -> bool {
        if let Some(s) = self.sheets.borrow().get(&application) {
            f(&s.window);
            true
        } else {
            false
        }
    }
    fn hang(&self, t: &mut SurfaceHierarchy, sheet: &mut Sheet, parent: &Window) {
        sheet.parent = parent.id();
        if let Some(output) = self
            .manager
            .output_areas()
            .into_iter()
            .find(|output| output.bounds.contains(parent.bounds().center()))
        {
            sheet.window.set_output(t, output.name);
        }
        sheet.window.set_parent_window(t, parent.id());
    }
    fn show(&self, t: &mut SurfaceHierarchy, w: &Window, application: i64) {
        let entry = (self.resolver)(w.id());
        let mut name = entry.as_ref().map_or_else(String::new, |e| e.name.clone());
        if name.is_empty() {
            name = w.title();
            if name.is_empty() {
                name = w.application_id();
            }
        }
        let icon = entry
            .as_ref()
            .filter(|e| !e.icon.is_empty())
            .map_or_else(|| "application-x-desktop".into(), |e| e.icon.clone());
        let view = NotRespondingView::new(name, icon);
        let layout = ViewLayout::arrange(
            WIDTH.into(),
            (self.measure)(&view, NotRespondingView::text_width(WIDTH.into())),
        );
        let Some(window) = ShellWindowSurface::new(
            t,
            self.dispatcher.clone(),
            self.manager.clone(),
            (self.zone)(),
            WindowRole::Sheet,
        ) else {
            return;
        };
        window
            .shell_surface()
            .set_title(t, view.title.text().into());
        let mut sheet = Sheet {
            window,
            view,
            layout,
            parent: 0,
        };
        self.hang(t, &mut sheet, w);
        sheet
            .window
            .set_size(t, Size::new(WIDTH, layout.height.ceil() as i32));
        sheet.window.show(t);
        self.sheets.borrow_mut().insert(application, sheet);
    }
    pub fn prompt(&self, t: &mut SurfaceHierarchy, w: &Window) -> bool {
        let application = Self::application_of(w);
        if self.is_waiting(application) {
            return true;
        }
        // Keep sheet outside the collection across native calls: role
        // callbacks may inspect the collection synchronously.
        let existing = self.sheets.borrow_mut().remove(&application);
        if let Some(mut sheet) = existing {
            if sheet.parent != w.id() {
                self.hang(t, &mut sheet, w);
            }
            sheet.window.activate(t);
            self.sheets.borrow_mut().insert(application, sheet);
        } else {
            self.show(t, w, application);
        }
        true
    }
    pub fn retranslate(&self, t: &mut SurfaceHierarchy) {
        for sheet in self.sheets.borrow_mut().values_mut() {
            sheet.view.retranslate();
            sheet
                .window
                .shell_surface()
                .set_title(t, sheet.view.title.text().into());
            sheet.layout = ViewLayout::arrange(
                WIDTH.into(),
                (self.measure)(&sheet.view, NotRespondingView::text_width(WIDTH.into())),
            );
            sheet
                .window
                .set_size(t, Size::new(WIDTH, sheet.layout.height.ceil() as i32));
        }
    }
    pub fn wait(&self, t: &mut SurfaceHierarchy, application: i64) {
        self.waiting.borrow_mut().insert(application);
        self.close(t, application);
    }
    pub fn force_quit(&self, t: &mut SurfaceHierarchy, application: i64) {
        let parent = self.parent_window(application);
        if let Some(w) = self.manager.window_by_id(parent) {
            self.manager.force_quit(&w);
        }
        self.close(t, application);
    }
    pub fn action(&self, t: &mut SurfaceHierarchy, application: i64, action: SheetAction) {
        if !self.sheets.borrow().contains_key(&application) {
            return;
        }
        match action {
            SheetAction::Wait => self.wait(t, application),
            SheetAction::ForceQuit => self.force_quit(t, application),
        }
    }
    /// Source no-modifier Escape/Return shortcuts. The host focuses Wait
    /// initially and forwards actual Toolkit symbolic key dispatch.
    pub fn shortcut(
        &self,
        t: &mut SurfaceHierarchy,
        application: i64,
        key: u32,
        modifiers: u32,
    ) -> bool {
        if modifiers == 0
            && matches!(key, keys::ESCAPE | keys::RETURN)
            && self.sheets.borrow().contains_key(&application)
        {
            self.wait(t, application);
            true
        } else {
            false
        }
    }
    fn close(&self, t: &mut SurfaceHierarchy, application: i64) {
        let sheet = self.sheets.borrow_mut().remove(&application);
        let Some(mut sheet) = sheet else {
            return;
        };
        sheet.window.hide(t);
        // Closing from a button handler cannot destroy that button before
        // the handler returns. Keep its native window for the next loop turn.
        self.closed.borrow_mut().push(sheet.window);
        let weak = self.this.clone();
        self.event_loop.post(move |_| {
            if let Some(s) = weak.upgrade() {
                // Drop may trigger WM observers, so release this borrow.
                let closed = std::mem::take(&mut *s.closed.borrow_mut());
                drop(closed);
            }
        });
    }
}
impl WindowObserver for NotRespondingSheets {
    fn on_window_responsive_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if w.is_responsive() {
            let application = Self::application_of(w);
            self.waiting.borrow_mut().remove(&application);
            self.close(t, application);
        }
    }
    fn on_window_destroying(&self, _: &mut SurfaceHierarchy, w: &Window) {
        self.unobserve(w);
    }
}
impl WindowManagerObserver for NotRespondingSheets {
    fn on_window_added(&self, _: &mut SurfaceHierarchy, w: &Window) {
        self.observe(w);
    }
    fn on_window_removed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        let application = self
            .sheets
            .borrow()
            .iter()
            .find_map(|(application, sheet)| (sheet.parent == w.id()).then_some(*application));
        if let Some(application) = application {
            self.close(t, application);
        }
        let live: BTreeSet<_> = self
            .manager
            .windows()
            .into_iter()
            .filter(|other| other.id() != w.id() && !other.is_shell_window())
            .map(|w| Self::application_of(&w))
            .collect();
        self.waiting.borrow_mut().retain(|app| live.contains(app));
    }
}
impl Drop for NotRespondingSheets {
    fn drop(&mut self) {
        self.manager.set_not_responding_prompt(None);
        if let Some(id) = self.observer.take() {
            self.manager.remove_observer(id);
        }
        for (_, (weak, id)) in std::mem::take(self.observed.get_mut()) {
            if let Some(w) = weak.upgrade() {
                w.remove_observer(id);
            }
        }
        self.sheets.get_mut().clear();
        self.closed.get_mut().clear();
    }
}
