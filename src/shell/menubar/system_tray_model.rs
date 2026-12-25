// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use super::{
    dbus_menu::DBusMenu,
    status_notifier_item::{IconExists, StatusNotifierItem},
    status_notifier_watcher::StatusNotifierWatcher,
};
use crate::{
    compositor::menu_model::MenuModel,
    shell::common::{list_model::ListModelSignals, task_manager::TaskManager},
};
use lawn_toolkit::{
    base::{dbus::Connection, event_loop::EventLoop, signal::Subscription},
    ui::{icon::theme_icon_path, theme::Theme},
};
use std::{
    cell::RefCell,
    path::Path,
    rc::{Rc, Weak},
};
pub fn theme_icon_exists(name: &str, path: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    if theme_icon_path(&Theme::default().icon_theme, name, 16, 1.).is_some() {
        return true;
    }
    !path.is_empty()
        && !name.contains('/')
        && [".png", ".svg", ".xpm"]
            .iter()
            .any(|s| Path::new(path).join(format!("{name}{s}")).is_file())
}
pub struct SystemTrayModel {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    bus: Option<Connection>,
    tasks: Option<Rc<TaskManager>>,
    icons: IconExists,
    items: RefCell<Vec<(Rc<StatusNotifierItem>, Subscription)>>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub signals: ListModelSignals,
}
impl SystemTrayModel {
    pub fn new(
        ev: &Rc<EventLoop>,
        watcher: &Rc<StatusNotifierWatcher>,
        bus: Option<Connection>,
        tasks: Option<Rc<TaskManager>>,
        icons: Option<IconExists>,
    ) -> Rc<Self> {
        let c = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ev: ev.clone(),
            bus,
            tasks,
            icons: icons.unwrap_or_else(|| Rc::new(theme_icon_exists)),
            items: Default::default(),
            subscriptions: Default::default(),
            signals: Default::default(),
        });
        let w = c.this.clone();
        let a = watcher.item_registered.connect(move |id| {
            if let Some(c) = w.upgrade() {
                c.add(id);
            }
        });
        let w = c.this.clone();
        let b = watcher.item_unregistered.connect(move |id| {
            if let Some(c) = w.upgrade() {
                c.remove(&id);
            }
        });
        c.subscriptions.replace(vec![a, b]);
        for id in watcher.items() {
            c.add(id);
        }
        c
    }
    pub fn count(&self) -> i32 {
        self.items.borrow().len() as i32
    }
    pub fn at(&self, row: i32) -> Option<Rc<StatusNotifierItem>> {
        self.items
            .borrow()
            .get(row as usize)
            .map(|(i, _)| i.clone())
    }
    pub fn index_of(&self, id: &str) -> i32 {
        self.items
            .borrow()
            .iter()
            .position(|(i, _)| i.id() == id)
            .map_or(-1, |n| n as i32)
    }
    pub fn find(&self, id: &str) -> Option<Rc<StatusNotifierItem>> {
        self.at(self.index_of(id))
    }
    fn add(&self, id: String) {
        if self.index_of(&id) >= 0 {
            return;
        }
        let item = StatusNotifierItem::new(
            &self.ev,
            self.bus.clone(),
            id.clone(),
            self.tasks.clone(),
            self.icons.clone(),
        );
        let w = self.this.clone();
        let s = item.changed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                let i = c.index_of(&id);
                if i >= 0 {
                    c.signals.data_changed.emit((i, i));
                }
            }
        });
        self.items.borrow_mut().push((item, s));
        self.signals.rows_inserted.emit((self.count() - 1, 1));
    }
    fn remove(&self, id: &str) {
        let row = self.index_of(id);
        if row < 0 {
            return;
        }
        drop(self.items.borrow_mut().remove(row as usize));
        self.signals.rows_removed.emit((row, 1));
    }
    pub fn left_button_click(&self, id: &str, x: i32, y: i32) {
        if let Some(i) = self.find(id) {
            i.activate(x, y);
        }
    }
    pub fn middle_button_click(&self, id: &str, x: i32, y: i32) {
        if let Some(i) = self.find(id) {
            i.secondary_activate(x, y);
        }
    }
    pub fn context_menu(&self, id: &str, x: i32, y: i32) -> Option<Rc<DBusMenu>> {
        let i = self.find(id)?;
        if let Some(m) = i.menu() {
            m.prepare(0);
            Some(m)
        } else {
            i.request_context_menu(x, y);
            None
        }
    }
    pub fn move_item(&self, from: i32, to: i32) {
        if from == to || from < 0 || to < 0 || from >= self.count() || to >= self.count() {
            return;
        }
        let mut items = self.items.borrow_mut();
        let it = items.remove(from as usize);
        items.insert(to as usize, it);
        drop(items);
        self.signals.row_moved.emit((from, to));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    #[test]
    fn rows_move_with_items_and_subscriptions_removed_on_owner_loss() {
        let ev = EventLoop::new().unwrap();
        let watcher = StatusNotifierWatcher::new(&ev, None);
        let c = SystemTrayModel::new(&ev, &watcher, None, None, Some(Rc::new(|_, _| false)));
        let trace = Rc::new(RefCell::new(Vec::new()));
        let r = trace.clone();
        let _a = c
            .signals
            .rows_inserted
            .connect(move |v| r.borrow_mut().push(("insert", v)));
        let r = trace.clone();
        let _b = c
            .signals
            .rows_removed
            .connect(move |v| r.borrow_mut().push(("remove", v)));
        let r = trace.clone();
        let _d = c
            .signals
            .data_changed
            .connect(move |v| r.borrow_mut().push(("data", v)));
        let r = trace.clone();
        let _m = c
            .signals
            .row_moved
            .connect(move |v| r.borrow_mut().push(("move", v)));
        watcher.item_registered.emit(":1.5/Item".into());
        watcher.item_registered.emit(":1.6/Item".into());
        watcher.item_registered.emit(":1.5/Item".into());
        assert_eq!(c.count(), 2);
        let a = c.at(0).unwrap();
        c.move_item(0, 1);
        assert_eq!(c.index_of(a.id()), 1);
        a.changed.emit(());
        watcher.item_unregistered.emit(a.id().into());
        a.changed.emit(());
        assert_eq!(c.count(), 1);
        assert_eq!(
            &*trace.borrow(),
            &[
                ("insert", (0, 1)),
                ("insert", (1, 1)),
                ("move", (0, 1)),
                ("data", (1, 1)),
                ("remove", (1, 1))
            ]
        );
    }
}
