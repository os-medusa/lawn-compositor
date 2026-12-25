// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/ash/wm/window_cycle/window_cycle_controller.cc,
// window_cycle_list.cc and window_cycle_event_filter.cc
// Revision: 8abbac30b9cf2fe976422c58c000c94685648b65
//! Source Cutefish adaptation: one entry per application, not per window.
use super::{
    window::{Window, WindowHost},
    window_manager::{ManagerObserverId, WindowManager},
    window_manager_observer::WindowManagerObserver,
};
use crate::compositor::sub_surface::SurfaceHierarchy;
use lawn_toolkit::base::{geometry::PointF, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};
use xkbcommon::xkb::keysyms::{
    KEY_Escape as KEY_ESCAPE, KEY_Left as KEY_LEFT, KEY_Right as KEY_RIGHT, KEY_grave as KEY_GRAVE,
    KEY_h as KEY_H, KEY_q as KEY_Q,
};
pub const SHOW_DELAY_MS: u64 = 150;
pub const MOUSE_MOVEMENT_THRESHOLD: f64 = 5.;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Forward,
    Backward,
}
pub trait WindowCycleView {
    fn show_window_cycle(&self, entries: &[Rc<Window>], selected: usize, output: &str);
    fn select_window_cycle_entry(&self, index: usize);
    fn hide_window_cycle(&self);
    fn window_cycle_view_contains(&self, location: PointF) -> bool;
    fn window_cycle_entry_at(&self, location: PointF) -> i32;
}
#[derive(Clone)]
struct Entry {
    id: u64,
    window: Weak<Window>,
}
impl Entry {
    fn new(w: &Window) -> Self {
        Self {
            id: w.id(),
            window: w.reference(),
        }
    }
}
pub struct WindowCycleController {
    manager: Weak<WindowManager>,
    observer: Cell<Option<ManagerObserverId>>,
    view: RefCell<Option<Weak<dyn WindowCycleView>>>,
    output_resolver: RefCell<Option<Rc<dyn Fn() -> String>>>,
    show_timer: Rc<Timer>,
    cycling: Cell<bool>,
    applications: RefCell<Vec<Vec<Entry>>>,
    current_index: Cell<usize>,
    view_shown: Cell<bool>,
    pointer_origin: Cell<Option<PointF>>,
}
impl WindowCycleController {
    pub fn new(manager: &Rc<WindowManager>) -> Rc<Self> {
        let timer = Timer::new(manager.event_loop());
        timer.set_single_shot(true);
        timer.set_interval(Duration::from_millis(SHOW_DELAY_MS));
        let this = Rc::new(Self {
            manager: Rc::downgrade(manager),
            observer: Cell::new(None),
            view: RefCell::default(),
            output_resolver: RefCell::default(),
            show_timer: timer.clone(),
            cycling: Cell::new(false),
            applications: RefCell::default(),
            current_index: Cell::new(0),
            view_shown: Cell::new(false),
            pointer_origin: Cell::new(None),
        });
        let observer: Rc<dyn WindowManagerObserver> = this.clone();
        this.observer.set(Some(manager.add_observer(&observer)));
        let weak = Rc::downgrade(&this);
        timer.on_timeout(move |_| {
            if let Some(c) = weak.upgrade() {
                c.show_view();
            }
        });
        this
    }
    pub fn can_cycle(&self) -> bool {
        self.manager
            .upgrade()
            .is_some_and(|m| m.allows_activation() && m.event_handler().dragged_window().is_none())
    }
    pub fn handle_cycle_window(&self, t: &mut SurfaceHierarchy, direction: Direction) {
        if !self.can_cycle() {
            return;
        }
        let starting = !self.cycling.get();
        if starting {
            self.start_cycling(t);
        }
        self.step(direction, starting);
    }
    pub fn is_cycling(&self) -> bool {
        self.cycling.get()
    }
    pub fn complete_cycling(&self, t: &mut SurfaceHierarchy) {
        if self.is_cycling() {
            self.stop_cycling(t, true);
        }
    }
    pub fn cancel_cycling(&self, t: &mut SurfaceHierarchy) {
        if self.is_cycling() {
            self.stop_cycling(t, false);
        }
    }
    fn view(&self) -> Option<Rc<dyn WindowCycleView>> {
        self.view.borrow().as_ref()?.upgrade()
    }
    pub fn set_view(&self, view: Option<&Rc<dyn WindowCycleView>>) {
        let replacement = view.map(Rc::downgrade);
        if match (&*self.view.borrow(), &replacement) {
            (None, None) => true,
            (Some(a), Some(b)) => a.ptr_eq(b),
            _ => false,
        } {
            return;
        }
        self.hide_view();
        self.view.replace(replacement);
        if self.is_cycling() && !self.show_timer.is_active() {
            self.show_view();
        }
    }
    /// Source DisplayManager outputForView is an applied-display lookup.
    /// Until that owner is ported, callers provide it; no display owner
    /// means the source empty output name.
    pub fn set_output_resolver(&self, resolver: Option<Rc<dyn Fn() -> String>>) {
        self.output_resolver.replace(resolver);
    }
    pub fn entries(&self) -> Vec<Rc<Window>> {
        self.applications
            .borrow()
            .iter()
            .filter_map(|a| a.first()?.window.upgrade())
            .collect()
    }
    pub fn selected_index(&self) -> usize {
        self.current_index.get()
    }
    pub fn is_view_shown(&self) -> bool {
        self.view_shown.get()
    }
    pub fn show_view_now_for_testing(&self) {
        self.show_timer.stop();
        self.show_view();
    }
    fn selected(&self) -> Option<Rc<Window>> {
        self.applications
            .borrow()
            .get(self.current_index.get())?
            .first()?
            .window
            .upgrade()
    }
    pub fn on_key(&self, t: &mut SurfaceHierarchy, keysym: u32, pressed: bool) -> bool {
        if !self.is_cycling() {
            return false;
        }
        if !pressed {
            return true;
        }
        match keysym {
            KEY_ESCAPE => self.cancel_cycling(t),
            KEY_GRAVE | KEY_LEFT => self.step(Direction::Backward, false),
            KEY_RIGHT => self.step(Direction::Forward, false),
            KEY_Q => {
                if let (Some(m), Some(w)) = (self.manager.upgrade(), self.selected()) {
                    m.quit_application(t, Some(&w));
                }
            }
            KEY_H => {
                if let (Some(m), Some(w)) = (self.manager.upgrade(), self.selected()) {
                    if w.is_hidden() {
                        m.unhide_application(t, Some(&w));
                    } else {
                        m.hide_application(t, Some(&w));
                    }
                }
            }
            _ => {}
        }
        true
    }
    pub fn on_pointer_motion(&self, location: PointF) {
        if !self.is_cycling() || !self.is_view_shown() {
            return;
        }
        if let Some(origin) = self.pointer_origin.get() {
            let moved = location - origin;
            if moved.x.hypot(moved.y) <= MOUSE_MOVEMENT_THRESHOLD {
                return;
            }
            self.pointer_origin.set(None);
        }
        let Some(view) = self.view() else {
            return;
        };
        let index = view.window_cycle_entry_at(location);
        if index < 0
            || index as usize >= self.applications.borrow().len()
            || index as usize == self.current_index.get()
        {
            return;
        }
        self.current_index.set(index as usize);
        view.select_window_cycle_entry(index as usize);
    }
    pub fn on_pointer_button_pressed(&self, t: &mut SurfaceHierarchy, location: PointF) -> bool {
        if !self.is_cycling() {
            return false;
        }
        if !self.is_view_shown() {
            self.complete_cycling(t);
            return false;
        }
        if let Some(view) = self.view() {
            let index = view.window_cycle_entry_at(location);
            if index >= 0 && (index as usize) < self.applications.borrow().len() {
                self.current_index.set(index as usize);
                self.complete_cycling(t);
            }
        }
        true
    }
    fn start_cycling(&self, t: &SurfaceHierarchy) {
        let Some(m) = self.manager.upgrade() else {
            return;
        };
        let mut groups: Vec<Vec<Entry>> = Vec::new();
        for window in m.mru_tracker().build_window_list_for_cycling(t) {
            if let Some(app) = groups.iter_mut().find(|group| {
                group
                    .first()
                    .and_then(|e| e.window.upgrade())
                    .is_some_and(|first| m.belongs_to_application(t, &window, &first))
            }) {
                app.push(Entry::new(&window));
            } else {
                groups.push(vec![Entry::new(&window)]);
            }
        }
        self.applications.replace(groups);
        self.current_index.set(0);
        self.cycling.set(true);
        self.pointer_origin
            .set(m.seat().map(|s| s.pointer_location()));
        let _ = self.show_timer.start();
    }
    fn step(&self, direction: Direction, starting: bool) {
        let count = self.applications.borrow().len();
        if count == 0 {
            return;
        }
        let mut offset = match direction {
            Direction::Forward => 1isize,
            Direction::Backward => -1,
        };
        if starting && direction == Direction::Forward {
            if let Some(m) = self.manager.upgrade() {
                let active = m.activation().active_window();
                let first = self.applications.borrow()[0].clone();
                if !first.iter().filter_map(|e| e.window.upgrade()).any(|w| {
                    active.as_ref().is_some_and(|a| {
                        m.activation()
                            .activatable_for(&w)
                            .is_some_and(|target| target.id() == a.id())
                    })
                }) {
                    offset = 0;
                    self.current_index.set(0);
                }
            }
        }
        let index =
            (self.current_index.get() as isize + offset).rem_euclid(count as isize) as usize;
        if index == self.current_index.get() && !starting {
            return;
        }
        self.current_index.set(index);
        if self.is_view_shown() {
            if let Some(view) = self.view() {
                view.select_window_cycle_entry(index);
            }
        }
    }
    fn stop_cycling(&self, t: &mut SurfaceHierarchy, accept: bool) {
        self.cycling.set(false);
        self.show_timer.stop();
        self.hide_view();
        let groups = self.applications.take();
        if accept {
            if let Some(group) = groups.get(self.current_index.get()) {
                self.switch_to_application(
                    t,
                    &group
                        .iter()
                        .filter_map(|e| e.window.upgrade())
                        .collect::<Vec<_>>(),
                );
            }
        }
    }
    fn switch_to_application(&self, t: &mut SurfaceHierarchy, windows: &[Rc<Window>]) {
        let (Some(m), Some(first)) = (self.manager.upgrade(), windows.first()) else {
            return;
        };
        m.unhide_application(t, Some(first));
        for window in m.windows() {
            if windows.iter().any(|w| w.id() == window.id()) && !window.state().is_minimized() {
                m.raise(t, &window);
            }
        }
        let target = windows
            .iter()
            .find(|w| !w.state().is_minimized())
            .unwrap_or(first);
        if target.state().is_minimized() {
            target.restore(t);
        }
        m.activation().activate(t, Some(target));
    }
    fn show_view(&self) {
        if !self.is_cycling() || self.applications.borrow().is_empty() {
            return;
        }
        let Some(view) = self.view() else {
            return;
        };
        let output = self
            .output_resolver
            .borrow()
            .clone()
            .map(|resolve| resolve())
            .unwrap_or_default();
        self.view_shown.set(true);
        view.show_window_cycle(&self.entries(), self.current_index.get(), &output);
    }
    fn hide_view(&self) {
        if self.view_shown.replace(false) {
            if let Some(view) = self.view() {
                view.hide_window_cycle();
            }
        }
    }
}
impl WindowManagerObserver for WindowCycleController {
    fn on_window_removed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if !self.is_cycling() {
            return;
        }
        let mut apps = self.applications.borrow_mut();
        let Some(index) = apps
            .iter()
            .position(|group| group.iter().any(|e| e.id == w.id()))
        else {
            return;
        };
        apps[index].retain(|e| e.id != w.id());
        if !apps[index].is_empty() {
            drop(apps);
            if self.is_view_shown() {
                self.show_view();
            }
            return;
        }
        apps.remove(index);
        let len = apps.len();
        drop(apps);
        if len == 0 {
            self.stop_cycling(t, false);
            return;
        }
        if index < self.current_index.get() || self.current_index.get() >= len {
            self.current_index.set(self.current_index.get() - 1);
        }
        if self.is_view_shown() {
            self.show_view();
        }
    }
}
impl Drop for WindowCycleController {
    fn drop(&mut self) {
        self.show_timer.stop();
        if let (Some(m), Some(id)) = (self.manager.upgrade(), self.observer.take()) {
            m.remove_observer(id);
        }
    }
}
