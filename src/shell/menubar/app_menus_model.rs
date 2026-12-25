// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source AppMenusModel rows, native desktop selection and key-equivalent
// behavior. Actual popup views and bus-imported menus are separate.
use super::application_menu::ApplicationMenu;
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        menu_model::{MenuModel, MenuRole, plain_menu_label},
        sub_surface::SurfaceHierarchy,
    },
    shell::common::{
        task_manager::TaskManager,
        task_windows::{APPLICATION_MENU_CHANGE, TaskWindows},
    },
    wm::{
        types::WindowRole,
        window::Window,
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        signal::{Signal, Subscription},
        timer::Timer,
    },
    ui::event::{ALT_MODIFIER, CONTROL_MODIFIER, SHIFT_MODIFIER, SUPER_MODIFIER},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    rc::{Rc, Weak},
    time::Duration,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    User,
    Application,
    #[default]
    Menu,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub kind: Kind,
    pub title: String,
    pub id: i32,
}
pub struct AppMenusModel {
    this: Weak<Self>,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    windows: Rc<dyn TaskWindows>,
    application: Rc<ApplicationMenu>,
    desktop: Cell<bool>,
    desktop_main_menu: RefCell<Option<Rc<dyn MenuModel>>>,
    shown: RefCell<Option<Rc<dyn MenuModel>>>,
    shown_subscriptions: RefCell<Vec<Subscription>>,
    rows: RefCell<Vec<Row>>,
    rows_timer: Rc<Timer>,
    held_key: Cell<u32>,
    subscriptions: RefCell<Vec<Subscription>>,
    manager_observer: Cell<Option<ManagerObserverId>>,
    pub rows_changed: Signal<()>,
    pub switched: Signal<()>,
    pub key_activated: Signal<usize>,
    pub key_released: Signal<()>,
}
fn same_menu(a: &Option<Rc<dyn MenuModel>>, b: &Option<Rc<dyn MenuModel>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        _ => false,
    }
}
impl AppMenusModel {
    pub fn new(
        t: &mut SurfaceHierarchy,
        ev: &Rc<EventLoop>,
        dispatcher: SurfaceDispatcher,
        manager: Rc<WindowManager>,
        tasks: Rc<TaskManager>,
    ) -> Rc<Self> {
        let windows = tasks.task_windows().clone();
        let application = ApplicationMenu::new(ev, tasks);
        let this = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            dispatcher,
            manager,
            windows,
            application,
            desktop: Cell::new(false),
            desktop_main_menu: RefCell::default(),
            shown: RefCell::default(),
            shown_subscriptions: RefCell::default(),
            rows: RefCell::default(),
            rows_timer: Timer::new(ev),
            held_key: Cell::new(0),
            subscriptions: RefCell::default(),
            manager_observer: Cell::new(None),
            rows_changed: Signal::default(),
            switched: Signal::default(),
            key_activated: Signal::default(),
            key_released: Signal::default(),
        });
        this.rows_timer.set_single_shot(true);
        let weak = this.this.clone();
        this.rows_timer.on_timeout(move |_| {
            if let Some(model) = weak.upgrade() {
                model.update_rows();
            }
        });
        let weak = this.this.clone();
        this.subscriptions
            .borrow_mut()
            .push(this.application.switched.connect(move |_| {
                if let Some(model) = weak.upgrade() {
                    model.update_shown();
                }
            }));
        let weak = this.this.clone();
        this.subscriptions
            .borrow_mut()
            .push(this.application.title_changed.connect(move |_| {
                if let Some(model) = weak.upgrade() {
                    model.update_rows();
                }
            }));
        let weak = this.this.clone();
        this.subscriptions
            .borrow_mut()
            .push(
                this.windows
                    .signals()
                    .active_window_changed
                    .connect(move |_| {
                        if let Some(model) = weak.upgrade() {
                            model.update_desktop();
                        }
                    }),
            );
        let weak = this.this.clone();
        this.subscriptions
            .borrow_mut()
            .push(
                this.windows
                    .signals()
                    .window_changed
                    .connect(move |(_, changes)| {
                        if let Some(model) = weak.upgrade() {
                            model.update_desktop();
                            if changes & APPLICATION_MENU_CHANGE != 0 {
                                let weak = model.this.clone();
                                model.dispatcher.mutate_when_idle(move |t| {
                                    if let Some(model) = weak.upgrade() {
                                        model.update_desktop_menu(t);
                                    }
                                });
                            }
                        }
                    }),
            );
        let weak = this.this.clone();
        this.subscriptions
            .borrow_mut()
            .push(this.windows.signals().window_removed.connect(move |_| {
                if let Some(model) = weak.upgrade() {
                    model.update_desktop();
                }
            }));
        if let Some(seat) = this.manager.seat() {
            let weak = this.this.clone();
            this.subscriptions
                .borrow_mut()
                .push(seat.drag().started.connect(move |_| {
                    if let Some(model) = weak.upgrade() {
                        model.clear_held_key();
                    }
                }));
        }
        let observer: Rc<dyn WindowManagerObserver> = this.clone();
        this.manager_observer
            .set(Some(this.manager.add_observer(&observer)));
        this.update_desktop();
        this.update_desktop_menu(t);
        this.update_shown();
        this
    }
    pub fn application_menu(&self) -> &Rc<ApplicationMenu> {
        &self.application
    }
    pub fn rows(&self) -> Vec<Row> {
        self.rows.borrow().clone()
    }
    pub fn count(&self) -> usize {
        self.rows.borrow().len()
    }
    pub fn is_desktop(&self) -> bool {
        self.desktop.get()
    }
    pub fn desktop_main_menu(&self) -> Option<Rc<dyn MenuModel>> {
        self.desktop_main_menu.borrow().clone()
    }
    pub fn shown_menu(&self) -> Option<Rc<dyn MenuModel>> {
        self.shown.borrow().clone()
    }
    fn update_desktop(&self) {
        let launchpad = self
            .manager
            .windows()
            .iter()
            .any(|w| w.role() == WindowRole::Launchpad && w.is_visible());
        let desktop = !launchpad
            && !self
                .windows
                .window(self.windows.active_window())
                .is_some_and(|w| w.is_task_list_window());
        if self.desktop.replace(desktop) != desktop {
            self.application.set_desktop(desktop);
            self.update_shown();
        }
    }
    fn update_desktop_menu(&self, t: &SurfaceHierarchy) {
        let main = self
            .manager
            .windows()
            .iter()
            .filter(|w| w.role() == WindowRole::Desktop)
            .find_map(|w| {
                w.root_surface()
                    .and_then(|id| t.surface(id))
                    .and_then(|s| s.main_menu())
                    .cloned()
            });
        if same_menu(&main, &self.desktop_main_menu.borrow()) {
            return;
        }
        let was_shown = self.desktop_main_menu.borrow().is_some()
            && same_menu(&self.desktop_main_menu.borrow(), &self.shown.borrow());
        let previous = self.desktop_main_menu.replace(main);
        if was_shown || self.desktop.get() {
            self.update_shown();
        }
        drop(previous);
    }
    fn update_shown(&self) {
        let shown = if self.desktop.get() {
            self.desktop_main_menu()
        } else {
            self.application.menu()
        };
        let previous = if !same_menu(&shown, &self.shown.borrow()) {
            self.shown_subscriptions.borrow_mut().clear();
            let previous = self.shown.replace(shown);
            self.watch_shown();
            previous
        } else {
            None
        };
        self.clear_held_key();
        self.switched.emit(());
        drop(previous);
        self.update_rows();
    }
    fn watch_shown(&self) {
        let Some(menu) = self.shown_menu() else {
            return;
        };
        let weak = self.this.clone();
        self.shown_subscriptions
            .borrow_mut()
            .push(menu.signals().menu_updated.connect(move |id| {
                if id == 0 {
                    if let Some(model) = weak.upgrade() {
                        model.schedule_rows();
                    }
                }
            }));
        let weak = self.this.clone();
        self.shown_subscriptions
            .borrow_mut()
            .push(menu.signals().item_changed.connect(move |id| {
                if let Some(model) = weak.upgrade() {
                    if model
                        .shown_menu()
                        .and_then(|menu| menu.item(id))
                        .is_some_and(|item| item.parent == 0)
                    {
                        model.schedule_rows();
                    }
                }
            }));
    }
    fn schedule_rows(&self) {
        if !self.rows_timer.is_active() {
            let _ = self.rows_timer.start_with(Duration::ZERO);
        }
    }
    fn update_rows(&self) {
        let mut rows = vec![Row {
            kind: Kind::User,
            title: String::new(),
            id: -1,
        }];
        let title = self.application.title();
        if !title.is_empty() {
            rows.push(Row {
                kind: Kind::Application,
                title,
                id: -1,
            });
            if let Some(menu) = self.shown_menu() {
                for child in menu.root().children {
                    if let Some(item) = menu.item(child).filter(|item| item.visible) {
                        if item.role == MenuRole::Application && rows[1].id < 0 {
                            rows[1].id = child;
                        } else {
                            rows.push(Row {
                                kind: Kind::Menu,
                                title: plain_menu_label(&item.label),
                                id: child,
                            });
                        }
                    }
                }
            }
        }
        if *self.rows.borrow() == rows {
            return;
        }
        self.rows.replace(rows);
        self.clear_held_key();
        self.rows_changed.emit(());
    }
    pub fn has_menu(&self, row: usize) -> bool {
        let Some(row) = self.rows.borrow().get(row).cloned() else {
            return false;
        };
        if row.kind == Kind::User || (row.kind == Kind::Application && row.id < 0) {
            return true;
        }
        self.shown_menu()
            .and_then(|menu| menu.item(row.id))
            .is_some_and(|item| item.has_submenu || !item.children.is_empty())
    }
    pub fn trigger(&self, row: usize) {
        let Some(row) = self
            .rows
            .borrow()
            .get(row)
            .cloned()
            .filter(|row| row.kind == Kind::Menu)
        else {
            return;
        };
        if let Some(menu) = self.shown_menu() {
            if let Some(item) = menu.item(row.id).filter(|item| item.enabled) {
                menu.activate(item.id);
            }
        }
    }
    fn holds_key_equivalent(
        menu: &dyn MenuModel,
        id: i32,
        matcher: &dyn Fn(&str, u32) -> bool,
    ) -> bool {
        // Source walks descendants before the parent. An explicit bounded
        // work list avoids untrusted menu-depth stack growth and revisits.
        let mut pending = vec![(id, false)];
        let mut visited = BTreeSet::new();
        while let Some((id, after_children)) = pending.pop() {
            if !after_children && !visited.insert(id) {
                continue;
            }
            let Some(item) = menu
                .item(id)
                .filter(|item| item.enabled && item.visible && !item.separator)
            else {
                continue;
            };
            if !after_children {
                pending.push((id, true));
                pending.extend(item.children.iter().rev().map(|child| (*child, false)));
                continue;
            }
            let Some(keys) = item.shortcut.first().filter(|keys| !keys.is_empty()) else {
                continue;
            };
            let mut chord = 0;
            for key in &keys[..keys.len() - 1] {
                chord |= match key.as_str() {
                    "Control" => CONTROL_MODIFIER,
                    "Alt" => ALT_MODIFIER,
                    "Shift" => SHIFT_MODIFIER,
                    "Super" => SUPER_MODIFIER,
                    _ => 0,
                };
            }
            if matcher(keys.last().unwrap(), chord) {
                return true;
            }
        }
        false
    }
    pub fn on_key_pressed(&self, evdev_code: u32, matcher: Option<&dyn Fn(&str, u32) -> bool>) {
        let Some(menu) = self.shown_menu() else {
            return;
        };
        if !self.manager.popup_grabs().is_empty() {
            return;
        }
        let Some(matcher) = matcher else {
            return;
        };
        let rows = self.rows();
        for (i, row) in rows.iter().enumerate() {
            if row.kind != Kind::User
                && row.id >= 0
                && Self::holds_key_equivalent(menu.as_ref(), row.id, matcher)
            {
                self.held_key.set(evdev_code);
                self.key_activated.emit(i);
                return;
            }
        }
    }
    pub fn on_key_released(&self, evdev_code: u32) {
        if evdev_code == self.held_key.get() {
            self.clear_held_key();
        }
    }
    fn clear_held_key(&self) {
        if self.held_key.replace(0) != 0 {
            self.key_released.emit(());
        }
    }
}
impl WindowManagerObserver for AppMenusModel {
    fn on_window_added(&self, t: &mut SurfaceHierarchy, _: &Window) {
        self.update_desktop();
        self.update_desktop_menu(t);
    }
    fn on_window_removed(&self, t: &mut SurfaceHierarchy, _: &Window) {
        self.update_desktop();
        self.update_desktop_menu(t);
    }
    fn on_active_window_changed(&self, _: &mut SurfaceHierarchy, _: Option<&Window>) {
        self.update_desktop();
    }
    fn on_popup_grabs_changed(&self, _: &mut SurfaceHierarchy) {
        self.clear_held_key();
    }
}
impl Drop for AppMenusModel {
    fn drop(&mut self) {
        if let Some(id) = self.manager_observer.take() {
            self.manager.remove_observer(id);
        }
    }
}
