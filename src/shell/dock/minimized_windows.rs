// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{dock_model::DockModel, dock_settings::DockSettings};
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    shell::common::{list_model::ListModelSignals, task_windows::TaskWindows},
};
use lawn_toolkit::{
    base::{event_loop::EventLoop, signal::Subscription, timer::Timer},
    ui::bitmap::Bitmap,
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::{Rc, Weak},
    time::Duration,
};

pub const LANDING_FALLBACK: Duration = Duration::from_millis(600);
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub id: u64,
    pub landed: bool,
    pub flown_in: bool,
}
pub struct MinimizedWindows {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    windows: Rc<dyn TaskWindows>,
    dock: Rc<DockModel>,
    settings: Rc<DockSettings>,
    entries: RefCell<Vec<Entry>>,
    hidden_minimized: RefCell<BTreeSet<u64>>,
    landing_timers: RefCell<BTreeMap<u64, Rc<Timer>>>,
    subscriptions: RefCell<Vec<Subscription>>,
    hide_launchpad: RefCell<Option<Rc<dyn Fn()>>>,
    on_restore: RefCell<Option<Rc<dyn Fn(u64)>>>,
    pub signals: ListModelSignals,
}
impl MinimizedWindows {
    pub fn new(
        ev: &Rc<EventLoop>,
        windows: Rc<dyn TaskWindows>,
        dock: Rc<DockModel>,
        settings: Rc<DockSettings>,
    ) -> Rc<Self> {
        let m = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            ev: ev.clone(),
            windows,
            dock,
            settings,
            entries: RefCell::default(),
            hidden_minimized: RefCell::default(),
            landing_timers: RefCell::default(),
            subscriptions: RefCell::default(),
            hide_launchpad: RefCell::default(),
            on_restore: RefCell::default(),
            signals: ListModelSignals::default(),
        });
        let signals = m.windows.signals();
        m.subscriptions
            .borrow_mut()
            .push(signals.window_added.connect({
                let weak = m.this.clone();
                move |id| {
                    if let Some(m) = weak.upgrade() {
                        m.update(id);
                    }
                }
            }));
        m.subscriptions
            .borrow_mut()
            .push(signals.window_changed.connect({
                let weak = m.this.clone();
                move |(id, _)| {
                    if let Some(m) = weak.upgrade() {
                        m.update(id);
                    }
                }
            }));
        m.subscriptions
            .borrow_mut()
            .push(signals.window_removed.connect({
                let weak = m.this.clone();
                move |id| {
                    if let Some(m) = weak.upgrade() {
                        m.remove(id, true);
                    }
                }
            }));
        m.subscriptions
            .borrow_mut()
            .push(signals.minimized_snapshot_changed.connect({
                let weak = m.this.clone();
                move |id| {
                    if let Some(m) = weak.upgrade() {
                        let row = m.index_of(id);
                        if row >= 0 {
                            m.signals.data_changed.emit((row, row));
                        }
                    }
                }
            }));
        m.subscriptions
            .borrow_mut()
            .push(signals.minimize_landed.connect({
                let weak = m.this.clone();
                move |id| {
                    if let Some(m) = weak.upgrade() {
                        m.set_landed(id);
                    }
                }
            }));
        m.subscriptions
            .borrow_mut()
            .push(m.settings.minimized_area_changed.connect({
                let weak = m.this.clone();
                move |_| {
                    if let Some(m) = weak.upgrade() {
                        m.on_minimized_area_changed();
                    }
                }
            }));
        m.subscriptions
            .borrow_mut()
            .push(m.dock.signals.data_changed.connect({
                let weak = m.this.clone();
                move |_| {
                    if let Some(m) = weak.upgrade() {
                        let count = m.count();
                        if count > 0 {
                            m.signals.data_changed.emit((0, count - 1));
                        }
                    }
                }
            }));
        for id in m.windows.windows() {
            m.update(id);
            m.set_landed(id);
        }
        m
    }
    pub fn entries(&self) -> Vec<Entry> {
        self.entries.borrow().clone()
    }
    pub fn count(&self) -> i32 {
        self.entries.borrow().len() as i32
    }
    fn index_of(&self, id: u64) -> i32 {
        self.entries
            .borrow()
            .iter()
            .position(|e| e.id == id)
            .map_or(-1, |row| row as i32)
    }
    pub fn contains(&self, id: u64) -> bool {
        self.index_of(id) >= 0
    }
    fn id_at(&self, row: i32) -> Option<u64> {
        self.entries.borrow().get(row as usize).map(|e| e.id)
    }
    pub fn title(&self, row: i32) -> String {
        self.id_at(row)
            .and_then(|id| self.windows.window(id))
            .map(|w| {
                if w.title.is_empty() {
                    w.app_id
                } else {
                    w.title
                }
            })
            .unwrap_or_default()
    }
    pub fn icon_name(&self, row: i32) -> String {
        self.id_at(row)
            .map_or_else(String::new, |id| self.dock.icon_name_for_window(id))
    }
    pub fn thumbnail(&self, row: i32) -> Option<Bitmap<'static>> {
        self.id_at(row)
            .and_then(|id| self.windows.minimized_snapshot(id))
    }
    pub fn aspect(&self, row: i32) -> f64 {
        let Some(w) = self.id_at(row).and_then(|id| self.windows.window(id)) else {
            return 1.;
        };
        if w.geometry.is_empty() {
            1.
        } else {
            f64::from(w.geometry.width()) / f64::from(w.geometry.height())
        }
    }
    pub fn set_hide_launchpad(&self, f: impl Fn() + 'static) {
        self.hide_launchpad.replace(Some(Rc::new(f)));
    }
    pub fn set_on_restore(&self, f: impl Fn(u64) + 'static) {
        self.on_restore.replace(Some(Rc::new(f)));
    }
    pub fn restore(&self, t: &mut SurfaceHierarchy, id: u64) {
        let f = self.hide_launchpad.borrow().clone();
        if let Some(f) = f {
            f();
        }
        self.windows.activate(t, id);
    }
    pub fn close(&self, id: u64) {
        self.windows.close(id);
    }
    pub fn move_row(&self, from: i32, to: i32) {
        if from == to || from < 0 || to < 0 || from >= self.count() || to >= self.count() {
            return;
        }
        let mut entries = self.entries.borrow_mut();
        let entry = entries.remove(from as usize);
        entries.insert(to as usize, entry);
        drop(entries);
        self.signals.row_moved.emit((from, to));
    }
    fn update(&self, id: u64) {
        let window = self.windows.window(id);
        let minimized = window
            .as_ref()
            .is_some_and(|w| w.is_task_list_window() && w.minimized);
        let row = self.index_of(id);
        let hidden = window.as_ref().is_some_and(|w| w.hidden);
        if minimized && hidden {
            self.hidden_minimized.borrow_mut().insert(id);
        } else if !minimized {
            self.hidden_minimized.borrow_mut().remove(&id);
        }
        if !minimized || hidden || !self.settings.minimized_area() {
            if row >= 0 {
                if !minimized && window.is_some() && !hidden && self.settings.minimized_area() {
                    let f = self.on_restore.borrow().clone();
                    if let Some(f) = f {
                        f(id);
                    }
                }
                self.remove(id, false);
            }
            return;
        }
        if row >= 0 {
            self.signals.data_changed.emit((row, row));
            return;
        }
        let landed = self.hidden_minimized.borrow_mut().remove(&id);
        self.append(id, landed);
    }
    fn append(&self, id: u64, landed: bool) {
        self.entries.borrow_mut().push(Entry {
            id,
            landed,
            flown_in: !landed,
        });
        self.signals.rows_inserted.emit((self.count() - 1, 1));
        if landed || !self.contains(id) {
            return;
        }
        let timer = Timer::new(&self.ev);
        timer.set_single_shot(true);
        let weak = self.this.clone();
        timer.on_timeout(move |_| {
            if let Some(m) = weak.upgrade() {
                m.set_landed(id);
            }
        });
        let _ = timer.start_with(LANDING_FALLBACK);
        self.landing_timers.borrow_mut().insert(id, timer);
    }
    fn on_minimized_area_changed(&self) {
        if !self.settings.minimized_area() {
            loop {
                let last = self.entries.borrow().last().copied();
                if let Some(e) = last {
                    self.remove(e.id, false);
                } else {
                    break;
                }
            }
            return;
        }
        for id in self.windows.windows() {
            if self
                .windows
                .window(id)
                .is_some_and(|w| w.is_task_list_window() && w.minimized && !w.hidden)
                && !self.contains(id)
            {
                self.append(id, true);
            }
        }
    }
    fn remove(&self, id: u64, closed: bool) {
        let window = self.windows.window(id);
        if window.as_ref().is_none_or(|w| !w.minimized) {
            self.hidden_minimized.borrow_mut().remove(&id);
        }
        let row = self.index_of(id);
        if row < 0 {
            return;
        }
        if !closed
            && window.is_some_and(|w| !w.minimized)
            && self.entries.borrow()[row as usize].landed
        {
            self.entries.borrow_mut()[row as usize].landed = false;
            self.signals.data_changed.emit((row, row));
        }
        self.landing_timers.borrow_mut().remove(&id);
        let row = self.index_of(id);
        if row < 0 {
            return;
        }
        self.entries.borrow_mut().remove(row as usize);
        self.signals.rows_removed.emit((row, 1));
    }
    fn set_landed(&self, id: u64) {
        self.landing_timers.borrow_mut().remove(&id);
        let row = self.index_of(id);
        if row < 0 || self.entries.borrow()[row as usize].landed {
            return;
        }
        self.entries.borrow_mut()[row as usize].landed = true;
        self.signals.data_changed.emit((row, row));
    }
}
