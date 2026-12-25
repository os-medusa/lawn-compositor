// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::task_windows::{TaskWindow, TaskWindowSignals, TaskWindows};
use crate::{
    compositor::{
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    wm::{
        types::WindowStateType,
        window::{Window, WindowObserverId},
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
        window_observer::WindowObserver,
    },
};
use lawn_toolkit::{base::geometry::Rect, ui::bitmap::Bitmap};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};

struct Observed {
    window: Weak<Window>,
    observer: WindowObserverId,
    surface: Option<(SurfaceId, ObserverId)>,
}
pub struct WmTaskWindows {
    this: Weak<Self>,
    manager: Rc<WindowManager>,
    observed: RefCell<BTreeMap<u64, Observed>>,
    order: RefCell<Vec<u64>>,
    windows: RefCell<BTreeMap<u64, TaskWindow>>,
    history: RefCell<Vec<u64>>,
    active: Cell<u64>,
    manager_observer: Cell<Option<ManagerObserverId>>,
    signals: TaskWindowSignals,
}
impl WmTaskWindows {
    pub fn new(t: &mut SurfaceHierarchy, manager: Rc<WindowManager>) -> Rc<Self> {
        let tasks = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            manager,
            observed: RefCell::default(),
            order: RefCell::default(),
            windows: RefCell::default(),
            history: RefCell::default(),
            active: Cell::new(0),
            manager_observer: Cell::new(None),
            signals: TaskWindowSignals::default(),
        });
        let obs: Rc<dyn WindowManagerObserver> = tasks.clone();
        tasks
            .manager_observer
            .set(Some(tasks.manager.add_observer(&obs)));
        let mut existing = tasks.manager.windows();
        existing.sort_by_key(|w| w.id());
        for w in existing {
            if !w.is_shell_window() && !w.is_popup() {
                tasks.observe(t, &w);
            }
        }
        tasks.update_active_window(t);
        tasks
    }
    fn resolve(&self, id: u64) -> Option<Rc<Window>> {
        if self.windows.borrow().contains_key(&id) {
            self.manager.window_by_id(id)
        } else {
            None
        }
    }
    fn observe(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if self.observed.borrow().contains_key(&w.id()) {
            return;
        }
        let Some(this) = self.this.upgrade() else {
            return;
        };
        let Some(window) = self.manager.window_by_id(w.id()) else {
            return;
        };
        let obs: Rc<dyn WindowObserver> = this.clone();
        let observer = w.add_observer(&obs);
        let surface = w.root_surface().and_then(|s| {
            let obs: Rc<dyn SurfaceObserver> = this;
            t.add_surface_observer(s, &obs).map(|id| (s, id))
        });
        self.observed.borrow_mut().insert(
            w.id(),
            Observed {
                window: Rc::downgrade(&window),
                observer,
                surface,
            },
        );
        self.refresh(t, w);
    }
    fn forget(&self, t: &mut SurfaceHierarchy, w: &Window) {
        let Some(obs) = self.observed.borrow_mut().remove(&w.id()) else {
            return;
        };
        w.remove_observer(obs.observer);
        if let Some((s, id)) = obs.surface {
            t.remove_surface_observer(s, id);
        }
        let id = w.id();
        let removed = self.windows.borrow_mut().remove(&id).is_some();
        if removed {
            self.order.borrow_mut().retain(|v| *v != id);
            self.history.borrow_mut().retain(|v| *v != id);
            self.signals.window_removed.emit(id);
        }
        self.update_active_window(t);
    }
    fn describe(&self, t: &SurfaceHierarchy, w: &Window) -> TaskWindow {
        let state = w.state_type();
        let mut info = TaskWindow {
            id: w.id(),
            app_id: w.application_id(),
            title: w.title(),
            icon_file: w.icon_file(),
            pid: w.process_id(),
            parent: w.transient_parent().map_or(0, |w| w.id()),
            geometry: w.bounds(),
            skip_taskbar: w.skip_taskbar(t),
            minimized: state == WindowStateType::Minimized,
            maximized: state == WindowStateType::Maximized,
            fullscreen: state == WindowStateType::Fullscreen,
            hidden: w.is_hidden(),
            responsive: w.is_responsive(),
            ..Default::default()
        };
        if let Some(surface) = w.root_surface().and_then(|s| t.surface(s)) {
            info.menu_service = surface.menu_address().service.clone();
            info.menu_path = surface.menu_address().path.clone();
            info.gtk_menu = surface.gtk_menu_address().clone();
            info.main_menu = surface.main_menu().cloned();
            info.dock_menu = surface.dock_menu().cloned();
        }
        info
    }
    fn refresh(&self, t: &mut SurfaceHierarchy, w: &Window) {
        let id = w.id();
        let info = self.describe(t, w);
        let changes = self.windows.borrow().get(&id).map(|old| old.changes(&info));
        match changes {
            None => {
                self.windows.borrow_mut().insert(id, info);
                self.order.borrow_mut().push(id);
                self.signals.window_added.emit(id);
                self.update_active_window(t);
            }
            Some(0) => {}
            Some(bits) => {
                self.windows.borrow_mut().insert(id, info);
                self.signals.window_changed.emit((id, bits));
            }
        }
    }
    fn update_active_window(&self, t: &SurfaceHierarchy) {
        let mut window = self.manager.activation().active_window();
        while let Some(parent) = window.as_ref().and_then(|w| w.transient_parent()) {
            window = Some(parent);
        }
        let id = {
            let mut history = self.history.borrow_mut();
            let windows = self.windows.borrow();
            history.retain(|id| windows.get(id).is_some_and(TaskWindow::is_task_list_window));
            match window {
                None => history.clear(),
                Some(w) if w.is_shell_window() || w.is_popup() => history.clear(),
                Some(w) if !w.skip_taskbar(t) && windows.contains_key(&w.id()) => {
                    history.retain(|id| *id != w.id());
                    history.insert(0, w.id());
                }
                _ => {}
            }
            history.first().copied().unwrap_or(0)
        };
        if self.active.replace(id) != id {
            self.signals.active_window_changed.emit(id);
        }
    }
    fn announced(&self, w: &Window) -> bool {
        self.windows.borrow().contains_key(&w.id())
    }
    fn from_surface(&self, t: &SurfaceHierarchy, s: SurfaceId) -> Option<Rc<Window>> {
        let w = self.manager.window_for_surface(t, s)?;
        if w.root_surface() == Some(s) && self.observed.borrow().contains_key(&w.id()) {
            Some(w)
        } else {
            None
        }
    }
}
impl TaskWindows for WmTaskWindows {
    fn windows(&self) -> Vec<u64> {
        self.order.borrow().clone()
    }
    fn window(&self, id: u64) -> Option<TaskWindow> {
        self.windows.borrow().get(&id).cloned()
    }
    fn active_window(&self) -> u64 {
        self.active.get()
    }
    fn minimized_snapshot(&self, id: u64) -> Option<Bitmap<'static>> {
        let w = self.resolve(id)?;
        if w.state_type() != WindowStateType::Minimized {
            return None;
        }
        let bitmap = w.minimized_snapshot();
        (!bitmap.is_null()).then_some(bitmap)
    }
    fn signals(&self) -> &TaskWindowSignals {
        &self.signals
    }
    fn activate(&self, t: &mut SurfaceHierarchy, id: u64) {
        let Some(w) = self.resolve(id) else {
            return;
        };
        self.manager.unhide_application(t, Some(&w));
        if let Some(w) = self.resolve(id) {
            w.set_hidden(t, false);
        }
        if let Some(w) = self.resolve(id)
            && w.state_type() == WindowStateType::Minimized
        {
            w.restore(t);
        }
        if let Some(w) = self.resolve(id) {
            self.manager.activation().activate(t, Some(&w));
        }
    }
    fn minimize(&self, t: &mut SurfaceHierarchy, id: u64) {
        if let Some(w) = self.resolve(id) {
            w.minimize(t);
        }
    }
    fn set_hidden(&self, t: &mut SurfaceHierarchy, id: u64, hidden: bool) {
        if let Some(w) = self.resolve(id) {
            w.set_hidden(t, hidden);
        }
    }
    fn close(&self, id: u64) {
        if let Some(w) = self.resolve(id) {
            w.request_close();
        }
    }
    fn quit_application(&self, t: &mut SurfaceHierarchy, id: u64) {
        if let Some(w) = self.resolve(id) {
            self.manager.quit_application(t, Some(&w));
        }
    }
    fn hide_application(&self, t: &mut SurfaceHierarchy, id: u64) {
        if let Some(w) = self.resolve(id) {
            self.manager.hide_application(t, Some(&w));
        }
    }
    fn hide_other_applications(&self, t: &mut SurfaceHierarchy, keep: u64) {
        let w = self.resolve(keep);
        self.manager.hide_other_applications(t, w.as_deref());
    }
}
impl WindowManagerObserver for WmTaskWindows {
    fn on_window_added(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if !w.is_shell_window() && !w.is_popup() {
            self.observe(t, w);
        }
    }
    fn on_window_removed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.forget(t, w);
    }
    fn on_active_window_changed(&self, t: &mut SurfaceHierarchy, _: Option<&Window>) {
        self.update_active_window(t);
    }
}
impl WindowObserver for WmTaskWindows {
    fn on_window_bounds_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: Rect) {
        self.refresh(t, w);
    }
    fn on_window_state_type_changed(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        _: WindowStateType,
    ) {
        self.refresh(t, w);
    }
    fn on_window_activation_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: bool) {
        self.refresh(t, w);
    }
    fn on_window_transient_parent_changed(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        _: Option<&Window>,
    ) {
        self.refresh(t, w);
    }
    fn on_window_responsive_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.refresh(t, w);
    }
    fn on_window_application_id_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.refresh(t, w);
        self.update_active_window(t);
    }
    fn on_window_icon_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.refresh(t, w);
    }
    fn on_window_title_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.refresh(t, w);
    }
    fn on_window_hidden_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.refresh(t, w);
    }
    fn on_window_minimized_snapshot_changed(&self, _: &mut SurfaceHierarchy, w: &Window) {
        if self.announced(w) {
            self.signals.minimized_snapshot_changed.emit(w.id());
        }
    }
    fn on_window_minimize_landed(&self, _: &mut SurfaceHierarchy, w: &Window) {
        if self.announced(w) {
            self.signals.minimize_landed.emit(w.id());
        }
    }
    fn on_window_restore_finished(&self, _: &mut SurfaceHierarchy, w: &Window) {
        if self.announced(w) {
            self.signals.restore_finished.emit(w.id());
        }
    }
    fn on_window_destroying(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.forget(t, w);
    }
}
impl SurfaceObserver for WmTaskWindows {
    fn on_surface_destroying(&self, t: &mut SurfaceHierarchy, s: SurfaceId) {
        for observed in self.observed.borrow_mut().values_mut() {
            if observed.surface.is_some_and(|(surface, _)| surface == s) {
                let (_, id) = observed.surface.take().unwrap();
                t.remove_surface_observer(s, id);
            }
        }
    }
    fn on_surface_menu_changed(&self, t: &mut SurfaceHierarchy, s: SurfaceId) {
        if let Some(w) = self.from_surface(t, s) {
            self.refresh(t, &w);
        }
    }
    fn on_surface_window_hints_changed(&self, t: &mut SurfaceHierarchy, s: SurfaceId) {
        if let Some(w) = self.from_surface(t, s) {
            self.refresh(t, &w);
            self.update_active_window(t);
        }
    }
}
impl Drop for WmTaskWindows {
    fn drop(&mut self) {
        if let Some(id) = self.manager_observer.take() {
            self.manager.remove_observer(id);
        }
        for observed in self.observed.get_mut().values() {
            if let Some(w) = observed.window.upgrade() {
                w.remove_observer(observed.observer);
            }
        }
        // Surface registrations are weak and prune on next dispatch. No
        // recursive hierarchy borrow during a callback or Drop.
    }
}
