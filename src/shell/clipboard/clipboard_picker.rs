// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! ClipboardPicker's real shell window and nonvisual ClipboardPickerView state.
//! No substitute renderer: row painting, image decoding and widget binding belong
//! to the embedded Toolkit content host. No synthetic content buffer is attached.
use super::{clipboard_history::ClipboardHistory, clipboard_store::Kind};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
    },
    input::{
        seat::Seat,
        seat_observer::{SeatObserver, SeatObserverId},
    },
    shell::{shell_data::popup_glass, shell_window_surface::ShellWindowSurface},
    wm::{
        types::WindowRole,
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::{
    base::{
        geometry::{Rect, Size},
        i18n::tr,
    },
    ui::{
        event::{KeyEvent, SHIFT_MODIFIER},
        geometry::PointF,
        keys,
        path::Path,
        theme::Theme,
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

pub const WIDTH: i32 = 720;
pub const HEIGHT: i32 = 440;
pub const CARD_RADIUS: i32 = 18;
pub const PAGE_ROWS: i32 = 6;
pub fn geometry(work_area: Option<Rect>) -> Rect {
    let (x, y) = work_area
        .map(|a| {
            (
                (f64::from(a.x()) + (f64::from(a.width()) - f64::from(WIDTH)) / 2.).round() as i32,
                (f64::from(a.y()) + (f64::from(a.height()) - f64::from(HEIGHT)) / 2.).round()
                    as i32,
            )
        })
        .unwrap_or((0, 0));
    Rect::new(x, y, WIDTH, HEIGHT)
}

/// State owned by the equivalent of ClipboardPickerView. Its key handler runs
/// before TextField editing; false lets the toolkit perform actual text editing.
use super::clipboard_picker_images::{PickerImages, preview_pane};
use lawn_toolkit::base::signal::Subscription;

pub struct PickerState {
    pub images: Rc<PickerImages>,
    scale: Cell<f64>,
    history: Rc<ClipboardHistory>,
    current: Cell<i32>,
    filter: RefCell<String>,
    confirming: Cell<bool>,
    pointer: Cell<Option<PointF>>,
}
impl PickerState {
    fn new(history: Rc<ClipboardHistory>) -> Self {
        Self {
            images: PickerImages::new(history.event_loop(), history.store()),
            scale: Cell::new(1.),
            history,
            current: Cell::new(0),
            filter: Default::default(),
            confirming: Default::default(),
            pointer: Default::default(),
        }
    }
    fn update_preview(&self) {
        let entry = self.history.model().entry(self.current.get());
        self.images.update(
            entry.as_ref(),
            self.scale.get(),
            preview_pane(f64::from(WIDTH), f64::from(HEIGHT)),
        );
    }
    /// Called with the native embedded-window device scale, never an inferred OS DPI.
    pub fn set_scale(&self, scale: f64) {
        if self.scale.replace(scale) != scale {
            self.update_preview();
        }
    }
    pub fn current_index(&self) -> i32 {
        self.current.get()
    }
    pub fn filter(&self) -> String {
        self.filter.borrow().clone()
    }
    pub fn set_filter(&self, text: &str) {
        if *self.filter.borrow() == text {
            return;
        }
        self.filter.replace(text.into());
        self.history.model().set_filter_text(text);
        self.current.set(0);
        self.update_preview();
    }
    pub fn reset(&self) {
        self.set_confirming_clear(false);
        self.set_filter("");
        self.history.model().set_filter_text("");
        self.current.set(0);
        self.pointer.set(None);
        self.images.reset_scale();
        self.update_preview();
    }
    pub fn select(&self, index: i32) {
        let count = self.history.model().count() as i32;
        if count > 0 {
            let i = index.clamp(0, count - 1);
            if self.current.replace(i) != i {
                self.update_preview();
            }
        }
    }
    pub fn is_confirming_clear(&self) -> bool {
        self.confirming.get()
    }
    pub fn set_confirming_clear(&self, confirming: bool) {
        self.confirming.set(confirming);
    }
    pub fn confirm_clear(&self) {
        self.history.clear();
        self.set_confirming_clear(false);
    }
    pub fn pointer_moved(&self, position: PointF) -> bool {
        self.pointer
            .replace(Some(position))
            .is_some_and(|p| p != position)
    }
    pub fn row_clicked(&self, row: i32) {
        self.history.paste(row);
    }
    pub fn preview_text(&self) -> Option<String> {
        let e = self.history.model().entry(self.current.get())?;
        (e.kind != Kind::Image).then_some(e.text)
    }
    pub fn empty_label(&self) -> Option<String> {
        let m = self.history.model();
        (m.count() == 0).then(|| {
            if m.history_empty() {
                tr("Clipboard Is Empty")
            } else {
                tr("No Results")
            }
        })
    }
    pub fn handle_key(&self, event: &KeyEvent, close: impl FnOnce()) -> bool {
        if self.confirming.get() {
            return match event.key {
                keys::ESCAPE => {
                    self.set_confirming_clear(false);
                    true
                }
                keys::RETURN | keys::KEYPAD_ENTER => {
                    self.confirm_clear();
                    true
                }
                _ => false,
            };
        }
        let current = self.current.get();
        let count = self.history.model().count() as i32;
        let shift = event.modifiers & SHIFT_MODIFIER != 0;
        match event.key {
            keys::ESCAPE => {
                if self.filter.borrow().is_empty() {
                    close();
                } else {
                    self.set_filter("");
                }
            }
            keys::UP => self.select(current - 1),
            keys::DOWN => self.select(current + 1),
            keys::PAGE_UP => self.select(current - PAGE_ROWS),
            keys::PAGE_DOWN => self.select(current + PAGE_ROWS),
            keys::HOME => self.select(0),
            keys::END => self.select(count - 1),
            keys::RETURN | keys::KEYPAD_ENTER => {
                if count > 0 {
                    if shift {
                        self.history.copy(current);
                    } else {
                        self.history.paste(current);
                    }
                }
            }
            keys::DELETE => {
                if shift {
                    if !self.history.model().history_empty() {
                        self.set_confirming_clear(true);
                    }
                } else if count > 0 {
                    self.history.remove(current);
                    self.select(current.min(self.history.model().count() as i32 - 1));
                }
            }
            _ => return false,
        }
        true
    }
}
/// The content host supplies the current toolkit theme at frame boundaries;
/// it passes its production panel frame to this same shell window.
pub struct ClipboardPicker {
    this: Weak<Self>,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    window: RefCell<ShellWindowSurface>,
    id: SurfaceId,
    pub state: PickerState,
    reset_sub: RefCell<Subscription>,
    had_keyboard: Cell<bool>,
    glass_dark: Cell<Option<bool>>,
    theme: Rc<dyn Fn() -> Theme>,
    seat_observer: Cell<Option<SeatObserverId>>,
    manager_observer: Cell<Option<ManagerObserverId>>,
}
impl ClipboardPicker {
    pub fn new(
        t: &mut SurfaceHierarchy,
        dispatcher: SurfaceDispatcher,
        manager: Rc<WindowManager>,
        token: u64,
        history: Rc<ClipboardHistory>,
        theme: Rc<dyn Fn() -> Theme>,
    ) -> Option<Rc<Self>> {
        let mut window = ShellWindowSurface::new(
            t,
            dispatcher.clone(),
            manager.clone(),
            token,
            WindowRole::Picker,
        )?;
        window.set_size(t, Size::new(WIDTH, HEIGHT));
        let id = window.surface();
        let picker = Rc::new_cyclic(|w| Self {
            this: w.clone(),
            dispatcher,
            manager: manager.clone(),
            window: RefCell::new(window),
            id,
            state: PickerState::new(history.clone()),
            reset_sub: Default::default(),
            had_keyboard: Default::default(),
            glass_dark: Default::default(),
            theme,
            seat_observer: Default::default(),
            manager_observer: Default::default(),
        });
        let weak = picker.this.clone();
        *picker.reset_sub.borrow_mut() = history.model().signals.model_reset.connect(move |()| {
            if let Some(p) = weak.upgrade() {
                p.state.images.model_changed();
                p.state.update_preview();
            }
        });
        picker.state.update_preview();
        let weak = picker.this.clone();
        let close: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(p) = weak.upgrade() {
                p.close_when_idle();
            }
        });
        picker
            .window
            .borrow()
            .set_close_callback(Some(close.clone()));
        *history.close_picker.borrow_mut() = Some(close);
        let weak = picker.this.clone();
        *history.toggle_picker.borrow_mut() = Some(Rc::new(move || {
            if let Some(p) = weak.upgrade() {
                let weak = p.this.clone();
                p.dispatcher.mutate_when_idle(move |t| {
                    if let Some(p) = weak.upgrade() {
                        p.toggle(t);
                    }
                });
            }
        }));
        let weak = Rc::downgrade(&manager);
        *history.send_paste.borrow_mut() = Some(Rc::new(move || {
            if let Some(m) = weak.upgrade() {
                m.send_paste();
            }
        }));
        let obs: Rc<dyn WindowManagerObserver> = picker.clone();
        picker
            .manager_observer
            .set(Some(manager.add_observer(&obs)));
        if let Some(seat) = manager.seat() {
            let obs: Rc<dyn SeatObserver> = picker.clone();
            picker.seat_observer.set(Some(seat.add_observer(&obs)));
        }
        picker.apply_glass(t);
        Some(picker)
    }
    pub fn is_open(&self) -> bool {
        self.window.borrow().shown()
    }
    pub fn window(&self) -> &RefCell<ShellWindowSurface> {
        &self.window
    }
    pub fn surface(&self) -> SurfaceId {
        self.id
    }
    pub fn geometry(&self) -> Rect {
        let outputs = self.manager.output_areas();
        let first = outputs
            .iter()
            .find(|o| o.name.is_empty())
            .or_else(|| outputs.first());
        geometry(first.map(|o| self.manager.resting_work_area_for_output(o.bounds)))
    }
    fn place(&self, t: &mut SurfaceHierarchy) {
        self.window.borrow_mut().set_geometry(t, self.geometry());
    }
    pub fn apply_glass(&self, t: &mut SurfaceHierarchy) {
        let scale = self.window.borrow().embedded_window().borrow().scale();
        self.state.set_scale(scale);
        let dark = (self.theme)().dark_mode;
        if self.glass_dark.replace(Some(dark)) == Some(dark) {
            return;
        }
        let glass = if dark {
            popup_glass(0.10, 0.10, 0.11, 0.75)
        } else {
            popup_glass(0.90, 0.90, 0.92, 0.72)
        };
        self.window.borrow().set_background_blur(
            t,
            Rect::new(0, 0, WIDTH, HEIGHT),
            CARD_RADIUS,
            glass,
            Path::default(),
        );
    }
    pub fn open(&self, t: &mut SurfaceHierarchy) {
        if self.is_open() {
            return;
        }
        self.had_keyboard.set(false);
        self.place(t);
        self.apply_glass(t);
        self.state.reset();
        self.window.borrow_mut().show(t);
    }
    pub fn close(&self, t: &mut SurfaceHierarchy) {
        self.had_keyboard.set(false);
        self.window.borrow_mut().hide(t);
    }
    fn close_when_idle(&self) {
        let weak = self.this.clone();
        self.dispatcher.mutate_when_idle(move |t| {
            if let Some(p) = weak.upgrade() {
                p.close(t);
            }
        });
    }
    pub fn toggle(&self, t: &mut SurfaceHierarchy) {
        if self.is_open() {
            self.close(t);
        } else {
            self.open(t);
        }
    }
    pub fn handle_key(&self, event: &KeyEvent) -> bool {
        self.state.handle_key(event, || self.close_when_idle())
    }
}
impl WindowManagerObserver for ClipboardPicker {
    fn on_outputs_changed(&self, t: &mut SurfaceHierarchy) {
        if self.is_open() {
            self.place(t);
        }
    }
}
impl SeatObserver for ClipboardPicker {
    fn on_surface_focused(
        &self,
        _: &Seat,
        _: &mut SurfaceHierarchy,
        focus: Option<SurfaceId>,
        lost: Option<SurfaceId>,
    ) {
        if focus == Some(self.id) {
            self.had_keyboard.set(true);
        } else if lost == Some(self.id) && self.had_keyboard.replace(false) {
            self.close_when_idle();
        }
    }
}
impl Drop for ClipboardPicker {
    fn drop(&mut self) {
        if let Some(id) = self.manager_observer.take() {
            self.manager.remove_observer(id);
        }
        if let Some(seat) = self.manager.seat()
            && let Some(id) = self.seat_observer.take()
        {
            seat.remove_observer(id);
        }
        self.state.history.close_picker.take();
        self.state.history.toggle_picker.take();
        self.state.history.send_paste.take();
        self.window.get_mut().set_close_callback(None);
    }
}
