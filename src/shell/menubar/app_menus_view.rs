// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source AppMenusView interaction and menu ownership. All presentation is
// delegated to the source embedded-shell host, using Toolbar/Toolkit row data.
use super::{
    app_menus_model::{AppMenusModel, Kind},
    menu_bar_app_menus::{MenuBarAppMenus, MenuBarAppMenusHost},
    menu_popup::MenuPopup,
    power_actions::{Action, PowerActions},
};
use lawn_toolkit::{
    base::{i18n::tr, signal::Subscription},
    ui::{geometry::PointF, menu::Menu},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UserAction {
    About,
    Settings,
}
/// The pinned Toolkit exposes row descriptors without GPUI but hides its
/// native action handler, so keep the same closures for the embedded host.
#[derive(Default)]
pub struct LocalMenu {
    menu: RefCell<Menu>,
    actions: RefCell<Vec<Option<Rc<dyn Fn()>>>>,
}
impl LocalMenu {
    pub fn with_menu<R>(&self, f: impl FnOnce(&Menu) -> R) -> R {
        f(&self.menu.borrow())
    }
    fn clear(&self) {
        self.menu.borrow_mut().clear();
        self.actions.borrow_mut().clear();
    }
    fn add_item(&self, text: String, action: impl Fn() + 'static, shortcut: &str) -> usize {
        let action: Rc<dyn Fn()> = Rc::new(action);
        let a = action.clone();
        let row = self.menu.borrow_mut().add_item(text, move || a(), shortcut);
        self.actions.borrow_mut().push(Some(action));
        row
    }
    fn add_separator(&self) {
        self.menu.borrow_mut().add_separator();
        self.actions.borrow_mut().push(None);
    }
    fn set_item_enabled(&self, row: usize, enabled: bool) {
        self.menu.borrow_mut().set_item_enabled(row, enabled);
    }
    pub fn activate_row(&self, row: usize) -> bool {
        if !self
            .menu
            .borrow()
            .items()
            .get(row)
            .is_some_and(|x| x.enabled && x.visible && !x.separator)
        {
            return false;
        }
        let a = self.actions.borrow().get(row).and_then(|a| a.clone());
        if let Some(a) = a {
            a();
            true
        } else {
            false
        }
    }
}
#[derive(Clone)]
pub enum MenuChoice {
    User(Rc<LocalMenu>),
    Application(Rc<LocalMenu>),
    Imported(Rc<MenuPopup>),
}
impl MenuChoice {
    pub fn same(&self, b: &Self) -> bool {
        match (self, b) {
            (Self::User(a), Self::User(b)) | (Self::Application(a), Self::Application(b)) => {
                Rc::ptr_eq(a, b)
            }
            (Self::Imported(a), Self::Imported(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
    pub fn opened(&self) {
        if let Self::Imported(p) = self {
            p.menu().on_opened();
        }
    }
    pub fn closed(&self) {
        if let Self::Imported(p) = self {
            p.menu().on_closed();
        }
    }
}
pub struct AppMenusView {
    model: Rc<AppMenusModel>,
    host: Rc<dyn MenuBarAppMenusHost>,
    power: Option<Rc<PowerActions>>,
    user: Rc<LocalMenu>,
    app: Rc<LocalMenu>,
    current: Cell<i32>,
    shown: RefCell<Option<MenuChoice>>,
    switching: Cell<bool>,
    flash: Cell<i32>,
    subscriptions: RefCell<Vec<Subscription>>,
}
impl AppMenusView {
    pub fn new(
        model: Rc<AppMenusModel>,
        host: Rc<dyn MenuBarAppMenusHost>,
        power: Option<Rc<PowerActions>>,
    ) -> Rc<Self> {
        let c = Rc::new(Self {
            model,
            host,
            power,
            user: Rc::new(LocalMenu::default()),
            app: Rc::new(LocalMenu::default()),
            current: Cell::new(-1),
            shown: Default::default(),
            switching: Cell::new(false),
            flash: Cell::new(-1),
            subscriptions: Default::default(),
        });
        c.build_user();
        let w = Rc::downgrade(&c);
        let a = c.model.switched.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.end_flash();
                if c.current.get() > 0 {
                    c.close();
                }
            }
        });
        let w = Rc::downgrade(&c);
        let b = c.model.rows_changed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.rebuild_entries();
            }
        });
        let w = Rc::downgrade(&c);
        let d = c.model.activation_requested.connect(move |i| {
            if let Some(c) = w.upgrade() {
                c.open(i as i32, true);
            }
        });
        let w = Rc::downgrade(&c);
        let e = c.model.menu_closed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.on_menu_closed();
            }
        });
        let w = Rc::downgrade(&c);
        let f = c.model.key_activated.connect(move |i| {
            if let Some(c) = w.upgrade() {
                c.flash(i);
            }
        });
        let w = Rc::downgrade(&c);
        let g = c.model.key_released.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.end_flash();
            }
        });
        c.subscriptions.replace(vec![a, b, d, e, f, g]);
        c.rebuild_entries();
        c
    }
    fn build_user(&self) {
        let m = &self.user;
        m.clear();
        for (a, label) in [
            (UserAction::About, "About"),
            (UserAction::Settings, "Settings"),
        ] {
            let h = self.host.clone();
            m.add_item(tr(label), move || h.open_settings(a), "");
        }
        m.add_separator();
        for (label, action) in [
            ("Suspend", Action::None),
            ("Restart", Action::Reboot),
            ("Shutdown", Action::Shutdown),
        ] {
            let p = self.power.clone();
            m.add_item(
                tr(label),
                move || {
                    if let Some(p) = &p {
                        if action == Action::None {
                            p.suspend();
                        } else {
                            p.request(action);
                        }
                    }
                },
                "",
            );
        }
        m.add_separator();
        let p = self.power.clone();
        m.add_item(
            tr("Lock screen"),
            move || {
                if let Some(p) = &p {
                    p.lock_screen();
                }
            },
            "",
        );
        let p = self.power.clone();
        m.add_item(
            tr("Log out"),
            move || {
                if let Some(p) = &p {
                    p.request(Action::Logout);
                }
            },
            "",
        );
    }
    fn fill_application(&self) {
        let m = &self.app;
        m.clear();
        let app = self.model.application_menu().clone();
        let label = tr("Hide {name}").replace("{name}", &app.title());
        let model = self.model.clone();
        let hide = m.add_item(label, move || model.do_application_action(0), "");
        let model = self.model.clone();
        m.add_item(
            tr("Hide Others"),
            move || model.do_application_action(1),
            "",
        );
        m.add_separator();
        let model = self.model.clone();
        let quit = m.add_item(tr("Quit"), move || model.do_application_action(2), "");
        m.set_item_enabled(hide, !self.model.is_desktop());
        m.set_item_enabled(quit, !self.model.is_desktop());
    }
    pub fn model(&self) -> &Rc<AppMenusModel> {
        &self.model
    }
    pub fn current_index(&self) -> i32 {
        self.current.get()
    }
    pub fn open_menu(&self) -> Option<MenuChoice> {
        self.shown.borrow().clone()
    }
    fn menu_at(&self, row: usize) -> Option<MenuChoice> {
        let r = self.model.rows().get(row)?.clone();
        if r.kind == Kind::User {
            Some(MenuChoice::User(self.user.clone()))
        } else if r.kind == Kind::Application && r.id < 0 {
            self.fill_application();
            Some(MenuChoice::Application(self.app.clone()))
        } else {
            self.model.imported_popup_at(row).map(MenuChoice::Imported)
        }
    }
    fn row_of(&self, m: &MenuChoice) -> Option<usize> {
        match m {
            MenuChoice::User(_) => self.model.rows().iter().position(|r| r.kind == Kind::User),
            MenuChoice::Application(_) => self
                .model
                .rows()
                .iter()
                .position(|r| r.kind == Kind::Application && r.id < 0),
            MenuChoice::Imported(p) => self.model.row_of_popup(p.menu()),
        }
    }
    pub fn pointer_clicked(&self, index: usize, button: u32) {
        if button != 272 {
            return;
        }
        if self.current.get() == index as i32 {
            self.close();
        } else if self.model.has_menu(index) {
            self.open(index as i32, false);
        } else {
            self.close();
            self.model.trigger(index);
        }
    }
    pub fn pointer_entered(&self, index: usize) {
        if self.current.get() >= 0 && self.current.get() != index as i32 {
            self.open(index as i32, false);
        }
    }
    fn checked(&self) {
        for i in 0..self.model.count() {
            self.host.set_checked(i, self.current.get() == i as i32);
        }
    }
    fn rebuild_entries(&self) {
        self.host.entries_changed();
        if self.current.get() >= 0 {
            let shown = self.open_menu();
            let row = shown.as_ref().and_then(|m| self.row_of(m));
            if let Some(r) = row {
                self.current.set(r as i32);
            } else {
                self.close();
            }
        }
        self.flash.set(-1);
        self.checked();
    }
    fn flash(&self, row: usize) {
        if self.current.get() >= 0 || row >= self.model.count() {
            return;
        }
        self.end_flash();
        self.flash.set(row as i32);
        self.host.set_checked(row, true);
    }
    fn end_flash(&self) {
        let row = self.flash.replace(-1);
        if row >= 0 && (row as usize) < self.model.count() && row != self.current.get() {
            self.host.set_checked(row as usize, false);
        }
    }
    pub fn open(&self, index: i32, _keyboard: bool) {
        if index < 0 || index as usize >= self.model.count() {
            return;
        }
        let Some(at) = self.host.popup_anchor(index as usize) else {
            return;
        };
        let Some(menu) = self.menu_at(index as usize) else {
            return;
        };
        self.host.close_panels();
        self.host.close_tray_menu();
        self.switching.set(true);
        if let Some(old) = self.open_menu().filter(|m| !m.same(&menu)) {
            self.host.close_popup(&old);
            old.closed();
        }
        self.switching.set(false);
        self.end_flash();
        self.current.set(index);
        self.shown.replace(Some(menu.clone()));
        self.checked();
        self.switching.set(true);
        self.host.close_popup(&menu);
        menu.closed();
        self.switching.set(false);
        menu.opened();
        if !self.host.popup_at(
            &menu,
            PointF {
                x: at.x,
                y: at.y + 6.,
            },
            self.host.available_geometry(),
        ) {
            menu.closed();
            self.on_menu_closed();
        }
    }
    pub fn close(&self) {
        let shown = self.shown.take();
        self.current.set(-1);
        self.checked();
        if let Some(m) = shown {
            self.switching.set(true);
            self.host.close_popup(&m);
            m.closed();
            self.switching.set(false);
        }
    }
    pub fn on_menu_closed(&self) {
        if self.switching.get() {
            return;
        }
        if let Some(MenuChoice::Imported(p)) = self.open_menu() {
            if p.menu().is_open() {
                return;
            }
        }
        self.close();
    }
    pub fn step(&self, step: i32) {
        let count = self.model.count() as i32;
        if count == 0 {
            return;
        }
        for offset in 1..count {
            let index = (self.current.get() + step * offset).rem_euclid(count);
            if self.model.has_menu(index as usize) {
                self.open(index, true);
                return;
            }
        }
    }
    pub fn retranslate(&self) {
        self.close();
        self.build_user();
        self.model.application_menu().retranslate();
    }
}
impl MenuBarAppMenus for AppMenusView {
    fn close_menu(&self) {
        self.close();
    }
    fn bar_changed(&self) {
        self.host.entries_changed();
        self.checked();
    }
}
impl Drop for AppMenusView {
    fn drop(&mut self) {
        self.subscriptions.get_mut().clear();
        self.switching.set(true);
        if let Some(m) = self.shown.get_mut().take() {
            self.host.close_popup(&m);
            m.closed();
        }
    }
}
