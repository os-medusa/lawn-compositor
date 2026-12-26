// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! ClipboardPicker native shell window owns the source view state and Toolkit host.
//! No synthetic content buffer or replacement renderer is attached.
use super::clipboard_history::ClipboardHistory;
pub use super::clipboard_picker_view::{
    CARD_RADIUS, ClipboardPickerView as PickerState, HEIGHT, PAGE_ROWS, WIDTH,
};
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
    base::geometry::{Rect, Size},
    ui::{event::KeyEvent, path::Path, theme::Theme},
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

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

/// The content host supplies the current toolkit theme at frame boundaries;
/// it passes its production panel frame to this same shell window.
pub struct ClipboardPicker {
    this: Weak<Self>,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    window: Rc<RefCell<ShellWindowSurface>>,
    id: SurfaceId,
    pub state: Rc<PickerState>,
    had_keyboard: Cell<bool>,
    glass_dark: Cell<Option<bool>>,
    pending_painted_dark: Cell<Option<bool>>,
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
            window: Rc::new(RefCell::new(window)),
            id,
            state: PickerState::new(history.clone()),
            had_keyboard: Default::default(),
            glass_dark: Default::default(),
            pending_painted_dark: Default::default(),
            theme,
            seat_observer: Default::default(),
            manager_observer: Default::default(),
        });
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
                let Some(epoch) = p.state.history().admission_epoch() else {
                    return;
                };
                let weak = p.this.clone();
                p.dispatcher.mutate_when_idle(move |t| {
                    if let Some(p) = weak
                        .upgrade()
                        .filter(|p| p.state.history().admitted_at(epoch))
                    {
                        p.toggle(t);
                    }
                });
            }
        }));
        let weak = Rc::downgrade(&manager);
        *history.send_paste.borrow_mut() = Some(Rc::new(move |valid| {
            if let Some(m) = weak.upgrade() {
                m.send_paste_guarded(valid);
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
    pub fn window(&self) -> &Rc<RefCell<ShellWindowSurface>> {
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
        self.apply_glass_for_dark(t, (self.theme)().dark_mode);
    }
    fn apply_glass_for_dark(&self, t: &mut SurfaceHierarchy, dark: bool) {
        let scale = self.window.borrow().embedded_window().borrow().scale();
        self.state.set_scale(scale);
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
    /// Source ClipboardPickerView::onPainted. The GPUI paint callback
    /// supplies its current Toolkit dark mode, avoiding a nested App
    /// access via the theme provider. Coalesce queued paints and use the
    /// exact source window, only after the compositor's frame borrow ends.
    #[cfg(feature = "gpui-content")]
    pub(super) fn content_painted(&self, dark: bool) {
        if self.pending_painted_dark.replace(Some(dark)).is_some() {
            return;
        }
        let weak = self.this.clone();
        self.dispatcher.mutate_when_idle(move |t| {
            let Some(picker) = weak.upgrade() else {
                return;
            };
            let Some(dark) = picker.pending_painted_dark.take() else {
                return;
            };
            if picker.is_open() {
                picker.apply_glass_for_dark(t, dark);
            }
        });
    }
    pub fn open(&self, t: &mut SurfaceHierarchy) {
        if self.is_open() || self.state.history().admission_epoch().is_none() {
            return;
        }
        self.had_keyboard.set(false);
        self.pending_painted_dark.set(None);
        self.place(t);
        self.apply_glass(t);
        self.state.reset_with_theme(&(self.theme)());
        self.window.borrow_mut().show(t);
    }
    pub fn close(&self, t: &mut SurfaceHierarchy) {
        self.pending_painted_dark.set(None);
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
        self.state.history().close_picker.take();
        self.state.history().toggle_picker.take();
        self.state.history().send_paste.take();
        // The native host only stores a Weak window. If an in-flight source
        // callback still borrows it, its close callback already holds Weak<Self>
        // and cannot revive the destroyed picker.
        if let Ok(window) = self.window.try_borrow() {
            window.set_close_callback(None);
        }
    }
}
