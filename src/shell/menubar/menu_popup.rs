// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source MenuPopup: rebind existing open menus by row position rather than
// recreating their view when foreign exporters renumber an entire tree.
use crate::compositor::menu_model::{MenuItem, MenuModel, MenuToggle, plain_menu_label};
use lawn_toolkit::{
    base::signal::{Signal, Subscription},
    ui::{
        event::{ALT_MODIFIER, CONTROL_MODIFIER, SHIFT_MODIFIER, SUPER_MODIFIER},
        icon::theme_icon_path,
        menu::{Menu, MenuItemState},
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};
pub type ShortcutText = Rc<dyn Fn(&str, u32) -> String>;
#[derive(Default)]
struct Rows {
    ids: Vec<i32>,
    submenus: Vec<bool>,
    children: BTreeMap<usize, Rc<PopupMenu>>,
}
struct State {
    model: RefCell<Option<Rc<dyn MenuModel>>>,
    shown: RefCell<BTreeMap<i32, Weak<PopupMenu>>>,
    prepared: Cell<bool>,
    shortcut: Option<ShortcutText>,
    theme: RefCell<String>,
    closed: Signal<()>,
}
/// A stable menu instance borrowed by the popup view host. The host calls
/// on_opened/on_closed only once its native view actually opened/closed.
pub struct PopupMenu {
    owner: Weak<State>,
    this: Weak<Self>,
    id: Cell<i32>,
    root: bool,
    open: Cell<bool>,
    rows: RefCell<Rows>,
    menu: RefCell<Menu>,
}
impl PopupMenu {
    fn new(s: &Rc<State>, id: i32, root: bool) -> Rc<Self> {
        let c = Rc::new_cyclic(|w| Self {
            owner: Rc::downgrade(s),
            this: w.clone(),
            id: Cell::new(id),
            root,
            open: Cell::new(false),
            rows: Default::default(),
            menu: RefCell::new(Menu::new()),
        });
        s.shown.borrow_mut().insert(id, Rc::downgrade(&c));
        c
    }
    pub fn id(&self) -> i32 {
        self.id.get()
    }
    pub fn is_open(&self) -> bool {
        self.open.get()
    }
    /// Toolkit menu row data, including its original geometry and state metrics.
    pub fn with_menu<T>(&self, read: impl FnOnce(&Menu) -> T) -> T {
        read(&self.menu.borrow())
    }
    pub fn child(&self, row: usize) -> Option<Rc<PopupMenu>> {
        self.rows.borrow().children.get(&row).cloned()
    }
    pub fn row_ids(&self) -> Vec<i32> {
        self.rows.borrow().ids.clone()
    }
    pub fn on_opened(&self) {
        if self.open.replace(true) {
            return;
        }
        let Some(s) = self.owner.upgrade() else {
            return;
        };
        let Some(m) = s.model.borrow().clone() else {
            return;
        };
        if self.root && s.prepared.replace(false) {
            m.opened(self.id());
        } else {
            m.about_to_show(self.id());
        }
        self.fill(&s, &m);
    }
    pub fn on_closed(&self) {
        if !self.open.replace(false) {
            return;
        }
        let child: Vec<_> = self.rows.borrow().children.values().cloned().collect();
        for c in child {
            c.on_closed();
        }
        if let Some(s) = self.owner.upgrade() {
            let m = s.model.borrow().clone();
            if let Some(m) = m {
                m.closed(self.id());
                if self.root {
                    s.closed.emit(());
                }
            }
        }
    }
    pub fn activate_row(&self, row: usize) {
        let Some(s) = self.owner.upgrade() else {
            return;
        };
        let m = s.model.borrow().clone();
        let Some(m) = m else { return };
        let id = self.rows.borrow().ids.get(row).copied();
        if let Some(id) = id.filter(|id| *id >= 0) {
            if m.item(id).is_some_and(|it| {
                it.enabled
                    && it.visible
                    && !it.separator
                    && !it.has_submenu
                    && it.children.is_empty()
            }) {
                m.activate(id);
            }
        }
    }
    fn fill(&self, s: &Rc<State>, m: &Rc<dyn MenuModel>) {
        let Some(parent) = m.item(self.id()) else {
            self.clear();
            return;
        };
        if !parent.children_loaded {
            return;
        }
        let mut rows: Vec<MenuItem> = Vec::new();
        for id in parent.children {
            if let Some(it) = m.item(id).filter(|it| it.visible) {
                if it.separator && rows.last().is_none_or(|i| i.separator) {
                    continue;
                }
                rows.push(it);
            }
        }
        while rows.last().is_some_and(|i| i.separator) {
            rows.pop();
        }
        let ids: Vec<_> = rows
            .iter()
            .map(|i| if i.separator { -1 } else { i.id })
            .collect();
        let submenus: Vec<_> = rows
            .iter()
            .map(|i| !i.separator && (i.has_submenu || !i.children.is_empty()))
            .collect();
        let (rebuild, moves) = {
            let old = self.rows.borrow();
            let rebuild = ids.len() != old.ids.len()
                || submenus != old.submenus
                || ids.iter().zip(&old.ids).any(|(a, b)| (*a < 0) != (*b < 0));
            let moves = if rebuild {
                vec![]
            } else {
                ids.iter()
                    .zip(&old.ids)
                    .zip(&submenus)
                    .filter_map(|((a, b), sub)| (*sub && a != b).then_some((*b, *a)))
                    .collect()
            };
            (rebuild, moves)
        };
        let mut refresh = Vec::new();
        if rebuild {
            self.clear();
        }
        // Bind row ids before any imported-model request can fire a synchronous signal.
        self.rows.borrow_mut().ids = ids;
        self.rows.borrow_mut().submenus = submenus.clone();
        {
            let mut menu = self.menu.borrow_mut();
            for (index, it) in rows.iter().enumerate() {
                if it.separator {
                    if rebuild {
                        menu.add_separator();
                    }
                    continue;
                }
                let title = plain_menu_label(&it.label);
                if rebuild {
                    if submenus[index] {
                        let child = Self::new(s, it.id, false);
                        self.rows.borrow_mut().children.insert(index, child);
                        menu.add_submenu(title.clone());
                        if !it.children_loaded {
                            refresh.push(it.id);
                        }
                    } else {
                        let weak = self.this.clone();
                        menu.add_item(
                            title.clone(),
                            move || {
                                if let Some(c) = weak.upgrade() {
                                    c.activate_row(index);
                                }
                            },
                            "",
                        );
                    }
                } else {
                    menu.set_item_text(index, title);
                }
                menu.set_item_enabled(index, it.enabled);
                menu.set_item_state(
                    index,
                    if it.toggle == MenuToggle::None || it.toggle_state == 0 {
                        MenuItemState::Off
                    } else if it.toggle_state == 1 {
                        MenuItemState::On
                    } else {
                        MenuItemState::Mixed
                    },
                );
                let (key, mods) = equivalent(it);
                menu.set_item_key_equivalent(index, key.clone(), mods);
                let text = s
                    .shortcut
                    .as_ref()
                    .filter(|_| !key.is_empty())
                    .map(|f| f(&key, mods))
                    .unwrap_or_default();
                if !text.is_empty() {
                    menu.set_item_shortcut(index, text);
                }
                let themed = !it.icon_name.is_empty()
                    && theme_icon_path(&s.theme.borrow(), &it.icon_name, 22, 1.).is_some();
                if themed || !rebuild {
                    menu.set_item_icon(
                        index,
                        if themed {
                            it.icon_name.clone()
                        } else {
                            String::new()
                        },
                    );
                }
            }
            menu.items_changed();
        }
        repoint(s, &moves);
        for (_, id) in moves {
            refill(s, id);
        }
        for id in refresh {
            m.refresh(id);
        }
    }
    fn clear(&self) {
        let old = self.rows.take();
        for child in old.children.values() {
            child.on_closed();
        }
        self.menu.borrow_mut().clear();
        if let Some(s) = self.owner.upgrade() {
            s.shown.borrow_mut().retain(|_, w| w.strong_count() > 0);
        }
    }
}
fn equivalent(it: &MenuItem) -> (String, u32) {
    let Some(keys) = it.shortcut.first().filter(|k| !k.is_empty()) else {
        return (String::new(), 0);
    };
    let mods = keys[..keys.len() - 1].iter().fold(0, |a, k| {
        a | match k.as_str() {
            "Control" => CONTROL_MODIFIER,
            "Alt" => ALT_MODIFIER,
            "Shift" => SHIFT_MODIFIER,
            "Super" => SUPER_MODIFIER,
            _ => 0,
        }
    });
    (keys.last().unwrap().clone(), mods)
}
fn repoint(s: &Rc<State>, moves: &[(i32, i32)]) {
    let mut shown = s.shown.borrow_mut();
    let mut moved = Vec::new();
    for (from, to) in moves {
        if let Some(w) = shown.remove(from) {
            moved.push((*to, w));
        }
    }
    for (to, w) in moved {
        if let Some(c) = w.upgrade() {
            c.id.set(to);
            shown.insert(to, w);
        }
    }
    shown.retain(|_, w| w.strong_count() > 0);
}
fn refill(s: &Rc<State>, id: i32) {
    let m = s.model.borrow().clone();
    let c = s.shown.borrow().get(&id).and_then(Weak::upgrade);
    if let (Some(m), Some(c)) = (m, c) {
        if let Some(it) = m.item(id) {
            if it.children_loaded {
                c.fill(s, &m);
            } else {
                m.refresh(id);
            }
        }
    }
}
fn update(s: &Rc<State>, id: i32) {
    let c = s.shown.borrow().get(&id).and_then(Weak::upgrade);
    let m = s.model.borrow().clone();
    if let (Some(c), Some(m)) = (c, m) {
        if c.is_open() {
            c.fill(s, &m);
        }
    }
}
pub struct MenuPopup {
    s: Rc<State>,
    root: Rc<PopupMenu>,
    subscriptions: RefCell<Vec<Subscription>>,
}
impl MenuPopup {
    pub fn new(model: Rc<dyn MenuModel>, id: i32, shortcut: Option<ShortcutText>) -> Rc<Self> {
        let s = Rc::new(State {
            model: RefCell::new(Some(model.clone())),
            shown: Default::default(),
            prepared: Cell::new(false),
            shortcut,
            theme: RefCell::new(lawn_toolkit::ui::theme::Theme::default().icon_theme),
            closed: Default::default(),
        });
        let root = PopupMenu::new(&s, id, true);
        let w = Rc::downgrade(&s);
        let a = model.signals().menu_updated.connect(move |id| {
            if let Some(s) = w.upgrade() {
                update(&s, id);
            }
        });
        let w = Rc::downgrade(&s);
        let b = model.signals().item_changed.connect(move |id| {
            if let Some(s) = w.upgrade() {
                let m = s.model.borrow().clone();
                if let Some(it) = m.and_then(|m| m.item(id)) {
                    update(&s, it.parent);
                }
            }
        });
        Rc::new(Self {
            s,
            root,
            subscriptions: RefCell::new(vec![a, b]),
        })
    }
    pub fn menu(&self) -> &Rc<PopupMenu> {
        &self.root
    }
    pub fn set_icon_theme(&self, theme: String) {
        self.s.theme.replace(theme);
    }
    pub fn closed(&self) -> &Signal<()> {
        &self.s.closed
    }
    pub fn detach(&self) {
        self.subscriptions.borrow_mut().clear();
        self.s.model.borrow_mut().take();
    }
    pub fn set_prepared(&self) {
        self.s.prepared.set(true);
    }
    pub fn rebind(&self, id: i32) {
        let from = self.root.id();
        if from != id {
            repoint(&self.s, &[(from, id)]);
            refill(&self.s, id);
        }
    }
}
impl Drop for MenuPopup {
    fn drop(&mut self) {
        self.detach();
        self.root.on_closed();
    }
}
