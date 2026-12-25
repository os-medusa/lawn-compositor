// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source ApplicationMenu when the optional session-bus import is unavailable.
// Native Cutefish main menus are owned by their existing Surface/MenuModel.
use crate::{
    compositor::{
        menu_model::{MenuModel, MenuRole, plain_menu_label},
        sub_surface::SurfaceHierarchy,
    },
    shell::common::{task_manager::TaskManager, task_windows::*},
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    i18n::tr,
    signal::{Signal, Subscription},
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};

pub struct ApplicationMenu {
    this: Weak<Self>,
    tasks: Rc<TaskManager>,
    desktop: Cell<bool>,
    title: RefCell<String>,
    menu: RefCell<Option<Rc<dyn MenuModel>>>,
    shown: Cell<bool>,
    update_timer: Rc<Timer>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub switched: Signal<()>,
    pub title_changed: Signal<()>,
}
impl ApplicationMenu {
    pub fn new(ev: &Rc<EventLoop>, tasks: Rc<TaskManager>) -> Rc<Self> {
        let this = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            tasks,
            desktop: Cell::new(false),
            title: RefCell::default(),
            menu: RefCell::default(),
            shown: Cell::new(false),
            update_timer: Timer::new(ev),
            subscriptions: RefCell::default(),
            switched: Signal::default(),
            title_changed: Signal::default(),
        });
        this.update_timer.set_single_shot(true);
        let weak = this.this.clone();
        this.update_timer.on_timeout(move |_| {
            if let Some(this) = weak.upgrade() {
                this.update();
            }
        });
        let signals = this.windows().signals();
        let weak = this.this.clone();
        this.subscriptions
            .borrow_mut()
            .push(signals.active_window_changed.connect(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.schedule_update();
                }
            }));
        let weak = this.this.clone();
        this.subscriptions
            .borrow_mut()
            .push(signals.window_changed.connect(move |(id, changes)| {
                if let Some(this) = weak.upgrade() {
                    let relevant = TITLE_CHANGE
                        | APP_ID_CHANGE
                        | PID_CHANGE
                        | APPLICATION_MENU_CHANGE
                        | SKIP_TASKBAR_CHANGE;
                    if id == this.windows().active_window() && changes & relevant != 0 {
                        this.schedule_update();
                    }
                }
            }));
        let weak = this.this.clone();
        this.subscriptions
            .borrow_mut()
            .push(signals.window_removed.connect(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.schedule_update();
                }
            }));
        let weak = this.this.clone();
        this.subscriptions
            .borrow_mut()
            .push(this.tasks.window_entry_changed.connect(move |id| {
                if let Some(this) = weak.upgrade() {
                    if id == this.windows().active_window() {
                        this.schedule_update();
                    }
                }
            }));
        this.update();
        this
    }
    fn windows(&self) -> &Rc<dyn TaskWindows> {
        self.tasks.task_windows()
    }
    pub fn title(&self) -> String {
        self.title.borrow().clone()
    }
    pub fn menu(&self) -> Option<Rc<dyn MenuModel>> {
        self.menu.borrow().clone()
    }
    pub fn set_desktop(&self, desktop: bool) {
        if self.desktop.replace(desktop) != desktop {
            self.schedule_update();
        }
    }
    pub fn retranslate(&self) {
        if self.desktop.get() {
            self.schedule_update();
        }
    }
    fn schedule_update(&self) {
        if !self.update_timer.is_active() {
            let _ = self.update_timer.start_with(Duration::ZERO);
        }
    }
    fn application_title(&self) -> String {
        if self.desktop.get() {
            return tr("Desktop");
        }
        let window = self.windows().active_window();
        let Some(client) = self
            .windows()
            .window(window)
            .filter(TaskWindow::is_task_list_window)
        else {
            return String::new();
        };
        if let Some(entry) = self.tasks.entry_for_window(window) {
            return entry.name.clone();
        }
        if let Some(menu) = client.main_menu {
            for id in menu.root().children {
                if let Some(item) = menu
                    .item(id)
                    .filter(|item| item.role == MenuRole::Application && !item.label.is_empty())
                {
                    return plain_menu_label(&item.label);
                }
            }
        }
        client.title
    }
    fn update(&self) {
        let title = self.application_title();
        let menu = if self.desktop.get() || title.is_empty() {
            None
        } else {
            self.windows()
                .window(self.windows().active_window())
                .and_then(|client| client.main_menu)
        };
        self.commit(title, menu);
    }
    fn commit(&self, title: String, menu: Option<Rc<dyn MenuModel>>) {
        let shown = !title.is_empty();
        let same = match (&*self.menu.borrow(), &menu) {
            (None, None) => true,
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            _ => false,
        };
        if shown == self.shown.get() && same {
            if *self.title.borrow() != title {
                self.title.replace(title);
                self.title_changed.emit(());
            }
            return;
        }
        self.title.replace(title);
        self.shown.set(shown);
        // The source retains the previous native menu until switched observers
        // finish closing views. Keep the previous Rc through the signal.
        let previous = self.menu.replace(menu);
        self.switched.emit(());
        drop(previous);
    }
    fn active_task(&self) -> Option<u64> {
        let id = self.windows().active_window();
        self.windows()
            .window(id)
            .filter(TaskWindow::is_task_list_window)
            .map(|_| id)
    }
    pub fn quit_application(&self, t: &mut SurfaceHierarchy) {
        if let Some(id) = self.active_task() {
            self.windows().quit_application(t, id);
        }
    }
    pub fn hide_application(&self, t: &mut SurfaceHierarchy) {
        if !self.desktop.get() {
            if let Some(id) = self.active_task() {
                self.windows().hide_application(t, id);
            }
        }
    }
    pub fn hide_other_applications(&self, t: &mut SurfaceHierarchy) {
        let keep = if self.desktop.get() {
            0
        } else {
            self.active_task().unwrap_or(0)
        };
        self.windows().hide_other_applications(t, keep);
    }
}
